use engine::game::filter::{matches_target_filter, FilterContext};
use engine::game::game_object::GameObject;
use engine::types::ability::{
    AbilityCost, AbilityDefinition, AbilityKind, ContinuousModification, Duration, Effect,
    StaticDefinition, TargetFilter, TargetRef,
};
use engine::types::actions::GameAction;
use engine::types::card_type::CoreType;
use engine::types::game_state::GameState;
use engine::types::keywords::{EscapeCost, FlashbackCost, Keyword};
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::statics::StaticMode;
use engine::types::triggers::TriggerMode;
use engine::types::zones::Zone;

use crate::ability_chain::collect_chain_effects;
use crate::features::lifegain::filter_is_opponent_scoped;
use crate::features::DeckFeatures;
use crate::tactical_gate::own_cast_payoff_on_battlefield;
use crate::zone_eval::available_mana;

use super::activation::turn_only;
use super::context::PolicyContext;
use super::effect_classify::{effect_polarity, EffectPolarity};
use super::registry::{DecisionKind, PolicyId, PolicyReason, PolicyVerdict, TacticalPolicy};

pub struct RecursionAwarenessPolicy;

impl RecursionAwarenessPolicy {
    pub fn score(&self, ctx: &PolicyContext<'_>) -> f64 {
        let GameAction::ChooseTarget {
            target: Some(TargetRef::Object(target_id)),
        } = &ctx.candidate.action
        else {
            return 0.0;
        };

        // Only for harmful effects
        let effects = ctx.effects();
        if effects.is_empty()
            || !effects
                .iter()
                .any(|e| matches!(effect_polarity(e), EffectPolarity::Harmful))
        {
            return 0.0;
        }

        let Some(target) = ctx.state.objects.get(target_id) else {
            return 0.0;
        };

        // Only relevant for creatures
        if !target.card_types.core_types.contains(&CoreType::Creature) {
            return 0.0;
        }

        let has_recursion = crate::zone_eval::has_recursion_keyword(target);
        let has_death = has_death_trigger(target);

        if !has_recursion && !has_death {
            return 0.0;
        }

        // Check what effect type we're using
        let sends_to_graveyard = effects.iter().any(|e| {
            matches!(
                e,
                Effect::Destroy { .. } | Effect::DealDamage { .. } | Effect::Sacrifice { .. }
            )
        });
        let sends_to_exile = effects.iter().any(|e| {
            matches!(
                e,
                Effect::ChangeZone {
                    destination: Zone::Exile,
                    ..
                }
            )
        });

        let mut score = 0.0;

        if has_recursion {
            if sends_to_graveyard {
                // Creature will come back from graveyard — destroy/damage is less effective
                score += ctx.penalties().recursion_destroy_penalty;
            }
            if sends_to_exile {
                // Exile permanently removes recursive threats
                score += ctx.penalties().recursion_exile_bonus;
            }
        } else if has_death && sends_to_graveyard {
            // Death trigger generates value but creature stays dead — mild penalty
            score += ctx.penalties().death_trigger_destroy_penalty;
        }

        score
    }
}

impl TacticalPolicy for RecursionAwarenessPolicy {
    fn id(&self) -> PolicyId {
        PolicyId::RecursionAwareness
    }

    fn decision_kinds(&self) -> &'static [DecisionKind] {
        &[DecisionKind::SelectTarget, DecisionKind::CastSpell]
    }

    fn activation(
        &self,
        features: &DeckFeatures,
        state: &GameState,
        _player: PlayerId,
    ) -> Option<f32> {
        turn_only(features, state)
    }

    fn verdict(&self, ctx: &PolicyContext<'_>) -> PolicyVerdict {
        if let GameAction::CastSpell { object_id, .. } = &ctx.candidate.action {
            return graveyard_enabler_verdict(ctx, *object_id);
        }
        PolicyVerdict::Score {
            delta: self.score(ctx),
            reason: PolicyReason::new("recursion_awareness_score"),
        }
    }
}

/// What a graveyard-casting grant lets its controller cast.
#[derive(Debug, Clone, Copy)]
pub(super) enum GraveyardAccess<'a> {
    /// CR 702.138a: escape — a card matching `affected` is cast by paying its
    /// cost, which exiles `exile` OTHER cards from the graveyard.
    Escape {
        affected: &'a TargetFilter,
        exile: u32,
    },
    /// CR 702.34a flashback, or a permission to cast or play cards from the
    /// graveyard: one matching card is enough.
    Cast { affected: &'a TargetFilter },
}

/// A spell whose whole point is casting from the graveyard this turn.
#[derive(Debug)]
pub(super) struct SameTurnGraveyardEnabler<'a> {
    grants: Vec<GraveyardAccess<'a>>,
    /// Whether a card that reaches the graveyard after the cast is covered:
    /// true for a permanent's static (CR 611.3a: it applies to whatever
    /// matches while it is on the battlefield) and for a granted permission,
    /// false for keywords a resolving spell gives the cards already there
    /// (CR 611.2c) and for a spell that also exiles cards that would reach
    /// the graveyard this turn (Yawgmoth's Will).
    counts_later_arrivals: bool,
}

/// The access a static definition grants to graveyard cards, if that is all
/// it does.
pub(super) fn static_graveyard_access(
    definition: &StaticDefinition,
) -> Option<Vec<GraveyardAccess<'_>>> {
    if let StaticMode::GraveyardCastPermission { .. } = definition.mode {
        return Some(vec![GraveyardAccess::Cast {
            affected: definition.affected.as_ref()?,
        }]);
    }
    let affected = definition.affected.as_ref()?;
    let mut access = Vec::new();
    for modification in &definition.modifications {
        match modification {
            ContinuousModification::AddKeyword {
                keyword: Keyword::Escape(cost),
            } => access.push(GraveyardAccess::Escape {
                affected,
                exile: escape_exile_count(cost),
            }),
            ContinuousModification::AddKeyword {
                keyword: Keyword::Flashback(FlashbackCost::Mana(_) | FlashbackCost::NonMana(_)),
            } => access.push(GraveyardAccess::Cast { affected }),
            ContinuousModification::GrantStaticAbility { definition } => {
                access.extend(static_graveyard_access(definition)?);
            }
            _ => return None,
        }
    }
    (!access.is_empty()).then_some(access)
}

/// CR 702.138a: the number of other graveyard cards an escape cost exiles.
fn escape_exile_count(cost: &EscapeCost) -> u32 {
    let EscapeCost::NonMana(cost) = cost else {
        return 0;
    };
    let mut exile = 0u32;
    cost.for_each_cost_node(&mut |node| {
        if let AbilityCost::Exile {
            count,
            zone: Some(Zone::Graveyard),
            ..
        } = node
        {
            exile = exile.saturating_add(*count);
        }
    });
    exile
}

/// Whether a permanent sacrifices itself at the beginning of the end step
/// (Underworld Breach), so what it grants is gone by the next turn.
fn sacrifices_itself_at_end_step(object: &GameObject) -> bool {
    object
        .trigger_definitions
        .iter_unchecked()
        .map(|entry| &entry.definition)
        .any(|trigger| {
            trigger.mode == TriggerMode::Phase
                && trigger.phase == Some(Phase::End)
                && trigger.execute.as_deref().is_some_and(|execute| {
                    matches!(
                        &*execute.effect,
                        Effect::Sacrifice {
                            target: TargetFilter::SelfRef,
                            ..
                        }
                    )
                })
        })
}

/// Card-local class check for a same-turn graveyard-casting enabler, or
/// `None`:
///
/// * a permanent spell whose statics only grant graveyard casting and which
///   sacrifices itself at the end step (Underworld Breach); or
/// * an instant or sorcery whose spell instructions are only until-end-of-turn
///   grants of graveyard casting (CR 514.2 + CR 611.2a: Past in Flames,
///   Yawgmoth's Will), optionally beside a replacement that exiles cards that
///   would reach the graveyard this turn.
pub(super) fn same_turn_graveyard_enabler(
    object: &GameObject,
) -> Option<SameTurnGraveyardEnabler<'_>> {
    let core = &object.card_types.core_types;
    if core.contains(&CoreType::Instant) || core.contains(&CoreType::Sorcery) {
        let mut grants = Vec::new();
        let mut exiles_later_arrivals = false;
        let mut grants_keywords = false;
        for ability in object
            .abilities
            .iter()
            .filter(|ability| ability.kind == AbilityKind::Spell)
        {
            for effect in collect_chain_effects(ability) {
                match effect {
                    Effect::GenericEffect {
                        static_abilities,
                        duration,
                        ..
                    } => {
                        let lasts_the_turn = matches!(duration, Some(Duration::UntilEndOfTurn))
                            || duration.is_none()
                                && matches!(ability.duration, Some(Duration::UntilEndOfTurn));
                        if !lasts_the_turn {
                            return None;
                        }
                        for definition in static_abilities {
                            grants.extend(static_graveyard_access(definition)?);
                            grants_keywords |= definition
                                .modifications
                                .iter()
                                .any(|m| matches!(m, ContinuousModification::AddKeyword { .. }));
                        }
                    }
                    // CR 614.1a: "If a card would be put into your graveyard
                    // from anywhere this turn, exile it instead."
                    Effect::AddTargetReplacement { replacement, .. }
                        if replacement.destination_zone == Some(Zone::Graveyard) =>
                    {
                        exiles_later_arrivals = true;
                    }
                    _ => return None,
                }
            }
        }
        if grants.is_empty() {
            return None;
        }
        // A keyword a resolving spell adds reaches only the cards in the
        // graveyard at that moment (CR 611.2c); a granted permission is a rule
        // for the player and keeps reaching new arrivals unless they are
        // exiled instead.
        let counts_later_arrivals = !grants_keywords && !exiles_later_arrivals;
        return Some(SameTurnGraveyardEnabler {
            grants,
            counts_later_arrivals,
        });
    }
    if core.contains(&CoreType::Land) || !sacrifices_itself_at_end_step(object) {
        return None;
    }
    let mut grants = Vec::new();
    for definition in object.static_definitions.iter_unchecked() {
        if let Some(access) = static_graveyard_access(definition) {
            grants.extend(access);
        }
    }
    (!grants.is_empty()).then_some(SameTurnGraveyardEnabler {
        grants,
        counts_later_arrivals: true,
    })
}

/// Reject a same-turn graveyard-casting enabler cast into a graveyard it can't
/// use: CR 702.138a (escape exiles `k` other cards, so the graveyard needs a
/// matching card and `k` more), CR 702.34a / a cast permission (one matching
/// card). The grant ends this turn (end-step sacrifice or "until end of
/// turn"), so a blank cast is a card spent for nothing.
///
/// When the grant covers later arrivals, instants and sorceries in hand that
/// the remaining mana could cast are counted as cards that will reach the
/// graveyard this turn (CR 608.2n), so the ordinary "Breach first, then
/// spells" line stands. A cast payoff on the AI's battlefield stands the veto
/// down. Order: card-local class check, then the graveyard, then the hand,
/// then one battlefield walk.
fn graveyard_enabler_verdict(
    ctx: &PolicyContext<'_>,
    object_id: engine::types::identifiers::ObjectId,
) -> PolicyVerdict {
    let neutral = |kind: &'static str| PolicyVerdict::neutral(PolicyReason::new(kind));
    let Some(object) = ctx.state.objects.get(&object_id) else {
        return neutral("graveyard_enabler_na");
    };
    let Some(enabler) = same_turn_graveyard_enabler(object) else {
        return neutral("graveyard_enabler_na");
    };
    let Some(player) = ctx.state.players.get(ctx.ai_player.0 as usize) else {
        return neutral("graveyard_enabler_na");
    };
    // A grant bound to the spell's own target (Recoup: "Target sorcery card in
    // your graveyard gains flashback") reads `ParentTarget`, which names no
    // card before the target is chosen; the engine only offers the cast with a
    // legal target, so the grant always has a card to reach (CR 601.2c).
    if enabler
        .grants
        .iter()
        .any(|grant| !describes_a_card_population(grant.affected()))
    {
        return neutral("graveyard_enabler_targeted");
    }
    let filter_context = FilterContext::from_source(ctx.state, object_id);
    let graveyard_size = player.graveyard.len() as u32;
    let reach =
        available_mana(ctx.state, ctx.ai_player).saturating_sub(object.mana_cost.mana_value());
    let arrivals = if enabler.counts_later_arrivals {
        player
            .hand
            .iter()
            .filter(|&&id| id != object_id)
            .filter_map(|id| ctx.state.objects.get(id))
            .filter(|card| {
                (card.card_types.core_types.contains(&CoreType::Instant)
                    || card.card_types.core_types.contains(&CoreType::Sorcery))
                    && card.mana_cost.mana_value() <= reach
            })
            .count() as u32
    } else {
        0
    };
    let usable = enabler.grants.iter().any(|grant| {
        let affected = grant.affected();
        let matching = player
            .graveyard
            .iter()
            .filter(|&&id| matches_target_filter(ctx.state, id, affected, &filter_context))
            .count() as u32
            + arrivals;
        match grant {
            GraveyardAccess::Escape { exile, .. } => {
                matching >= 1 && graveyard_size + arrivals > *exile
            }
            GraveyardAccess::Cast { .. } => matching >= 1,
        }
    });
    if usable {
        return neutral("graveyard_enabler_usable");
    }
    if enabler.counts_later_arrivals && graveyard_filler_in_reach(ctx, object_id, reach) {
        return neutral("graveyard_enabler_filler");
    }
    if own_cast_payoff_on_battlefield(ctx.state, ctx.ai_player) {
        return neutral("graveyard_enabler_cast_payoff");
    }
    PolicyVerdict::reject(
        PolicyReason::new("graveyard_enabler_unusable")
            .with_fact("graveyard", graveyard_size as i64),
    )
}

impl<'a> GraveyardAccess<'a> {
    fn affected(&self) -> &'a TargetFilter {
        match self {
            GraveyardAccess::Escape { affected, .. } | GraveyardAccess::Cast { affected } => {
                affected
            }
        }
    }
}

/// Whether `filter` describes cards by their characteristics, so it can be
/// counted over the graveyard now. A filter bound to a chosen or remembered
/// object (`ParentTarget`, `SpecificObject`, a tracked set) names no card
/// until the ability is put on the stack and resolved.
fn describes_a_card_population(filter: &TargetFilter) -> bool {
    match filter {
        TargetFilter::Typed(_) => true,
        TargetFilter::Not { filter } => describes_a_card_population(filter),
        TargetFilter::Or { filters } | TargetFilter::And { filters } => {
            filters.iter().all(describes_a_card_population)
        }
        _ => false,
    }
}

/// Whether `ability` puts cards into its controller's graveyard as a cost or
/// an effect: a discard cost (Lion's Eye Diamond's "Discard your hand"), a
/// discard (a wheel, a looter) or a mill into the graveyard that isn't aimed
/// only at opponents (CR 701.9a, CR 701.17a).
fn fills_own_graveyard(ability: &AbilityDefinition) -> bool {
    let mut discard_cost = false;
    if let Some(cost) = &ability.cost {
        cost.for_each_cost_node(&mut |node| {
            discard_cost |= matches!(node, AbilityCost::Discard { .. });
        });
    }
    discard_cost
        || collect_chain_effects(ability).into_iter().any(|effect| {
            matches!(effect, Effect::Discard { .. } | Effect::DiscardCard { .. })
                || matches!(
                    effect,
                    Effect::Mill {
                        destination: Zone::Graveyard,
                        target,
                        ..
                    } if !matches!(target, TargetFilter::Opponent)
                    && !filter_is_opponent_scoped(Some(target))
                )
        })
}

/// For an enabler that also reaches cards arriving later this turn (Breach),
/// whether the AI can fill its graveyard this turn with `reach` mana left: a
/// castable instant or sorcery in hand that discards or mills, or an untapped
/// permanent's ability that does (CR 602.2: its mana cost fits). A discard
/// needs another card in hand to put there. Hand first, then one walk over the
/// AI's battlefield.
fn graveyard_filler_in_reach(
    ctx: &PolicyContext<'_>,
    enabler_id: engine::types::identifiers::ObjectId,
    reach: u32,
) -> bool {
    let Some(player) = ctx.state.players.get(ctx.ai_player.0 as usize) else {
        return false;
    };
    let other_cards_in_hand = player.hand.iter().filter(|&&id| id != enabler_id).count();
    let hand_filler = player
        .hand
        .iter()
        .filter(|&&id| id != enabler_id)
        .filter_map(|id| ctx.state.objects.get(id))
        .any(|card| {
            (card.card_types.core_types.contains(&CoreType::Instant)
                || card.card_types.core_types.contains(&CoreType::Sorcery))
                && card.mana_cost.mana_value() <= reach
                && card
                    .abilities
                    .iter()
                    .filter(|ability| ability.kind == AbilityKind::Spell)
                    .any(fills_own_graveyard)
        });
    if hand_filler {
        return true;
    }
    ctx.state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|object| object.controller == ctx.ai_player)
        .any(|object| {
            object
                .abilities
                .iter()
                .filter(|ability| ability.kind == AbilityKind::Activated)
                .any(|ability| {
                    let mut mana = 0u32;
                    let mut discard_cost = false;
                    let mut tap_cost = false;
                    if let Some(cost) = &ability.cost {
                        cost.for_each_cost_node(&mut |node| match node {
                            AbilityCost::Mana { cost } => {
                                mana = mana.saturating_add(cost.mana_value())
                            }
                            AbilityCost::Discard { .. } => discard_cost = true,
                            AbilityCost::Tap => tap_cost = true,
                            _ => {}
                        });
                    }
                    mana <= reach
                        && !(tap_cost && object.tapped)
                        && (!discard_cost || other_cards_in_hand > 0)
                        && fills_own_graveyard(ability)
                })
        })
}

/// Check if a creature has triggers that fire when it leaves the battlefield
/// (dies triggers, leaves-play triggers).
fn has_death_trigger(obj: &GameObject) -> bool {
    obj.trigger_definitions
        .iter_unchecked()
        .map(|entry| &entry.definition)
        .any(|trigger| {
            matches!(trigger.mode, TriggerMode::ChangesZone)
                && trigger.origin == Some(Zone::Battlefield)
                && matches!(
                    trigger.destination,
                    Some(Zone::Graveyard) | None // None = any destination (includes dies)
                )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AiConfig;
    use engine::ai_support::{ActionMetadata, AiDecisionContext, CandidateAction, TacticalClass};
    use engine::game::zones::create_object;
    use engine::types::ability::{EffectKind, ResolvedAbility, TargetFilter};
    use engine::types::game_state::{
        PendingCast, TargetEffectDetail, TargetSelectionSlot, WaitingFor,
    };
    use engine::types::identifiers::{CardId, ObjectId};
    use engine::types::keywords::Keyword;
    use engine::types::mana::ManaCost;
    use engine::types::player::PlayerId;

    #[test]
    fn penalizes_destroy_on_recursive_creature() {
        let mut state = engine::types::game_state::GameState::new_two_player(42);

        let creature = create_object(
            &mut state,
            CardId(1),
            PlayerId(1),
            "Recursive".to_string(),
            Zone::Battlefield,
        );
        let obj = state.objects.get_mut(&creature).unwrap();
        obj.card_types.core_types.push(CoreType::Creature);
        obj.power = Some(2);
        obj.toughness = Some(2);
        obj.keywords.push(Keyword::Escape(
            engine::types::keywords::EscapeCost::NonMana(
                engine::types::ability::AbilityCost::Composite {
                    costs: vec![
                        engine::types::ability::AbilityCost::Mana {
                            cost: engine::types::mana::ManaCost::zero(),
                        },
                        engine::types::ability::AbilityCost::Exile {
                            count: 3,
                            zone: Some(Zone::Graveyard),
                            filter: None,
                        },
                    ],
                },
            ),
        ));

        let config = AiConfig::default();
        let ability = ResolvedAbility::new(
            Effect::Destroy {
                target: TargetFilter::Any,
                cant_regenerate: false,
            },
            Vec::new(),
            ObjectId(100),
            PlayerId(0),
        );
        let pending_cast = PendingCast::new(ObjectId(100), CardId(100), ability, ManaCost::zero());
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::TargetSelection {
                player: PlayerId(0),
                pending_cast: Box::new(pending_cast),
                target_slots: vec![TargetSelectionSlot {
                    legal_targets: vec![TargetRef::Object(creature)],
                    optional: false,
                    chooser: None,
                    effect_kind: EffectKind::NoOp,
                    effect_detail: TargetEffectDetail::None,
                }],
                mode_labels: Vec::new(),
                selection: Default::default(),
            },
            candidates: Vec::new(),
        };
        let candidate = CandidateAction {
            action: GameAction::ChooseTarget {
                target: Some(TargetRef::Object(creature)),
            },
            metadata: ActionMetadata::for_actor(Some(PlayerId(0)), TacticalClass::Target),
        };
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: PlayerId(0),
            config: &config,
            context: &crate::context::AiContext::empty(&config.weights),
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };

        let score = RecursionAwarenessPolicy.score(&ctx);
        assert!(
            score < -1.0,
            "Should penalize destroy on recursive creature, got {score}"
        );
    }

    #[test]
    fn bonus_for_exile_on_recursive_creature() {
        let mut state = engine::types::game_state::GameState::new_two_player(42);

        let creature = create_object(
            &mut state,
            CardId(1),
            PlayerId(1),
            "Recursive".to_string(),
            Zone::Battlefield,
        );
        let obj = state.objects.get_mut(&creature).unwrap();
        obj.card_types.core_types.push(CoreType::Creature);
        obj.power = Some(2);
        obj.toughness = Some(2);
        obj.keywords.push(Keyword::Escape(
            engine::types::keywords::EscapeCost::NonMana(
                engine::types::ability::AbilityCost::Composite {
                    costs: vec![
                        engine::types::ability::AbilityCost::Mana {
                            cost: engine::types::mana::ManaCost::zero(),
                        },
                        engine::types::ability::AbilityCost::Exile {
                            count: 3,
                            zone: Some(Zone::Graveyard),
                            filter: None,
                        },
                    ],
                },
            ),
        ));

        let config = AiConfig::default();
        let ability = ResolvedAbility::new(
            Effect::ChangeZone {
                actor: engine::types::ability::LibraryInstructionActor::Controller,
                library_shuffle: Default::default(),
                origin: None,
                destination: Zone::Exile,
                target: TargetFilter::Any,
                owner_library: false,
                enter_transformed: false,
                enters_under: None,
                enter_tapped: engine::types::zones::EtbTapState::Unspecified,
                enters_attacking: false,
                up_to: false,
                enter_with_counters: vec![],
                conditional_enter_with_counters: vec![],
                face_down_profile: None,
                enters_modified_if: None,
            },
            Vec::new(),
            ObjectId(100),
            PlayerId(0),
        );
        let pending_cast = PendingCast::new(ObjectId(100), CardId(100), ability, ManaCost::zero());
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::TargetSelection {
                player: PlayerId(0),
                pending_cast: Box::new(pending_cast),
                target_slots: vec![TargetSelectionSlot {
                    legal_targets: vec![TargetRef::Object(creature)],
                    optional: false,
                    chooser: None,
                    effect_kind: EffectKind::NoOp,
                    effect_detail: TargetEffectDetail::None,
                }],
                mode_labels: Vec::new(),
                selection: Default::default(),
            },
            candidates: Vec::new(),
        };
        let candidate = CandidateAction {
            action: GameAction::ChooseTarget {
                target: Some(TargetRef::Object(creature)),
            },
            metadata: ActionMetadata::for_actor(Some(PlayerId(0)), TacticalClass::Target),
        };
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: PlayerId(0),
            config: &config,
            context: &crate::context::AiContext::empty(&config.weights),
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };

        let score = RecursionAwarenessPolicy.score(&ctx);
        assert!(
            score > 0.5,
            "Should bonus exile on recursive creature, got {score}"
        );
    }

    // ---- Same-turn graveyard-casting enablers cast into an unusable graveyard ----

    use crate::context::AiContext;
    use engine::game::scenario::{GameScenario, P0};
    use engine::types::game_state::{CastPaymentMode, GameState};
    use engine::types::mana::{ManaColor, ManaCostShard};

    const BREACH_ORACLE: &str = "Each nonland card in your graveyard has escape. The escape cost is equal to the card's mana cost plus exile three other cards from your graveyard.\nAt the beginning of the end step, sacrifice this enchantment.";
    const PAST_IN_FLAMES_ORACLE: &str = "Each instant and sorcery card in your graveyard gains flashback until end of turn. The flashback cost is equal to its mana cost.\nFlashback {4}{R}";
    const WILL_ORACLE: &str = "Until end of turn, you may play lands and cast spells from your graveyard.\nIf a card would be put into your graveyard from anywhere this turn, exile that card instead.";
    const GUTTERSNIPE_ORACLE: &str =
        "Whenever you cast an instant or sorcery spell, this creature deals 2 damage to each opponent.";

    #[derive(Clone, Copy)]
    enum Enabler {
        Breach,
        PastInFlames,
        Will,
    }

    /// Our own precombat main with `lands` untapped basics of the enabler's
    /// colour, the enabler in
    /// hand, `graveyard_creatures` creature cards and `graveyard_sorceries`
    /// sorcery cards in the graveyard, and `hand_instants` one-mana instants
    /// in hand.
    fn enabler_board(
        enabler: Enabler,
        lands: usize,
        graveyard_creatures: usize,
        graveyard_sorceries: usize,
        hand_instants: usize,
        payoff: bool,
    ) -> (GameState, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        let land_color = match enabler {
            Enabler::Breach | Enabler::PastInFlames => ManaColor::Red,
            Enabler::Will => ManaColor::Black,
        };
        for _ in 0..lands {
            scenario.add_basic_land(P0, land_color);
        }
        let two = |shard| ManaCost::Cost {
            shards: vec![shard],
            generic: 1,
        };
        let id = match enabler {
            Enabler::Breach => scenario
                .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
                .with_mana_cost(two(ManaCostShard::Red))
                .id(),
            Enabler::PastInFlames => scenario
                .add_spell_to_hand_from_oracle(P0, "Past in Flames", false, PAST_IN_FLAMES_ORACLE)
                .with_mana_cost(two(ManaCostShard::Red))
                .id(),
            Enabler::Will => scenario
                .add_spell_to_hand_from_oracle(P0, "Yawgmoth's Will", false, WILL_ORACLE)
                .with_mana_cost(two(ManaCostShard::Black))
                .id(),
        };
        for _ in 0..graveyard_creatures {
            scenario.add_creature_to_graveyard(P0, "Dead Bear", 2, 2);
        }
        for _ in 0..graveyard_sorceries {
            scenario
                .add_spell_to_graveyard(P0, "Spent Sorcery", false)
                .with_mana_cost(ManaCost::Cost {
                    shards: Vec::new(),
                    generic: 1,
                });
        }
        for _ in 0..hand_instants {
            scenario
                .add_spell_to_hand_from_oracle(P0, "Cantrip", true, "Draw a card.")
                .with_mana_cost(ManaCost::Cost {
                    shards: Vec::new(),
                    generic: 1,
                });
        }
        if payoff {
            scenario.add_creature_from_oracle(P0, "Guttersnipe", 2, 2, GUTTERSNIPE_ORACLE);
        }
        (scenario.build().state().clone(), id)
    }

    fn enabler_verdict(state: &GameState, spell: ObjectId) -> PolicyVerdict {
        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id: spell,
                card_id: state.objects[&spell].card_id,
                targets: Vec::new(),
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(P0), TacticalClass::Spell),
        };
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority { player: P0 },
            candidates: Vec::new(),
        };
        let config = AiConfig::default();
        let context = AiContext::empty(&config.weights);
        let ctx = PolicyContext {
            state,
            decision: &decision,
            candidate: &candidate,
            ai_player: P0,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };
        RecursionAwarenessPolicy.verdict(&ctx)
    }

    fn kind(verdict: &PolicyVerdict) -> &'static str {
        match verdict {
            PolicyVerdict::Reject { reason } | PolicyVerdict::Score { reason, .. } => reason.kind,
        }
    }

    const RECOUP_ORACLE: &str = "Target sorcery card in your graveyard gains flashback until end of turn. The flashback cost is equal to its mana cost.";
    const DIAMOND_ORACLE: &str = "Discard your hand, Sacrifice this artifact: Add three mana of any one color. Activate only as an instant.";

    /// Recoup with one sorcery in the AI's graveyard and two Mountains.
    fn recoup_board() -> (GameState, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let id = scenario
            .add_spell_to_hand_from_oracle(P0, "Recoup", false, RECOUP_ORACLE)
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Red],
                generic: 1,
            })
            .id();
        scenario
            .add_spell_to_graveyard(P0, "Spent Sorcery", false)
            .with_mana_cost(ManaCost::Cost {
                shards: Vec::new(),
                generic: 1,
            });
        (scenario.build().state().clone(), id)
    }

    /// Underworld Breach into an empty graveyard with three Mountains, a
    /// Lion's Eye Diamond shape on the battlefield when `diamond`, and a
    /// creature card in hand when `hand_card`.
    fn breach_filler_board(diamond: bool, hand_card: bool) -> (GameState, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let id = scenario
            .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Red],
                generic: 1,
            })
            .id();
        if diamond {
            scenario.add_artifact_from_oracle(P0, "Lion's Eye Diamond", DIAMOND_ORACLE);
        }
        if hand_card {
            scenario.add_creature_to_hand(P0, "Hand Bear", 2, 2);
        }
        (scenario.build().state().clone(), id)
    }

    /// B1: a grant bound to the spell's own target names no graveyard card
    /// before the cast, so it is never judged unusable; the engine offers the
    /// cast only with a legal target.
    #[test]
    fn targeted_graveyard_grant_is_left_to_its_target() {
        let (state, recoup) = recoup_board();
        let parsed = same_turn_graveyard_enabler(&state.objects[&recoup])
            .expect("reach guard: Recoup is a same-turn graveyard enabler");
        assert!(
            parsed
                .grants
                .iter()
                .any(|grant| !describes_a_card_population(grant.affected())),
            "reach guard: Recoup's grant is bound to its target: {parsed:?}"
        );
        assert_eq!(
            kind(&enabler_verdict(&state, recoup)),
            "graveyard_enabler_targeted"
        );
        let config = crate::config::create_config(
            crate::config::AiDifficulty::VeryHard,
            crate::config::Platform::Wasm,
        );
        assert!(
            engine::ai_support::candidate_actions(&state)
                .iter()
                .any(|candidate| matches!(
                    candidate.action,
                    GameAction::CastSpell { object_id, .. } if object_id == recoup
                )),
            "reach guard: the engine issues the Recoup cast"
        );
        assert!(
            crate::search::score_candidates(&state, P0, &config)
                .iter()
                .any(|(action, score)| matches!(
                    action,
                    GameAction::CastSpell { object_id, .. } if *object_id == recoup
                ) && score.is_finite()),
            "the Recoup cast stays in the scored pool"
        );
    }

    /// S3: a permanent that discards the hand as a cost fills the graveyard
    /// after Breach resolves, so Breach first is the line; with no card to
    /// discard, or no filler, the empty-graveyard Breach is still rejected.
    #[test]
    fn graveyard_filler_in_reach_keeps_the_breach() {
        let (state, breach) = breach_filler_board(true, true);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
        let (state, breach) = breach_filler_board(true, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable",
            "a discard cost with an empty hand fills nothing"
        );
        let (state, breach) = breach_filler_board(false, true);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let config = crate::config::create_config(
            crate::config::AiDifficulty::VeryHard,
            crate::config::Platform::Wasm,
        );
        let scored = |state: &GameState, spell: ObjectId| {
            crate::search::score_candidates(state, P0, &config)
                .iter()
                .any(|(action, score)| {
                    matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == spell)
                        && score.is_finite()
                })
        };
        let (state, breach) = breach_filler_board(true, true);
        assert!(scored(&state, breach), "Breach before the Diamond is kept");
        let (state, breach) = breach_filler_board(false, true);
        assert!(!scored(&state, breach), "a blank Breach is still vetoed");
    }

    /// Reach guard: each parsed card is recognised card-locally, with the
    /// right escape count and later-arrival rule.
    #[test]
    fn graveyard_enablers_are_recognised_from_their_parsed_text() {
        let (state, breach) = enabler_board(Enabler::Breach, 0, 0, 0, 0, false);
        let parsed = same_turn_graveyard_enabler(&state.objects[&breach])
            .expect("Underworld Breach is a same-turn graveyard enabler");
        assert!(parsed.counts_later_arrivals);
        assert!(matches!(
            parsed.grants.as_slice(),
            [GraveyardAccess::Escape { exile: 3, .. }]
        ));
        let (state, flames) = enabler_board(Enabler::PastInFlames, 0, 0, 0, 0, false);
        let parsed = same_turn_graveyard_enabler(&state.objects[&flames])
            .expect("Past in Flames is a same-turn graveyard enabler");
        assert!(!parsed.counts_later_arrivals, "CR 611.2c: locked in");
        let (state, will) = enabler_board(Enabler::Will, 0, 0, 0, 0, false);
        let parsed = same_turn_graveyard_enabler(&state.objects[&will])
            .expect("Yawgmoth's Will is a same-turn graveyard enabler");
        assert!(!parsed.counts_later_arrivals, "later arrivals are exiled");
    }

    /// An empty graveyard and nothing to fill it: each enabler is a dead cast.
    #[test]
    fn graveyard_enabler_into_an_empty_graveyard_is_rejected() {
        for enabler in [Enabler::Breach, Enabler::PastInFlames, Enabler::Will] {
            let (state, spell) = enabler_board(enabler, 3, 0, 0, 0, false);
            assert_eq!(
                kind(&enabler_verdict(&state, spell)),
                "graveyard_enabler_unusable"
            );
        }
    }

    /// CR 702.138a: escape exiles three OTHER cards, so three cards in the
    /// graveyard are not enough and four are.
    #[test]
    fn escape_needs_a_matching_card_and_its_exile_count() {
        let (state, breach) = enabler_board(Enabler::Breach, 3, 3, 0, 0, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = enabler_board(Enabler::Breach, 3, 4, 0, 0, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
    }

    /// Past in Flames reaches instants and sorceries only: creature cards do
    /// not count, one sorcery does.
    #[test]
    fn flashback_grant_needs_a_matching_card() {
        let (state, flames) = enabler_board(Enabler::PastInFlames, 4, 5, 0, 0, false);
        assert_eq!(
            kind(&enabler_verdict(&state, flames)),
            "graveyard_enabler_unusable"
        );
        let (state, flames) = enabler_board(Enabler::PastInFlames, 4, 0, 1, 0, false);
        assert_eq!(
            kind(&enabler_verdict(&state, flames)),
            "graveyard_enabler_usable"
        );
    }

    /// Breach first, then spells: castable instants in hand will reach the
    /// graveyard this turn and count. Yawgmoth's Will exiles them instead, and
    /// Past in Flames' flashback was locked in at resolution (CR 611.2c).
    #[test]
    fn later_arrivals_count_only_where_the_grant_reaches_them() {
        let (state, breach) = enabler_board(Enabler::Breach, 6, 0, 0, 4, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        // Two lands pay for Breach and leave nothing for the instants.
        let (state, breach) = enabler_board(Enabler::Breach, 2, 0, 0, 4, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        for enabler in [Enabler::PastInFlames, Enabler::Will] {
            let (state, spell) = enabler_board(enabler, 6, 0, 0, 4, false);
            assert_eq!(
                kind(&enabler_verdict(&state, spell)),
                "graveyard_enabler_unusable"
            );
        }
    }

    /// A cast payoff on our battlefield makes the cast itself the value.
    #[test]
    fn graveyard_enabler_with_a_cast_payoff_stands_down() {
        let (state, will) = enabler_board(Enabler::Will, 3, 0, 0, 0, true);
        assert_eq!(
            kind(&enabler_verdict(&state, will)),
            "graveyard_enabler_cast_payoff"
        );
    }

    /// Production path: the scored pool drops the blank Breach cast.
    #[test]
    fn blank_graveyard_enabler_is_dropped_from_the_scored_pool() {
        let config = crate::config::create_config(
            crate::config::AiDifficulty::VeryHard,
            crate::config::Platform::Wasm,
        );
        let scored = |state: &GameState, spell: ObjectId| {
            crate::search::score_candidates(state, P0, &config)
                .iter()
                .any(|(action, score)| {
                    matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == spell)
                        && score.is_finite()
                })
        };
        let (state, breach) = enabler_board(Enabler::Breach, 3, 0, 0, 0, false);
        assert!(
            engine::ai_support::candidate_actions(&state)
                .iter()
                .any(|candidate| matches!(
                    candidate.action,
                    GameAction::CastSpell { object_id, .. } if object_id == breach
                )),
            "reach guard: the engine issues the Breach cast"
        );
        assert!(!scored(&state, breach), "the blank Breach is vetoed");
        let (state, breach) = enabler_board(Enabler::Breach, 3, 4, 0, 0, false);
        assert!(scored(&state, breach), "a usable graveyard keeps the cast");
    }
}
