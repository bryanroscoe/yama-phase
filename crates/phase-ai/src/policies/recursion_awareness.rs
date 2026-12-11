use std::cmp::Reverse;

use engine::game::ability_utils::{build_resolved_from_def, build_target_slots};
use engine::game::casting::{
    activated_ability_definitions, activation_cost_before_target_selection, display_spell_cost,
    spell_objects_available_to_cast,
};
use engine::game::combat::has_summoning_sickness;
use engine::game::filter::{matches_target_filter, FilterContext};
use engine::game::game_object::GameObject;
use engine::game::keywords::{
    effective_disturb_cost, effective_escape_data, effective_flashback_cost, effective_mayhem_cost,
    object_has_effective_keyword_kind,
};
use engine::game::mana_abilities::{can_activate_mana_ability_now, is_mana_source_ability};
use engine::game::mana_sources::max_mana_yield;
use engine::game::quantity::resolve_quantity;
use engine::game::restrictions::{check_activation_restrictions, spell_confined_to_sorcery_timing};
use engine::types::ability::{
    AbilityCost, AbilityDefinition, AbilityKind, ActivationRestriction, AdditionalCost,
    ContinuousModification, CostCategory, CostObjectCount, DestinationConstraint, DiscardSelfScope,
    Duration, Effect, FilterProp, ManaProduction, ObjectScope, OriginConstraint, PlayerScope,
    QuantityExpr, QuantityRef, SacrificeRequirement, StaticDefinition, TargetFilter, TargetRef,
    TriggerConstraint, TriggerDefinition, TypedFilter,
};
use engine::types::actions::GameAction;
use engine::types::card_type::CoreType;
use engine::types::game_state::GameState;
use engine::types::identifiers::ObjectId;
use engine::types::keywords::{EscapeCost, FlashbackCost, Keyword, KeywordKind};
use engine::types::mana::ManaCost;
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::statics::StaticMode;
use engine::types::triggers::TriggerMode;
use engine::types::zones::Zone;

use crate::ability_chain::collect_chain_effects;
use crate::cast_facts::cast_facts_for_object;
use crate::features::lifegain::filter_is_opponent_scoped;
use crate::features::DeckFeatures;
use crate::tactical_gate::own_cast_payoff_on_battlefield;

use super::activation::turn_only;
use super::context::PolicyContext;
use super::effect_classify::{effect_polarity, EffectPolarity};
use super::registry::{DecisionKind, PolicyId, PolicyReason, PolicyVerdict, TacticalPolicy};
use super::ritual_sink::{activation_mana_value, own_main_phase};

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
    // Later arrivals only matter for a grant that reaches them; exclude
    // battlefield sacrifice-cost mana abilities here so every sacrificed
    // permanent's mana is counted at most once in `graveyard_fuel_in_reach`
    // (CR 118.3, CR 605.3a).
    let fuel = if enabler.counts_later_arrivals {
        let base_mana = non_sac_mana_capacity(ctx.state, ctx.ai_player);
        let enabler_cost = effective_spell_mana_value(ctx.state, ctx.ai_player, object);
        let reach = base_mana.saturating_sub(enabler_cost);
        let enabler_deficit = enabler_cost.saturating_sub(base_mana);
        graveyard_fuel_in_reach(ctx, object_id, reach, enabler_deficit)
    } else {
        GraveyardFuel::default()
    };
    if fuel.unbounded {
        return neutral("graveyard_enabler_filler");
    }
    let usable = enabler.grants.iter().any(|grant| {
        let affected = grant.affected();
        let matching_arrivals = if fuel.arriving_cards.is_empty() {
            0
        } else {
            let card_filter = without_zone_prop(affected, Zone::Graveyard);
            fuel.arriving_cards
                .iter()
                .filter(|&&id| matches_target_filter(ctx.state, id, &card_filter, &filter_context))
                .count() as u32
        };
        let matching = player
            .graveyard
            .iter()
            .filter(|&&id| {
                !fuel.leaving_graveyard_cards.contains(&id)
                    && matches_target_filter(ctx.state, id, affected, &filter_context)
            })
            .count() as u32
            + matching_arrivals
            // Lean optimistic for a veto policy when an arrival draws/mills
            // unknown library cards that could satisfy a non-universal filter.
            + u32::from(fuel.adds_unknown_cards);
        let arriving_count = fuel.arriving_cards.len() as u32 + fuel.extra_arriving_count;
        let leaving_count = fuel.leaving_graveyard_cards.len() as u32 + fuel.extra_exiled_count;
        let net_graveyard_size = (graveyard_size + arriving_count).saturating_sub(leaving_count);
        match grant {
            GraveyardAccess::Escape { exile, .. } => matching >= 1 && net_graveyard_size > *exile,
            GraveyardAccess::Cast { .. } => matching >= 1,
        }
    });
    if usable {
        return neutral("graveyard_enabler_usable");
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

fn filter_reaches_self(target: &TargetFilter) -> bool {
    !matches!(target, TargetFilter::Opponent) && !filter_is_opponent_scoped(Some(target))
}

/// Walks `ability`'s unconditional chain (`node.condition.is_none()`) to see
/// whether it puts cards into its controller's own graveyard: returns
/// `Some(false)` when milling, surveilling, digging unkept cards into the
/// graveyard, or drawing before discarding (self-contained fuel), `Some(true)`
/// when a bare self-discard needs at least one spare card in hand, and `None`
/// otherwise (CR 701.9a, CR 701.17a, CR 701.20e, CR 701.25a).
fn unconditional_graveyard_fill_needs_spare_hand(ability: &AbilityDefinition) -> Option<bool> {
    let mut seen_draw = false;
    let mut needs_hand = None;
    let mut cursor = Some(ability);
    while let Some(node) = cursor {
        if node.condition.is_none() {
            match &*node.effect {
                Effect::Draw { target, .. } if filter_reaches_self(target) => {
                    seen_draw = true;
                }
                Effect::Mill {
                    destination: Zone::Graveyard,
                    target,
                    ..
                }
                | Effect::Surveil { target, .. }
                    if filter_reaches_self(target) =>
                {
                    return Some(false)
                }
                Effect::Dig {
                    player,
                    rest_destination: None | Some(Zone::Graveyard),
                    rest_remainder,
                    rest_split_top_count: None,
                    ..
                } if filter_reaches_self(player) && rest_remainder.is_route() => {
                    return Some(false)
                }
                Effect::Discard { target, .. } | Effect::DiscardCard { target, .. }
                    if filter_reaches_self(target) =>
                {
                    if seen_draw {
                        return Some(false);
                    }
                    needs_hand = Some(true);
                }
                _ => {}
            }
        }
        cursor = node.sub_ability.as_deref();
    }
    needs_hand
}

/// Whether `ability`'s unconditional instructions put cards into its
/// controller's graveyard when `spare_hand_cards` other cards remain in hand.
fn effects_fill_own_graveyard(ability: &AbilityDefinition, spare_hand_cards: usize) -> bool {
    unconditional_graveyard_fill_needs_spare_hand(ability)
        .is_some_and(|needs_hand| !needs_hand || spare_hand_cards > 0)
}

/// CR 601.2f: effective mana value of casting `card`, applying active cost
/// reductions (`display_spell_cost`) when available.
pub(super) fn effective_spell_mana_value(
    state: &GameState,
    player: PlayerId,
    card: &GameObject,
) -> u32 {
    display_spell_cost(state, player, card.id)
        .as_ref()
        .unwrap_or(&card.mana_cost)
        .mana_value()
}

/// Strip `zone` constraints from `filter` so a permanent moving from the
/// battlefield or hand into the target zone can be tested against the
/// filter's type and controller rules.
fn without_zone_prop(filter: &TargetFilter, zone: Zone) -> TargetFilter {
    match filter {
        TargetFilter::Typed(typed) => {
            let properties = typed
                .properties
                .iter()
                .filter(|prop| match prop {
                    FilterProp::InZone { zone: z } if *z == zone => false,
                    FilterProp::InAnyZone { zones } if zones.contains(&zone) => false,
                    _ => true,
                })
                .cloned()
                .collect();
            TargetFilter::Typed(TypedFilter {
                type_filters: typed.type_filters.clone(),
                controller: typed.controller.clone(),
                properties,
            })
        }
        TargetFilter::Not { filter } => TargetFilter::Not {
            filter: Box::new(without_zone_prop(filter, zone)),
        },
        TargetFilter::Or { filters } => TargetFilter::Or {
            filters: filters
                .iter()
                .map(|inner| without_zone_prop(inner, zone))
                .collect(),
        },
        TargetFilter::And { filters } => TargetFilter::And {
            filters: filters
                .iter()
                .map(|inner| without_zone_prop(inner, zone))
                .collect(),
        },
        other => other.clone(),
    }
}

fn resolve_mana_count(
    state: &GameState,
    expr: &QuantityExpr,
    player: PlayerId,
    source: ObjectId,
) -> u32 {
    match expr {
        QuantityExpr::Fixed { value } => (*value).max(0) as u32,
        other => resolve_quantity(state, other, player, source).max(0) as u32,
    }
}

fn resolve_mana_count_with_paid(
    state: &GameState,
    expr: &QuantityExpr,
    player: PlayerId,
    source: ObjectId,
    paid: Option<&GameObject>,
) -> u32 {
    match expr {
        QuantityExpr::Ref {
            qty:
                QuantityRef::ObjectManaValue {
                    scope: ObjectScope::CostPaidObject,
                },
        } => paid.map_or(0, GameObject::effective_mana_value),
        other => resolve_mana_count(state, other, player, source),
    }
}

fn production_reads_cost_paid_mv(produced: &ManaProduction) -> bool {
    let is_paid_mv = |expr: &QuantityExpr| {
        matches!(
            expr,
            QuantityExpr::Ref {
                qty: QuantityRef::ObjectManaValue {
                    scope: ObjectScope::CostPaidObject,
                },
            }
        )
    };
    match produced {
        ManaProduction::Colorless { count }
        | ManaProduction::AnyOneColor { count, .. }
        | ManaProduction::AnyCombination { count, .. }
        | ManaProduction::ChosenColor { count, .. }
        | ManaProduction::NotedType { count }
        | ManaProduction::OpponentLandColors { count }
        | ManaProduction::AnyCombinationOfObjectColors { count, .. }
        | ManaProduction::AnyTypeProduceableBy { count, .. }
        | ManaProduction::AnyInCommandersColorIdentity { count, .. }
        | ManaProduction::AnyOneColorAmongPermanents { count, .. } => is_paid_mv(count),
        _ => false,
    }
}

fn mana_production_yield_with_paid(
    state: &GameState,
    player: PlayerId,
    source: ObjectId,
    produced: &ManaProduction,
    paid: Option<&GameObject>,
) -> u32 {
    match produced {
        ManaProduction::Fixed { colors, .. } => colors.len() as u32,
        ManaProduction::Colorless { count } => {
            resolve_mana_count_with_paid(state, count, player, source, paid)
        }
        ManaProduction::Mixed {
            colorless_count,
            colors,
        } => colorless_count.saturating_add(colors.len() as u32),
        ManaProduction::AnyOneColor {
            count,
            color_options,
            ..
        }
        | ManaProduction::AnyCombination {
            count,
            color_options,
        } => {
            if color_options.is_empty() {
                0
            } else {
                resolve_mana_count_with_paid(state, count, player, source, paid)
            }
        }
        ManaProduction::ChoiceAmongCombinations { options } => options
            .iter()
            .map(|combo| combo.len() as u32)
            .max()
            .unwrap_or(0),
        ManaProduction::ChosenColor { count, .. }
        | ManaProduction::NotedType { count }
        | ManaProduction::OpponentLandColors { count }
        | ManaProduction::AnyCombinationOfObjectColors { count, .. }
        | ManaProduction::AnyTypeProduceableBy { count, .. }
        | ManaProduction::AnyInCommandersColorIdentity { count, .. }
        | ManaProduction::AnyOneColorAmongPermanents { count, .. } => {
            resolve_mana_count_with_paid(state, count, player, source, paid)
        }
        ManaProduction::ChoiceAmongExiledColors { .. }
        | ManaProduction::DistinctColorsAmongPermanents { .. }
        | ManaProduction::TriggerEventManaType => 0,
    }
}

/// Unrestricted mana produced along `ability`'s unconditional chain (CR 106.1,
/// CR 106.6, CR 605.1a, CR 608.2k), resolving `CostPaidObject` against `paid`
/// when provided. Conditional `sub_ability` nodes skip mana credit.
fn ability_mana_yield_with_paid(
    state: &GameState,
    player: PlayerId,
    source: ObjectId,
    ability: &AbilityDefinition,
    paid: Option<&GameObject>,
) -> u32 {
    let mut total = 0u32;
    let mut cursor = Some(ability);
    while let Some(node) = cursor {
        if node.condition.is_none() {
            match &*node.effect {
                Effect::Mana {
                    produced,
                    restrictions,
                    ..
                } if restrictions.is_empty() => {
                    total = total.saturating_add(mana_production_yield_with_paid(
                        state, player, source, produced, paid,
                    ));
                }
                _ => {}
            }
        }
        cursor = node.sub_ability.as_deref();
    }
    total
}

fn ability_mana_yield(
    state: &GameState,
    player: PlayerId,
    source: ObjectId,
    ability: &AbilityDefinition,
) -> u32 {
    ability_mana_yield_with_paid(state, player, source, ability, None)
}

fn cost_sacrifices_other(cost: &AbilityCost) -> bool {
    let mut sacrifices_other = false;
    cost.for_each_cost_node(&mut |node| {
        if matches!(
            node,
            AbilityCost::Sacrifice(sacrifice) if !matches!(sacrifice.target, TargetFilter::SelfRef)
        ) {
            sacrifices_other = true;
        }
    });
    sacrifices_other
}

/// CR 118.3 + CR 605.3a: maximum mana `obj` can contribute on the battlefield
/// without activating any sacrifice-cost mana ability (either self-sacrificers
/// like Lotus Petal / Wild Cantor / Treasure / Eldrazi Spawn or external outlets
/// like Phyrexian Altar / Ashnod's Altar / KCI / Phyrexian Tower's sacrifice),
/// so sacrificed permanents are neither invented without fodder nor
/// double-counted across outlets.
fn non_sac_object_mana(state: &GameState, player: PlayerId, obj: &GameObject) -> u32 {
    let has_sac_mana = obj.abilities.iter().any(|ability| {
        ability.kind == AbilityKind::Activated
            && ability
                .activation_zone
                .is_none_or(|z| z == Zone::Battlefield)
            && ability
                .cost_categories()
                .contains(&CostCategory::SacrificesPermanent)
            && is_mana_source_ability(ability)
    });
    let mut best = if has_sac_mana {
        0
    } else {
        max_mana_yield(state, obj.id, player)
    };
    for (idx, ability) in obj.abilities.iter().enumerate() {
        if ability.kind != AbilityKind::Activated
            || !ability
                .activation_zone
                .is_none_or(|z| z == Zone::Battlefield)
        {
            continue;
        }
        if ability
            .cost_categories()
            .contains(&CostCategory::SacrificesPermanent)
        {
            continue;
        }
        // `max_mana_yield` already evaluates `{T}` abilities accurately
        // (including dynamic tap lands) when no sacrifice mana ability
        // masked them out.
        if !has_sac_mana && ability.cost_categories().contains(&CostCategory::TapsSelf) {
            continue;
        }
        if ability.condition.is_some()
            || (!ability.activation_restrictions.is_empty()
                && check_activation_restrictions(
                    state,
                    player,
                    obj.id,
                    idx,
                    &ability.activation_restrictions,
                )
                .is_err())
        {
            continue;
        }
        if !can_activate_mana_ability_now(state, player, obj.id, idx, ability) {
            continue;
        }
        let gross = ability_mana_yield(state, player, obj.id, ability);
        let act_mana = ability
            .cost
            .as_ref()
            .and_then(activation_mana_value)
            .unwrap_or(0);
        best = best.max(gross.saturating_sub(act_mana));
    }
    best
}

fn non_sac_mana_capacity(state: &GameState, ai_player: PlayerId) -> u32 {
    let pool = state
        .players
        .get(ai_player.0 as usize)
        .map_or(0, |p| p.mana_pool.total() as u32);
    let board: u32 = state
        .battlefield
        .iter()
        .filter_map(|id| state.objects.get(id))
        .filter(|obj| obj.controller == ai_player)
        .map(|obj| non_sac_object_mana(state, ai_player, obj))
        .sum();
    pool.saturating_add(board)
}

fn apply_mana_gain(reach: u32, deficit: u32, gained: u32) -> (u32, u32) {
    if deficit > 0 {
        let paid = gained.min(deficit);
        (reach.saturating_add(gained - paid), deficit - paid)
    } else {
        (reach.saturating_add(gained), 0)
    }
}

fn ability_has_legal_targets(
    state: &GameState,
    player: PlayerId,
    card_id: ObjectId,
    ability: &AbilityDefinition,
) -> bool {
    let resolved = build_resolved_from_def(ability, card_id, player);
    build_target_slots(state, &resolved).is_ok_and(|slots| {
        slots
            .iter()
            .all(|slot| slot.optional || !slot.legal_targets.is_empty())
    })
}

/// CR 603.2 + CR 603.3d + CR 603.4: whether putting `card` onto the
/// battlefield triggers an immediate unconditional self-ETB ability with legal
/// targets whose unconditional effects fill its controller's graveyard.
fn has_legal_etb_graveyard_filler(
    ctx: &PolicyContext<'_>,
    card: &GameObject,
    spare_hand_cards: usize,
) -> bool {
    cast_facts_for_object(card)
        .immediate_etb_triggers
        .into_iter()
        .any(|trigger| {
            if trigger.condition.is_some() {
                return false;
            }
            let Some(exec) = trigger.execute.as_deref() else {
                return false;
            };
            ability_has_legal_targets(ctx.state, ctx.ai_player, card.id, exec)
                && effects_fill_own_graveyard(exec, spare_hand_cards)
        })
}

fn trigger_valid_card_matches(
    state: &GameState,
    ai_player: PlayerId,
    watcher: &GameObject,
    valid_card: Option<&TargetFilter>,
    sacrificed: &GameObject,
    sacrificed_is_in_hand: bool,
) -> bool {
    match valid_card {
        None => true,
        Some(TargetFilter::SelfRef) => watcher.id == sacrificed.id,
        Some(filter) => {
            let filter_ctx = FilterContext::from_source_with_controller(watcher.id, ai_player);
            if sacrificed_is_in_hand {
                let effective = without_zone_prop(filter, Zone::Battlefield);
                matches_target_filter(state, sacrificed.id, &effective, &filter_ctx)
            } else {
                matches_target_filter(state, sacrificed.id, filter, &filter_ctx)
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn zone_change_clause_matches_sacrifice(
    state: &GameState,
    ai_player: PlayerId,
    watcher: &GameObject,
    origin: &OriginConstraint,
    destination: Option<Zone>,
    destination_constraint: &DestinationConstraint,
    valid_card: Option<&TargetFilter>,
    sacrificed: &GameObject,
    sacrificed_is_in_hand: bool,
    require_bf_or_gy_anchor: bool,
) -> bool {
    origin.matches_from(&Some(Zone::Battlefield))
        && destination.is_none_or(|z| z == Zone::Graveyard)
        && destination_constraint.matches_from(&Some(Zone::Graveyard))
        && (!require_bf_or_gy_anchor || !origin.is_any() || destination == Some(Zone::Graveyard))
        && trigger_valid_card_matches(
            state,
            ai_player,
            watcher,
            valid_card,
            sacrificed,
            sacrificed_is_in_hand,
        )
}

fn trigger_fires_on_sacrifice(
    state: &GameState,
    ai_player: PlayerId,
    watcher: &GameObject,
    trigger: &TriggerDefinition,
    sacrificed: &GameObject,
    sacrificed_is_in_hand: bool,
) -> bool {
    let zone_ok = if trigger.trigger_zones.is_empty() {
        true
    } else if watcher.id == sacrificed.id {
        // CR 603.6c + CR 603.10a: self-dies and self-LTB triggers record
        // `Graveyard` (and/or `Battlefield`) as the zone where the trigger is
        // matched after the permanent leaves the battlefield.
        trigger.trigger_zones.contains(&Zone::Battlefield)
            || trigger.trigger_zones.contains(&Zone::Graveyard)
    } else {
        trigger.trigger_zones.contains(&Zone::Battlefield)
    };
    if !zone_ok {
        return false;
    }
    if trigger.condition.is_some() || trigger.unless_pay.is_some() {
        return false;
    }
    let constraint_ok = match &trigger.constraint {
        None => true,
        Some(TriggerConstraint::OnlyDuringYourTurn) => state.active_player == ai_player,
        Some(_) => false,
    };
    if !constraint_ok {
        return false;
    }
    let trigger_origin = |default_origin: OriginConstraint| {
        if !trigger.origin_zones.is_empty() {
            OriginConstraint::OneOf(trigger.origin_zones.clone())
        } else if let Some(origin) = trigger.origin {
            OriginConstraint::Equals(origin)
        } else {
            default_origin
        }
    };
    match trigger.mode {
        TriggerMode::ChangesZone | TriggerMode::ChangesZoneAll => {
            if !trigger.zone_change_clauses.is_empty() {
                trigger.zone_change_clauses.iter().any(|clause| {
                    zone_change_clause_matches_sacrifice(
                        state,
                        ai_player,
                        watcher,
                        &clause.origin,
                        clause.destination,
                        &clause.destination_constraint,
                        clause.valid_card.as_ref(),
                        sacrificed,
                        sacrificed_is_in_hand,
                        true,
                    )
                })
            } else {
                let origin = trigger_origin(OriginConstraint::Any);
                zone_change_clause_matches_sacrifice(
                    state,
                    ai_player,
                    watcher,
                    &origin,
                    trigger.destination,
                    &trigger.destination_constraint,
                    trigger.valid_card.as_ref(),
                    sacrificed,
                    sacrificed_is_in_hand,
                    true,
                )
            }
        }
        TriggerMode::LeavesBattlefield => {
            let origin = trigger_origin(OriginConstraint::Equals(Zone::Battlefield));
            zone_change_clause_matches_sacrifice(
                state,
                ai_player,
                watcher,
                &origin,
                trigger.destination,
                &trigger.destination_constraint,
                trigger.valid_card.as_ref(),
                sacrificed,
                sacrificed_is_in_hand,
                false,
            )
        }
        TriggerMode::Sacrificed | TriggerMode::SacrificedOnce => trigger_valid_card_matches(
            state,
            ai_player,
            watcher,
            trigger.valid_card.as_ref(),
            sacrificed,
            sacrificed_is_in_hand,
        ),
        _ => false,
    }
}

/// CR 111.7 + CR 603.6c + CR 603.10a + CR 700.4 + CR 701.21a: whether sacrificing
/// `sacrificed` triggers any unconditional battlefield dies/LTB/sacrifice ability
/// (including `sacrificed`'s own trigger when cast from hand) with legal targets
/// that fills its controller's graveyard.
fn object_triggers_sacrifice_graveyard_filler(
    ctx: &PolicyContext<'_>,
    sacrificed: &GameObject,
    sacrificed_is_in_hand: bool,
    spare_hand_cards: usize,
) -> bool {
    let watcher_triggers_filler = |watcher: &GameObject| {
        watcher
            .trigger_definitions
            .iter_unchecked()
            .map(|entry| &entry.definition)
            .any(|trigger| {
                trigger_fires_on_sacrifice(
                    ctx.state,
                    ctx.ai_player,
                    watcher,
                    trigger,
                    sacrificed,
                    sacrificed_is_in_hand,
                ) && trigger.execute.as_deref().is_some_and(|exec| {
                    ability_has_legal_targets(ctx.state, ctx.ai_player, watcher.id, exec)
                        && effects_fill_own_graveyard(exec, spare_hand_cards)
                })
            })
    };
    if sacrificed_is_in_hand && watcher_triggers_filler(sacrificed) {
        return true;
    }
    ctx.state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|obj| obj.controller == ctx.ai_player)
        .any(watcher_triggers_filler)
}

/// Unrestricted mana produced by casting spell `card` from hand once its
/// additional costs are already accounted for (CR 106.1, CR 106.6, CR 601.2c,
/// CR 608.2k).
fn spell_mana_yield_ignoring_additional_cost(
    state: &GameState,
    player: PlayerId,
    card: &GameObject,
    paid: Option<&GameObject>,
) -> u32 {
    if !card.casting_restrictions.is_empty() {
        return 0;
    }
    let mut modal_best = 0u32;
    let mut total = 0u32;
    for ability in card
        .abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
    {
        if !ability_has_legal_targets(state, player, card.id, ability) {
            if card.modal.is_none() {
                return 0;
            }
            continue;
        }
        let yield_mana = ability_mana_yield_with_paid(state, player, card.id, ability, paid);
        if card.modal.is_some() {
            modal_best = modal_best.max(yield_mana);
        } else {
            total = total.saturating_add(yield_mana);
        }
    }
    if card.modal.is_some() {
        modal_best
    } else {
        total
    }
}

/// Unrestricted mana produced by casting instant/sorcery `card` from hand
/// (CR 106.1, CR 106.6, CR 601.2c), failing closed on mandatory additional
/// costs, casting restrictions, or illegal targets.
fn spell_mana_yield(state: &GameState, player: PlayerId, card: &GameObject) -> u32 {
    if matches!(
        card.additional_cost,
        Some(AdditionalCost::Required(_) | AdditionalCost::Choice(_))
    ) {
        return 0;
    }
    spell_mana_yield_ignoring_additional_cost(state, player, card, None)
}

fn spell_mana_reads_cost_paid_object_mv(card: &GameObject) -> bool {
    card.abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
        .any(|ability| {
            let mut cursor = Some(ability);
            while let Some(node) = cursor {
                if node.condition.is_none() {
                    if let Effect::Mana {
                        produced,
                        restrictions,
                        ..
                    } = &*node.effect
                    {
                        if restrictions.is_empty() && production_reads_cost_paid_mv(produced) {
                            return true;
                        }
                    }
                }
                cursor = node.sub_ability.as_deref();
            }
            false
        })
}

/// CR 601.3 + CR 601.2c: whether `card` passes casting restrictions and has
/// legal targets for its spell abilities (all non-modal abilities, or at least
/// one modal arm).
fn spell_has_legal_targets(state: &GameState, player: PlayerId, card: &GameObject) -> bool {
    if !card.casting_restrictions.is_empty() {
        return false;
    }
    let mut has_spell = false;
    let mut any_modal_legal = false;
    for ability in card
        .abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
    {
        has_spell = true;
        let legal = ability_has_legal_targets(state, player, card.id, ability);
        if card.modal.is_some() {
            any_modal_legal |= legal;
        } else if !legal {
            return false;
        }
    }
    !has_spell || card.modal.is_none() || any_modal_legal
}

/// Whether `card`'s unconditional resolution moves `card` somewhere other than
/// its owner's graveyard (e.g., Rousing Refrain exiling itself with time
/// counters).
fn spell_exiles_self_on_resolution(card: &GameObject) -> bool {
    if card.modal.is_some() {
        return false;
    }
    card.abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
        .any(|ability| {
            let mut cursor = Some(ability);
            while let Some(node) = cursor {
                if node.condition.is_none()
                    && matches!(
                        *node.effect,
                        Effect::ChangeZone {
                            target: TargetFilter::SelfRef,
                            destination,
                            ..
                        } if destination != Zone::Graveyard
                    )
                {
                    return true;
                }
                cursor = node.sub_ability.as_deref();
            }
            false
        })
}

/// Cards the AI can still put into its own graveyard this turn: `unbounded`
/// when a castable spell or reachable activation discards multiple cards or
/// mills into its graveyard, otherwise distinct cards arriving via spell
/// casts, hand-zone self-discards, castable self-sacrificers, or sacrifice
/// outlets (`arriving_cards`), paired with `consumed_hand_cards` so no hand card
/// is spent twice across routes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct GraveyardFuel {
    unbounded: bool,
    arriving_cards: Vec<ObjectId>,
    consumed_hand_cards: Vec<ObjectId>,
    leaving_graveyard_cards: Vec<ObjectId>,
    extra_arriving_count: u32,
    extra_exiled_count: u32,
    adds_unknown_cards: bool,
}

/// Upper bound on how many times `ability` can be activated this turn with
/// `reach` mana left and `returned_mana` produced per activation, returning
/// `None` when activations are bounded only by the permanents available to
/// sacrifice (e.g., free or self-funding repeatable sacrifice outlets).
#[allow(clippy::too_many_arguments)]
fn max_sacrifice_activations(
    ability: &AbilityDefinition,
    cost: &AbilityCost,
    categories: &[CostCategory],
    mana: u32,
    reach: u32,
    life: i32,
    returned_mana: u32,
    used_activations: usize,
) -> Option<usize> {
    let mut limit: Option<usize> = None;
    let cap = |limit: &mut Option<usize>, n: usize| {
        *limit = Some(limit.map_or(n, |cur| cur.min(n)));
    };
    if categories.iter().any(|category| {
        matches!(
            category,
            CostCategory::TapsSelf
                | CostCategory::UntapsSelf
                | CostCategory::PaysLoyalty // CR 606.3: once per turn
                | CostCategory::Exerts
                | CostCategory::ReturnsToHand
                | CostCategory::Unattaches
                | CostCategory::RemovesCounters
                | CostCategory::PaysEnergy
                | CostCategory::PaysSpeed
                | CostCategory::ExilesCards
                | CostCategory::TapsOtherCreatures
                | CostCategory::KeywordCost
        )
    }) {
        cap(&mut limit, 1usize.saturating_sub(used_activations));
    }
    cost.for_each_cost_node(&mut |node| match node {
        AbilityCost::Sacrifice(sacrifice) if matches!(sacrifice.target, TargetFilter::SelfRef) => {
            cap(&mut limit, 1usize.saturating_sub(used_activations));
        }
        AbilityCost::PayLife { amount } => match amount {
            // CR 119.4: life payment requires sufficient life; keep at least 1 life.
            QuantityExpr::Fixed { value } if *value > 0 => {
                cap(&mut limit, ((life - 1).max(0) / *value) as usize);
            }
            QuantityExpr::Fixed { .. } => {}
            _ => cap(&mut limit, 1usize.saturating_sub(used_activations)),
        },
        _ => {}
    });
    if mana > 0 {
        if mana > reach {
            cap(&mut limit, 0);
        } else if returned_mana < mana {
            let net = mana - returned_mana;
            let mana_cap = 1 + (reach - mana) / net;
            cap(&mut limit, mana_cap as usize);
        }
    }
    for restriction in &ability.activation_restrictions {
        match restriction {
            ActivationRestriction::OnlyOnceEachTurn | ActivationRestriction::OnlyOnce => {
                cap(&mut limit, 1usize.saturating_sub(used_activations));
            }
            ActivationRestriction::MaxTimesEachTurn { count } => {
                cap(
                    &mut limit,
                    (*count as usize).saturating_sub(used_activations),
                );
            }
            _ => {}
        }
    }
    limit
}

#[derive(Debug, Clone, Copy)]
struct SacrificeFodder {
    id: ObjectId,
    enters_graveyard: bool,
}

struct EligibleSacrificePermanents {
    others: Vec<SacrificeFodder>,
    self_entry: Option<SacrificeFodder>,
}

/// Scans `ctx.state.battlefield` for unconsumed permanents matching `filter`
/// that are controlled by `ctx.ai_player`, returning `others` plus an optional
/// `self_entry` (`candidate.id == source.id`). Each entry records non-token
/// ownership per CR 111.7 / CR 701.21a / CR 704.5d; `others` is prioritized as
/// sacrifice-triggered graveyard fillers, then non-token owned nonlands, then
/// lands, then tokens/borrowed permanents; `self_entry` is returned separately
/// so a source like Krark-Clan Ironworks is only sacrificed last (and never
/// assumed to remain on the battlefield to process subsequent hand fodder).
fn eligible_sacrifice_permanents(
    ctx: &PolicyContext<'_>,
    source: &GameObject,
    filter: &TargetFilter,
    consumed_bf_objects: &[ObjectId],
    already_counted: &[ObjectId],
    yielded: &[ObjectId],
    spare_hand_cards: usize,
) -> EligibleSacrificePermanents {
    let filter_context = FilterContext::from_source_with_controller(source.id, ctx.ai_player);
    let mut filler_fodder = Vec::new();
    let mut nonlands: Vec<(Reverse<u32>, SacrificeFodder)> = Vec::new();
    let mut lands = Vec::new();
    let mut other: Vec<(Reverse<u32>, SacrificeFodder)> = Vec::new();
    let mut self_entry = None;
    for candidate in ctx
        .state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|candidate| {
            candidate.controller == ctx.ai_player
                && !consumed_bf_objects.contains(&candidate.id)
                && !already_counted.contains(&candidate.id)
                && !yielded.contains(&candidate.id)
                && matches_target_filter(ctx.state, candidate.id, filter, &filter_context)
        })
    {
        let enters_graveyard = candidate.owner == ctx.ai_player && !candidate.is_token;
        let fodder = SacrificeFodder {
            id: candidate.id,
            enters_graveyard,
        };
        if candidate.id == source.id {
            self_entry = Some(fodder);
            continue;
        }
        if object_triggers_sacrifice_graveyard_filler(ctx, candidate, false, spare_hand_cards) {
            filler_fodder.push(fodder);
        } else if enters_graveyard {
            if candidate.card_types.core_types.contains(&CoreType::Land) {
                lands.push(fodder);
            } else {
                nonlands.push((Reverse(candidate.effective_mana_value()), fodder));
            }
        } else {
            other.push((Reverse(candidate.effective_mana_value()), fodder));
        }
    }
    nonlands.sort_by_key(|(mv, fodder)| (*mv, fodder.id));
    other.sort_by_key(|(mv, fodder)| (*mv, fodder.id));
    filler_fodder.extend(nonlands.into_iter().map(|(_, fodder)| fodder));
    filler_fodder.extend(lands);
    filler_fodder.extend(other.into_iter().map(|(_, fodder)| fodder));
    EligibleSacrificePermanents {
        others: filler_fodder,
        self_entry,
    }
}

#[derive(Debug, Clone, Copy)]
struct HandSacrificeCandidate {
    cast_mv: u32,
    triggers_filler: bool,
    is_land: bool,
    id: ObjectId,
}

struct HandSacrificeBudget<'a> {
    enabler_id: ObjectId,
    hand: &'a engine::im::Vector<ObjectId>,
    remaining_reach: &'a mut u32,
    enabler_deficit: &'a mut u32,
    land_drop_available: &'a mut bool,
    activation_mana: u32,
    returned_mana: u32,
    consumed_hand_cards: &'a [ObjectId],
    consumed_bf_objects: &'a mut Vec<ObjectId>,
    sacrificed_hand_objects: &'a mut Vec<ObjectId>,
    sacrifices_other: bool,
    allow_self_fodder: bool,
    spare_hand_cards: usize,
    found_sacrifice_filler: &'a mut bool,
    self_sacrificed: &'a mut bool,
}

/// Scans `budget.hand` for permanent cards matching `filter` that could enter
/// the battlefield this turn and be sacrificed by `source`: ordered cheapest
/// first (prioritizing sacrifice-triggered graveyard fillers, then nonlands
/// before lands).
fn eligible_hand_sacrifice_permanents(
    ctx: &PolicyContext<'_>,
    source: &GameObject,
    filter: &TargetFilter,
    already_counted: &[ObjectId],
    yielded: &[ObjectId],
    budget: &HandSacrificeBudget<'_>,
) -> Vec<HandSacrificeCandidate> {
    let card_filter = without_zone_prop(filter, Zone::Battlefield);
    let filter_context = FilterContext::from_source_with_controller(source.id, ctx.ai_player);
    let mut candidates = Vec::new();
    for &id in budget.hand {
        if id == budget.enabler_id
            || id == source.id
            || already_counted.contains(&id)
            || yielded.contains(&id)
            || budget.consumed_hand_cards.contains(&id)
        {
            continue;
        }
        let Some(card) = ctx.state.objects.get(&id) else {
            continue;
        };
        if card.card_types.core_types.contains(&CoreType::Instant)
            || card.card_types.core_types.contains(&CoreType::Sorcery)
        {
            continue;
        }
        if card.card_types.core_types.contains(&CoreType::Land) {
            if *budget.land_drop_available
                && matches_target_filter(ctx.state, card.id, &card_filter, &filter_context)
            {
                let triggers_filler = object_triggers_sacrifice_graveyard_filler(
                    ctx,
                    card,
                    true,
                    budget.spare_hand_cards.saturating_sub(1),
                );
                candidates.push(HandSacrificeCandidate {
                    cast_mv: 0,
                    triggers_filler,
                    is_land: true,
                    id: card.id,
                });
            }
            continue;
        }
        // CR 118.6 + CR 202.1b: `ManaCost::NoCost` cannot be cast from hand.
        if !matches!(card.mana_cost, ManaCost::Cost { .. }) {
            continue;
        }
        if matches_target_filter(ctx.state, card.id, &card_filter, &filter_context) {
            let cast_mv = effective_spell_mana_value(ctx.state, ctx.ai_player, card);
            let triggers_filler = object_triggers_sacrifice_graveyard_filler(
                ctx,
                card,
                true,
                budget.spare_hand_cards.saturating_sub(1),
            );
            candidates.push(HandSacrificeCandidate {
                cast_mv,
                triggers_filler,
                is_land: false,
                id: card.id,
            });
        }
    }
    candidates.sort_by_key(|c| (c.cast_mv, !c.triggers_filler, c.is_land, c.id));
    candidates
}

#[allow(clippy::too_many_arguments)]
fn plan_affordable_hand_fodder(
    hand_candidates: &[HandSacrificeCandidate],
    max_take: usize,
    mut avail: u32,
    mut deficit: u32,
    mut land_avail: bool,
    activation_mana: u32,
    returned_mana: u32,
    per_activation: usize,
    prior_bf_count: usize,
) -> (Vec<ObjectId>, u32, u32, bool) {
    let mut taken = Vec::new();
    let step_size = per_activation.max(1);
    for &cand in hand_candidates {
        if taken.len() >= max_take {
            break;
        }
        if cand.is_land && !land_avail {
            continue;
        }
        let completes_activation = (prior_bf_count + taken.len() + 1).is_multiple_of(step_size);
        let act_cost = if completes_activation {
            activation_mana
        } else {
            0
        };
        let step_cost = cand.cast_mv.saturating_add(act_cost);
        if step_cost <= avail {
            avail = avail.saturating_sub(step_cost);
            if completes_activation {
                (avail, deficit) = apply_mana_gain(avail, deficit, returned_mana);
            }
            if cand.is_land {
                land_avail = false;
            }
            taken.push(cand.id);
        }
    }
    (taken, avail, deficit, land_avail)
}

fn bf_net_reach(
    bf_total: usize,
    per_activation: usize,
    max_activations: Option<usize>,
    budget: &HandSacrificeBudget<'_>,
) -> (u32, u32) {
    if bf_total < per_activation || budget.activation_mana > *budget.remaining_reach {
        return (*budget.remaining_reach, *budget.enabler_deficit);
    }
    let bf_acts = (bf_total / per_activation).min(max_activations.unwrap_or(usize::MAX));
    if bf_acts == 0 {
        return (*budget.remaining_reach, *budget.enabler_deficit);
    }
    if budget.returned_mana >= budget.activation_mana {
        let net_per_act = budget.returned_mana - budget.activation_mana;
        apply_mana_gain(
            *budget.remaining_reach,
            *budget.enabler_deficit,
            net_per_act.saturating_mul(bf_acts as u32),
        )
    } else {
        let net_cost = budget.activation_mana - budget.returned_mana;
        (
            budget
                .remaining_reach
                .saturating_sub(net_cost.saturating_mul(bf_acts as u32)),
            *budget.enabler_deficit,
        )
    }
}

/// Checks whether any sacrifice-triggered graveyard filler in `hand_candidates`
/// can actually be cast and sacrificed through this outlet even if cheaper
/// non-filler fodder precedes it under a tight mana budget or single-use cap.
fn can_sacrifice_hand_filler(
    bf_total: usize,
    has_self_fodder: bool,
    hand_candidates: &[HandSacrificeCandidate],
    required_per_act: usize,
    max_activations: Option<usize>,
    budget: &HandSacrificeBudget<'_>,
) -> bool {
    if max_activations == Some(0) || !hand_candidates.iter().any(|c| c.triggers_filler) {
        return false;
    }
    let required = required_per_act.max(1);
    let total_bf = bf_total + usize::from(has_self_fodder);
    let try_fillers_at =
        |avail: u32, deficit: u32, land_avail: bool, rem_bf: usize, used_ids: &[ObjectId]| {
            if budget.activation_mana > avail {
                return false;
            }
            let hand_extra = (required - 1).saturating_sub(rem_bf);
            for &cand in hand_candidates {
                if !cand.triggers_filler
                    || used_ids.contains(&cand.id)
                    || (cand.is_land && !land_avail)
                {
                    continue;
                }
                let mut cost = cand.cast_mv.saturating_add(budget.activation_mana);
                if cost > avail {
                    continue;
                }
                let mut rem_land = land_avail && !cand.is_land;
                let mut picked_extra = 0usize;
                if hand_extra > 0 {
                    for &extra in hand_candidates {
                        if extra.id == cand.id || used_ids.contains(&extra.id) {
                            continue;
                        }
                        if extra.is_land && !rem_land {
                            continue;
                        }
                        cost = cost.saturating_add(extra.cast_mv);
                        if cost > avail {
                            break;
                        }
                        if extra.is_land {
                            rem_land = false;
                        }
                        picked_extra += 1;
                        if picked_extra == hand_extra {
                            break;
                        }
                    }
                }
                if picked_extra == hand_extra && cost <= avail {
                    let (_, after_deficit) =
                        apply_mana_gain(avail - cost, deficit, budget.returned_mana);
                    if after_deficit == 0 {
                        return true;
                    }
                }
            }
            false
        };

    if try_fillers_at(
        *budget.remaining_reach,
        *budget.enabler_deficit,
        *budget.land_drop_available,
        total_bf,
        &[],
    ) {
        return true;
    }

    if budget.returned_mana <= budget.activation_mana {
        return false;
    }

    let max_bf_acts =
        (bf_total / required).min(max_activations.map_or(usize::MAX, |cap| cap.saturating_sub(1)));
    let (bf_act_counts, count_len) = if max_bf_acts > 1 && required > 1 {
        ([max_bf_acts, max_bf_acts - 1], 2)
    } else {
        ([max_bf_acts, 0], 1)
    };
    for &prior_bf_acts in &bf_act_counts[..count_len] {
        let (mut sim_avail, mut sim_deficit) =
            bf_net_reach(bf_total, required, Some(prior_bf_acts), budget);
        let rem_bf = total_bf.saturating_sub(prior_bf_acts * required);
        let mut sim_land = *budget.land_drop_available;
        let mut acts_left = max_activations.map(|cap| cap.saturating_sub(prior_bf_acts));
        let mut used_ids = Vec::new();
        if try_fillers_at(sim_avail, sim_deficit, sim_land, rem_bf, &used_ids) {
            return true;
        }
        if required == 1 {
            while acts_left.is_none_or(|rem| rem > 1) {
                let find_step = |prefer_non_filler: bool| {
                    hand_candidates.iter().copied().find(|cand| {
                        (!prefer_non_filler || !cand.triggers_filler)
                            && !used_ids.contains(&cand.id)
                            && (!cand.is_land || sim_land)
                            && cand.cast_mv.saturating_add(budget.activation_mana) <= sim_avail
                            && budget.returned_mana
                                > cand.cast_mv.saturating_add(budget.activation_mana)
                    })
                };
                let Some(step) = find_step(true).or_else(|| find_step(false)) else {
                    break;
                };
                let step_cost = step.cast_mv.saturating_add(budget.activation_mana);
                (sim_avail, sim_deficit) =
                    apply_mana_gain(sim_avail - step_cost, sim_deficit, budget.returned_mana);
                if step.is_land {
                    sim_land = false;
                }
                if let Some(rem) = acts_left.as_mut() {
                    *rem = rem.saturating_sub(1);
                }
                used_ids.push(step.id);
                if try_fillers_at(sim_avail, sim_deficit, sim_land, rem_bf, &used_ids) {
                    return true;
                }
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn count_affordable_hand_fodder(
    hand_candidates: &[HandSacrificeCandidate],
    avail: u32,
    deficit: u32,
    land_avail: bool,
    activation_mana: u32,
    returned_mana: u32,
    per_activation: usize,
    prior_bf_count: usize,
) -> usize {
    let (taken, _, _, _) = plan_affordable_hand_fodder(
        hand_candidates,
        usize::MAX,
        avail,
        deficit,
        land_avail,
        activation_mana,
        returned_mana,
        per_activation,
        prior_bf_count,
    );
    taken.len()
}

fn take_affordable_hand_fodder(
    hand_candidates: &[HandSacrificeCandidate],
    max_take: usize,
    budget: &mut HandSacrificeBudget<'_>,
    per_activation: usize,
    prior_bf_count: usize,
) -> Vec<ObjectId> {
    let (taken, next_reach, next_deficit, next_land) = plan_affordable_hand_fodder(
        hand_candidates,
        max_take,
        *budget.remaining_reach,
        *budget.enabler_deficit,
        *budget.land_drop_available,
        budget.activation_mana,
        budget.returned_mana,
        per_activation,
        prior_bf_count,
    );
    *budget.remaining_reach = next_reach;
    *budget.enabler_deficit = next_deficit;
    *budget.land_drop_available = next_land;
    taken
}

fn collect_sacrifice_yields(
    ctx: &PolicyContext<'_>,
    source: &GameObject,
    cost: &AbilityCost,
    max_activations: Option<usize>,
    already_counted: &[ObjectId],
    hand_budget: &mut HandSacrificeBudget<'_>,
    yielded: &mut Vec<ObjectId>,
) -> usize {
    if max_activations == Some(0) {
        return 0;
    }
    match cost {
        AbilityCost::Sacrifice(sacrifice) => match &sacrifice.target {
            TargetFilter::SelfRef => {
                if hand_budget.consumed_bf_objects.contains(&source.id) {
                    return 0;
                }
                push_unique_id(hand_budget.consumed_bf_objects, source.id);
                *hand_budget.self_sacrificed = true;
                if !source.is_token
                    && source.owner == ctx.ai_player
                    && !already_counted.contains(&source.id)
                    && !yielded.contains(&source.id)
                {
                    yielded.push(source.id);
                }
                if !hand_budget.sacrifices_other
                    && hand_budget.activation_mana <= *hand_budget.remaining_reach
                {
                    if hand_budget.returned_mana >= hand_budget.activation_mana {
                        let net = hand_budget.returned_mana - hand_budget.activation_mana;
                        (*hand_budget.remaining_reach, *hand_budget.enabler_deficit) =
                            apply_mana_gain(
                                *hand_budget.remaining_reach,
                                *hand_budget.enabler_deficit,
                                net,
                            );
                    } else {
                        let net_cost = hand_budget.activation_mana - hand_budget.returned_mana;
                        *hand_budget.remaining_reach =
                            hand_budget.remaining_reach.saturating_sub(net_cost);
                    }
                }
                1
            }
            filter => {
                let EligibleSacrificePermanents {
                    others: mut bf_eligible,
                    self_entry: self_eligible,
                } = eligible_sacrifice_permanents(
                    ctx,
                    source,
                    filter,
                    hand_budget.consumed_bf_objects,
                    already_counted,
                    yielded,
                    hand_budget.spare_hand_cards,
                );
                let bf_total = bf_eligible.len();
                let hand_candidates = eligible_hand_sacrifice_permanents(
                    ctx,
                    source,
                    filter,
                    already_counted,
                    yielded,
                    hand_budget,
                );
                match &sacrifice.requirement {
                    SacrificeRequirement::ObjectCount {
                        bounds: CostObjectCount::Exactly { count },
                    } => {
                        let per_activation = (*count).max(1) as usize;
                        if can_sacrifice_hand_filler(
                            bf_total,
                            hand_budget.allow_self_fodder && self_eligible.is_some(),
                            &hand_candidates,
                            per_activation,
                            max_activations,
                            hand_budget,
                        ) {
                            *hand_budget.found_sacrifice_filler = true;
                        }
                        let prior_bf_remainder = bf_total % per_activation;
                        let (preview_reach, preview_deficit) =
                            bf_net_reach(bf_total, per_activation, max_activations, hand_budget);
                        let affordable_hand_count = count_affordable_hand_fodder(
                            &hand_candidates,
                            preview_reach,
                            preview_deficit,
                            *hand_budget.land_drop_available,
                            hand_budget.activation_mana,
                            hand_budget.returned_mana,
                            per_activation,
                            prior_bf_remainder,
                        );
                        let total_matching = bf_total + affordable_hand_count;
                        let possible = total_matching / per_activation;
                        let activations = max_activations.map_or(possible, |cap| cap.min(possible));
                        let total_needed = activations.saturating_mul(per_activation);
                        let bf_take = total_needed.min(bf_total);
                        let hand_needed = total_needed.saturating_sub(bf_take);
                        let (next_reach, next_deficit) =
                            bf_net_reach(bf_total, per_activation, Some(activations), hand_budget);
                        *hand_budget.remaining_reach = next_reach;
                        *hand_budget.enabler_deficit = next_deficit;
                        let taken_hand = take_affordable_hand_fodder(
                            &hand_candidates,
                            hand_needed,
                            hand_budget,
                            per_activation,
                            prior_bf_remainder,
                        );
                        let taken_hand_len = taken_hand.len();
                        for fodder in bf_eligible.iter().take(bf_take) {
                            push_unique_id(hand_budget.consumed_bf_objects, fodder.id);
                            if fodder.enters_graveyard {
                                yielded.push(fodder.id);
                            }
                        }
                        for id in taken_hand {
                            push_unique_id(hand_budget.sacrificed_hand_objects, id);
                            yielded.push(id);
                        }
                        let mut performed = (bf_take + taken_hand_len) / per_activation;
                        // If the source itself also satisfies the sacrifice
                        // filter (e.g., Krark-Clan Ironworks), allow at most
                        // one final activation after hand and other fodder run out.
                        if hand_budget.allow_self_fodder {
                            if let Some(self_fodder) = self_eligible {
                                let rem_bf = bf_total.saturating_sub(bf_take);
                                let under_cap = max_activations.is_none_or(|cap| performed < cap);
                                if under_cap
                                    && 1 + rem_bf >= per_activation
                                    && hand_budget.activation_mana <= *hand_budget.remaining_reach
                                {
                                    let rem_needed = per_activation - 1;
                                    for fodder in bf_eligible.iter().skip(bf_take).take(rem_needed)
                                    {
                                        push_unique_id(hand_budget.consumed_bf_objects, fodder.id);
                                        if fodder.enters_graveyard {
                                            yielded.push(fodder.id);
                                        }
                                    }
                                    push_unique_id(hand_budget.consumed_bf_objects, self_fodder.id);
                                    *hand_budget.self_sacrificed = true;
                                    if self_fodder.enters_graveyard {
                                        yielded.push(self_fodder.id);
                                    }
                                    if hand_budget.returned_mana >= hand_budget.activation_mana {
                                        let net =
                                            hand_budget.returned_mana - hand_budget.activation_mana;
                                        (
                                            *hand_budget.remaining_reach,
                                            *hand_budget.enabler_deficit,
                                        ) = apply_mana_gain(
                                            *hand_budget.remaining_reach,
                                            *hand_budget.enabler_deficit,
                                            net,
                                        );
                                    } else {
                                        let net_cost =
                                            hand_budget.activation_mana - hand_budget.returned_mana;
                                        *hand_budget.remaining_reach =
                                            hand_budget.remaining_reach.saturating_sub(net_cost);
                                    }
                                    performed += 1;
                                }
                            }
                        }
                        performed
                    }
                    SacrificeRequirement::ObjectCount {
                        bounds: CostObjectCount::AtLeast { count },
                    } => {
                        let has_self = hand_budget.allow_self_fodder && self_eligible.is_some();
                        if can_sacrifice_hand_filler(
                            bf_eligible.len(),
                            has_self,
                            &hand_candidates,
                            (*count).max(1) as usize,
                            max_activations,
                            hand_budget,
                        ) {
                            *hand_budget.found_sacrifice_filler = true;
                        }
                        if has_self {
                            if let Some(self_entry) = self_eligible {
                                bf_eligible.push(self_entry);
                            }
                        }
                        let bf_total = bf_eligible.len();
                        let bf_act_cap = if hand_budget.returned_mana < hand_budget.activation_mana
                        {
                            Some(max_activations.map_or(1, |m| m.min(1)))
                        } else {
                            max_activations
                        };
                        let (preview_reach, preview_deficit) =
                            bf_net_reach(bf_total, 1, bf_act_cap, hand_budget);
                        let affordable_hand_count = count_affordable_hand_fodder(
                            &hand_candidates,
                            preview_reach,
                            preview_deficit,
                            *hand_budget.land_drop_available,
                            hand_budget.activation_mana,
                            hand_budget.returned_mana,
                            1,
                            0,
                        );
                        let total_matching = bf_total + affordable_hand_count;
                        if total_matching >= (*count as usize) {
                            *hand_budget.remaining_reach = preview_reach;
                            *hand_budget.enabler_deficit = preview_deficit;
                            let taken_hand = take_affordable_hand_fodder(
                                &hand_candidates,
                                usize::MAX,
                                hand_budget,
                                1,
                                0,
                            );
                            let total_sacrificed = bf_eligible.len() + taken_hand.len();
                            for fodder in bf_eligible {
                                push_unique_id(hand_budget.consumed_bf_objects, fodder.id);
                                if fodder.enters_graveyard {
                                    yielded.push(fodder.id);
                                }
                            }
                            if has_self {
                                *hand_budget.self_sacrificed = true;
                            }
                            for id in taken_hand {
                                push_unique_id(hand_budget.sacrificed_hand_objects, id);
                                yielded.push(id);
                            }
                            let acts = (total_sacrificed / (*count).max(1) as usize).max(1);
                            max_activations.map_or(acts, |cap| cap.min(acts))
                        } else {
                            0
                        }
                    }
                    SacrificeRequirement::Variable
                    | SacrificeRequirement::All
                    | SacrificeRequirement::Aggregate { .. } => {
                        let has_self = hand_budget.allow_self_fodder && self_eligible.is_some();
                        if can_sacrifice_hand_filler(
                            bf_eligible.len(),
                            has_self,
                            &hand_candidates,
                            1,
                            max_activations,
                            hand_budget,
                        ) {
                            *hand_budget.found_sacrifice_filler = true;
                        }
                        if has_self {
                            if let Some(self_entry) = self_eligible {
                                bf_eligible.push(self_entry);
                            }
                        }
                        let bf_total = bf_eligible.len();
                        let bf_act_cap = if hand_budget.returned_mana < hand_budget.activation_mana
                        {
                            Some(max_activations.map_or(1, |m| m.min(1)))
                        } else {
                            max_activations
                        };
                        let (preview_reach, preview_deficit) =
                            bf_net_reach(bf_total, 1, bf_act_cap, hand_budget);
                        let affordable_hand_count = count_affordable_hand_fodder(
                            &hand_candidates,
                            preview_reach,
                            preview_deficit,
                            *hand_budget.land_drop_available,
                            hand_budget.activation_mana,
                            hand_budget.returned_mana,
                            1,
                            0,
                        );
                        let total_matching = bf_total + affordable_hand_count;
                        if total_matching > 0 {
                            *hand_budget.remaining_reach = preview_reach;
                            *hand_budget.enabler_deficit = preview_deficit;
                            let taken_hand = take_affordable_hand_fodder(
                                &hand_candidates,
                                usize::MAX,
                                hand_budget,
                                1,
                                0,
                            );
                            for fodder in bf_eligible {
                                push_unique_id(hand_budget.consumed_bf_objects, fodder.id);
                                if fodder.enters_graveyard {
                                    yielded.push(fodder.id);
                                }
                            }
                            if has_self {
                                *hand_budget.self_sacrificed = true;
                            }
                            for id in taken_hand {
                                push_unique_id(hand_budget.sacrificed_hand_objects, id);
                                yielded.push(id);
                            }
                            1
                        } else {
                            0
                        }
                    }
                }
            }
        },
        AbilityCost::Composite { costs } => {
            let mut composite_cap = max_activations;
            for child in costs {
                if let AbilityCost::Sacrifice(sacrifice) = child {
                    let child_cap = match &sacrifice.target {
                        TargetFilter::SelfRef => {
                            usize::from(!hand_budget.consumed_bf_objects.contains(&source.id))
                        }
                        filter => {
                            let eligible = eligible_sacrifice_permanents(
                                ctx,
                                source,
                                filter,
                                hand_budget.consumed_bf_objects,
                                already_counted,
                                yielded,
                                hand_budget.spare_hand_cards,
                            );
                            let bf_total = eligible.others.len()
                                + usize::from(
                                    hand_budget.allow_self_fodder && eligible.self_entry.is_some(),
                                );
                            let hand_candidates = eligible_hand_sacrifice_permanents(
                                ctx,
                                source,
                                filter,
                                already_counted,
                                yielded,
                                hand_budget,
                            );
                            let per_act = match &sacrifice.requirement {
                                SacrificeRequirement::ObjectCount {
                                    bounds: CostObjectCount::Exactly { count },
                                } => (*count).max(1) as usize,
                                _ => 1,
                            };
                            let (preview_reach, preview_deficit) =
                                bf_net_reach(bf_total, per_act, max_activations, hand_budget);
                            let total_matching = bf_total
                                + count_affordable_hand_fodder(
                                    &hand_candidates,
                                    preview_reach,
                                    preview_deficit,
                                    *hand_budget.land_drop_available,
                                    hand_budget.activation_mana,
                                    hand_budget.returned_mana,
                                    per_act,
                                    bf_total % per_act,
                                );
                            match &sacrifice.requirement {
                                SacrificeRequirement::ObjectCount {
                                    bounds: CostObjectCount::Exactly { count },
                                } => total_matching / (*count).max(1) as usize,
                                SacrificeRequirement::ObjectCount {
                                    bounds: CostObjectCount::AtLeast { count },
                                } => {
                                    if total_matching < (*count as usize) {
                                        0
                                    } else {
                                        usize::MAX
                                    }
                                }
                                SacrificeRequirement::Variable
                                | SacrificeRequirement::All
                                | SacrificeRequirement::Aggregate { .. } => {
                                    if total_matching == 0 {
                                        0
                                    } else {
                                        usize::MAX
                                    }
                                }
                            }
                        }
                    };
                    if child_cap != usize::MAX {
                        composite_cap =
                            Some(composite_cap.map_or(child_cap, |cur| cur.min(child_cap)));
                    }
                }
            }
            let mut performed = 0usize;
            if composite_cap != Some(0) {
                for child in costs {
                    performed = performed.max(collect_sacrifice_yields(
                        ctx,
                        source,
                        child,
                        composite_cap,
                        already_counted,
                        hand_budget,
                        yielded,
                    ));
                }
            }
            performed
        }
        AbilityCost::OneOf { costs } => {
            let mut performed = 0usize;
            for child in costs {
                performed = performed.max(collect_sacrifice_yields(
                    ctx,
                    source,
                    child,
                    max_activations,
                    already_counted,
                    hand_budget,
                    yielded,
                ));
            }
            performed
        }
        AbilityCost::PerCounter { base, .. } => collect_sacrifice_yields(
            ctx,
            source,
            base,
            max_activations,
            already_counted,
            hand_budget,
            yielded,
        ),
        _ => 0,
    }
}

/// Returns non-token permanents owned and controlled by `ctx.ai_player` (and
/// affordable matching permanents in hand) that reach the graveyard when
/// sacrificed to pay `cost` across up to `max_activations` activations this turn
/// (CR 701.21a), paired with the number of activations performed. Tokens vanish
/// rather than becoming graveyard cards (CR 111.7 / CR 704.5d), and stolen
/// permanents go to their owner's graveyard.
fn sacrifice_cost_yield_candidates(
    ctx: &PolicyContext<'_>,
    source: &GameObject,
    cost: &AbilityCost,
    max_activations: Option<usize>,
    already_counted: &[ObjectId],
    hand_budget: &mut HandSacrificeBudget<'_>,
) -> (Vec<ObjectId>, usize) {
    let mut yielded = Vec::new();
    let performed = collect_sacrifice_yields(
        ctx,
        source,
        cost,
        max_activations,
        already_counted,
        hand_budget,
        &mut yielded,
    );
    (yielded, performed)
}

/// Whether `cost` includes a sacrifice cost node that can sacrifice `card`
/// itself once on the battlefield (`SelfRef` or a filter matching `card`).
fn cost_can_sacrifice_self(
    state: &GameState,
    card: &GameObject,
    cost: &AbilityCost,
    controller: PlayerId,
) -> bool {
    let filter_context = FilterContext::from_source_with_controller(card.id, controller);
    let mut found = false;
    cost.for_each_cost_node(&mut |node| {
        if found {
            return;
        }
        let AbilityCost::Sacrifice(sacrifice) = node else {
            return;
        };
        found = match &sacrifice.target {
            TargetFilter::SelfRef => true,
            filter => matches_target_filter(state, card.id, filter, &filter_context),
        };
    });
    found
}

/// CR 119.4 allows paying life equal to the current total, so leaving at
/// least 1 life (`< remaining_life` when positive) keeps tactical lines safe.
fn life_cost_affordable(life_cost: i32, remaining_life: i32) -> bool {
    life_cost == 0 || life_cost < remaining_life
}

/// Total fixed non-negative life cost inside `cost`, failing closed (`None`)
/// on dynamic `PayLife` quantities or `OneOf` alternatives.
fn fixed_life_cost(cost: &AbilityCost) -> Option<i32> {
    match cost {
        AbilityCost::PayLife {
            amount: QuantityExpr::Fixed { value },
        } => (*value >= 0).then_some(*value),
        AbilityCost::PayLife { .. } | AbilityCost::OneOf { .. } => None,
        AbilityCost::Composite { costs } => costs
            .iter()
            .try_fold(0i32, |sum, c| sum.checked_add(fixed_life_cost(c)?)),
        AbilityCost::PerCounter { base, .. } => fixed_life_cost(base),
        _ => Some(0),
    }
}

#[derive(Debug, Default, Clone)]
struct HandZoneCostAcc {
    mana: u32,
    life: i32,
    discards_self: bool,
    exiles_self_from_hand: bool,
}

fn collect_hand_zone_cost(cost: &AbilityCost, acc: &mut HandZoneCostAcc, player_life: i32) -> bool {
    match cost {
        AbilityCost::Mana { cost } => {
            let ManaCost::Cost { .. } = cost else {
                return false;
            };
            acc.mana = acc.mana.saturating_add(cost.mana_value());
            true
        }
        AbilityCost::PayLife {
            amount: QuantityExpr::Fixed { value },
        } if *value >= 0 => {
            let Some(next) = acc.life.checked_add(*value) else {
                return false;
            };
            acc.life = next;
            true
        }
        AbilityCost::Discard {
            count: QuantityExpr::Fixed { value: 1 },
            filter: None,
            self_scope: DiscardSelfScope::SourceCard,
            ..
        } => {
            acc.discards_self = true;
            true
        }
        AbilityCost::Exile {
            count: 1,
            zone: Some(Zone::Hand) | None,
            filter: Some(TargetFilter::SelfRef),
        } => {
            acc.exiles_self_from_hand = true;
            true
        }
        AbilityCost::Composite { costs } => costs
            .iter()
            .all(|child| collect_hand_zone_cost(child, acc, player_life)),
        AbilityCost::OneOf { costs } => {
            let mut best: Option<HandZoneCostAcc> = None;
            for branch in costs {
                let mut branch_acc = acc.clone();
                if !collect_hand_zone_cost(branch, &mut branch_acc, player_life) {
                    continue;
                }
                if (branch_acc.discards_self && branch_acc.exiles_self_from_hand)
                    || !life_cost_affordable(branch_acc.life, player_life)
                {
                    continue;
                }
                let take = best.as_ref().is_none_or(|cur| {
                    (branch_acc.mana, branch_acc.life, !branch_acc.discards_self)
                        < (cur.mana, cur.life, !cur.discards_self)
                });
                if take {
                    best = Some(branch_acc);
                }
            }
            if let Some(chosen) = best {
                *acc = chosen;
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

#[derive(Debug, Clone, Copy)]
struct HandZoneCost {
    mana: u32,
    life: i32,
    discards_self: bool,
    exiles_self_from_hand: bool,
}

/// CR 113.6m + CR 702.29a + CR 601.2f + CR 602.2b: classifies an already-prepared
/// effective hand-zone activation cost from `activation_cost_before_target_selection`,
/// accepting only mana, fixed life, self-discard, and self-exile-from-hand costs.
fn classify_hand_zone_cost(cost: &AbilityCost, player_life: i32) -> Option<HandZoneCost> {
    let mut acc = HandZoneCostAcc::default();
    if !collect_hand_zone_cost(cost, &mut acc, player_life) {
        return None;
    }
    if acc.discards_self && acc.exiles_self_from_hand {
        return None;
    }
    Some(HandZoneCost {
        mana: acc.mana,
        life: acc.life,
        discards_self: acc.discards_self,
        exiles_self_from_hand: acc.exiles_self_from_hand,
    })
}

/// CR 602.1b + CR 602.2b: checks activation conditions, timing/turn
/// restrictions, and legal targets for a hand-zone activation before crediting
/// it as reachable graveyard fuel.
fn hand_activation_is_legal(
    state: &GameState,
    player: PlayerId,
    card_id: ObjectId,
    ability_idx: usize,
    ability: &AbilityDefinition,
) -> bool {
    if ability.condition.is_some() {
        return false;
    }
    if !ability.activation_restrictions.is_empty()
        && check_activation_restrictions(
            state,
            player,
            card_id,
            ability_idx,
            &ability.activation_restrictions,
        )
        .is_err()
    {
        return false;
    }
    ability_has_legal_targets(state, player, card_id, ability)
}

#[derive(Debug, Clone, Copy)]
struct HandGraveyardRoute {
    total_mana: u32,
    returned_mana: u32,
    life_cost: i32,
    card_id: ObjectId,
    is_land_drop: bool,
    enters_graveyard: bool,
    sacrificed_permanent: bool,
}

struct BfSacrificeOutlet<'a> {
    object: &'a GameObject,
    ability: &'a AbilityDefinition,
    cost: AbilityCost,
    categories: Vec<CostCategory>,
    mana: u32,
    returned_mana: u32,
    sacrifices_other: bool,
    tap_base_overlap: u32,
    life_cost: Option<i32>,
    used_activations: usize,
    self_sacrificed: bool,
}

struct FuelSimState {
    fuel: GraveyardFuel,
    remaining_reach: u32,
    remaining_life: i32,
    remaining_library: usize,
    enabler_deficit: u32,
    land_drop_available: bool,
    consumed_bf_objects: Vec<ObjectId>,
    sacrificed_hand_objects: Vec<ObjectId>,
    tapped_bf_objects: Vec<ObjectId>,
    found_sacrifice_filler: bool,
}

fn run_bf_sacrifice_outlet(
    ctx: &PolicyContext<'_>,
    hand: &engine::im::Vector<ObjectId>,
    enabler_id: ObjectId,
    outlet: &mut BfSacrificeOutlet<'_>,
    allow_self_fodder: bool,
    sim: &mut FuelSimState,
) -> bool {
    if outlet.self_sacrificed
        || (outlet.categories.contains(&CostCategory::TapsSelf)
            && sim.tapped_bf_objects.contains(&outlet.object.id))
    {
        return false;
    }
    let cost = &outlet.cost;
    if outlet.mana > sim.remaining_reach.saturating_sub(outlet.tap_base_overlap) {
        return false;
    }
    let max_activations = max_sacrifice_activations(
        outlet.ability,
        cost,
        &outlet.categories,
        outlet.mana,
        sim.remaining_reach,
        sim.remaining_life,
        outlet.returned_mana,
        outlet.used_activations,
    );
    if max_activations == Some(0) {
        return false;
    }
    let spare_hand_cards = hand
        .iter()
        .filter(|&&id| id != enabler_id && !sim.fuel.consumed_hand_cards.contains(&id))
        .count();
    let consumed_bf_before = sim.consumed_bf_objects.len();
    let consumed_hand_before = sim.fuel.consumed_hand_cards.len();
    let mut found_filler = false;
    let mut self_sacrificed = false;
    let (candidates, activations_performed) = {
        let mut hand_budget = HandSacrificeBudget {
            enabler_id,
            hand,
            remaining_reach: &mut sim.remaining_reach,
            enabler_deficit: &mut sim.enabler_deficit,
            land_drop_available: &mut sim.land_drop_available,
            activation_mana: outlet.mana,
            returned_mana: outlet.returned_mana,
            consumed_hand_cards: &sim.fuel.consumed_hand_cards,
            consumed_bf_objects: &mut sim.consumed_bf_objects,
            sacrificed_hand_objects: &mut sim.sacrificed_hand_objects,
            sacrifices_other: outlet.sacrifices_other,
            allow_self_fodder,
            spare_hand_cards,
            found_sacrifice_filler: &mut found_filler,
            self_sacrificed: &mut self_sacrificed,
        };
        sacrifice_cost_yield_candidates(
            ctx,
            outlet.object,
            cost,
            max_activations,
            &sim.fuel.arriving_cards,
            &mut hand_budget,
        )
    };
    if found_filler {
        sim.found_sacrifice_filler = true;
    }
    if self_sacrificed {
        outlet.self_sacrificed = true;
    }
    for id in candidates {
        push_unique_id(&mut sim.fuel.arriving_cards, id);
        push_unique_id(&mut sim.fuel.consumed_hand_cards, id);
    }
    if activations_performed > 0 {
        outlet.used_activations = outlet
            .used_activations
            .saturating_add(activations_performed);
        if outlet.categories.contains(&CostCategory::TapsSelf) {
            push_unique_id(&mut sim.tapped_bf_objects, outlet.object.id);
        }
        if let Some(lc) = outlet.life_cost {
            if lc > 0 {
                sim.remaining_life -= lc.saturating_mul(activations_performed as i32);
            }
        }
    }
    sim.consumed_bf_objects.len() > consumed_bf_before
        || sim.fuel.consumed_hand_cards.len() > consumed_hand_before
}

fn push_unique_id(list: &mut Vec<ObjectId>, id: ObjectId) {
    if !list.contains(&id) {
        list.push(id);
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_phase1_hand(
    nonland_phase1: &[HandGraveyardRoute],
    land_phase1: &[HandGraveyardRoute],
    remaining_reach: &mut u32,
    remaining_life: &mut i32,
    enabler_deficit: &mut u32,
    land_drop_available: &mut bool,
    fuel: &mut GraveyardFuel,
    sacrificed_hand_objects: &mut Vec<ObjectId>,
) {
    let run_nonlands = |remaining_reach: &mut u32,
                        remaining_life: &mut i32,
                        enabler_deficit: &mut u32,
                        fuel: &mut GraveyardFuel,
                        sacrificed_hand_objects: &mut Vec<ObjectId>| loop {
        let mut progressed = false;
        for &opt in nonland_phase1 {
            if !fuel.consumed_hand_cards.contains(&opt.card_id)
                && opt.total_mana <= *remaining_reach
                && life_cost_affordable(opt.life_cost, *remaining_life)
            {
                let spent = remaining_reach.saturating_sub(opt.total_mana);
                (*remaining_reach, *enabler_deficit) =
                    apply_mana_gain(spent, *enabler_deficit, opt.returned_mana);
                *remaining_life -= opt.life_cost;
                fuel.consumed_hand_cards.push(opt.card_id);
                if opt.sacrificed_permanent {
                    push_unique_id(sacrificed_hand_objects, opt.card_id);
                }
                if opt.enters_graveyard {
                    push_unique_id(&mut fuel.arriving_cards, opt.card_id);
                }
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    };
    run_nonlands(
        remaining_reach,
        remaining_life,
        enabler_deficit,
        fuel,
        sacrificed_hand_objects,
    );
    if *land_drop_available {
        if let Some(&best_land) = land_phase1
            .iter()
            .filter(|opt| {
                !fuel.consumed_hand_cards.contains(&opt.card_id)
                    && opt.total_mana <= *remaining_reach
                    && life_cost_affordable(opt.life_cost, *remaining_life)
            })
            .max_by_key(|opt| {
                (
                    opt.returned_mana.saturating_sub(opt.total_mana),
                    Reverse(opt.life_cost),
                    Reverse(opt.total_mana),
                )
            })
        {
            *land_drop_available = false;
            let spent = remaining_reach.saturating_sub(best_land.total_mana);
            (*remaining_reach, *enabler_deficit) =
                apply_mana_gain(spent, *enabler_deficit, best_land.returned_mana);
            *remaining_life -= best_land.life_cost;
            fuel.consumed_hand_cards.push(best_land.card_id);
            if best_land.sacrificed_permanent {
                push_unique_id(sacrificed_hand_objects, best_land.card_id);
            }
            if best_land.enters_graveyard {
                push_unique_id(&mut fuel.arriving_cards, best_land.card_id);
            }
            if best_land.returned_mana > best_land.total_mana {
                run_nonlands(
                    remaining_reach,
                    remaining_life,
                    enabler_deficit,
                    fuel,
                    sacrificed_hand_objects,
                );
            }
        }
    }
}

enum SpellAdditionalCostKind<'a> {
    ManaOrLife {
        extra_mana: u32,
        life_cost: i32,
    },
    Sacrifice {
        extra_mana: u32,
        life_cost: i32,
    },
    Discard {
        extra_mana: u32,
        life_cost: i32,
        count: usize,
        filter: Option<&'a TargetFilter>,
    },
}

/// CR 118.8: classifies a required or chosen spell additional cost into the
/// resource shape (`ManaOrLife`, `Sacrifice`, or `Discard`) tracked by
/// `graveyard_fuel_in_reach`.
fn classify_spell_additional_cost(cost: &AbilityCost) -> Option<SpellAdditionalCostKind<'_>> {
    struct Acc<'a> {
        extra_mana: u32,
        life_cost: i32,
        saw_sacrifice: bool,
        discard: Option<(usize, Option<&'a TargetFilter>)>,
    }
    fn visit<'a>(cost: &'a AbilityCost, acc: &mut Acc<'a>) -> bool {
        match cost {
            AbilityCost::Mana { cost } => {
                let ManaCost::Cost { .. } = cost else {
                    return false;
                };
                acc.extra_mana = acc.extra_mana.saturating_add(cost.mana_value());
                true
            }
            AbilityCost::PayLife {
                amount: QuantityExpr::Fixed { value },
            } if *value >= 0 => {
                let Some(next) = acc.life_cost.checked_add(*value) else {
                    return false;
                };
                acc.life_cost = next;
                true
            }
            AbilityCost::Sacrifice(_) => {
                if acc.saw_sacrifice {
                    return false;
                }
                acc.saw_sacrifice = true;
                true
            }
            AbilityCost::Discard {
                count: QuantityExpr::Fixed { value },
                filter,
                self_scope: DiscardSelfScope::FromHand,
                ..
            } if *value > 0 => {
                if acc.discard.is_some() {
                    return false;
                }
                acc.discard = Some((*value as usize, filter.as_ref()));
                true
            }
            AbilityCost::Composite { costs } => costs.iter().all(|c| visit(c, acc)),
            _ => false,
        }
    }
    let mut acc = Acc {
        extra_mana: 0,
        life_cost: 0,
        saw_sacrifice: false,
        discard: None,
    };
    if !visit(cost, &mut acc) {
        return None;
    }
    if acc.saw_sacrifice && acc.discard.is_some() {
        return None;
    }
    if acc.saw_sacrifice {
        Some(SpellAdditionalCostKind::Sacrifice {
            extra_mana: acc.extra_mana,
            life_cost: acc.life_cost,
        })
    } else if let Some((count, filter)) = acc.discard {
        Some(SpellAdditionalCostKind::Discard {
            extra_mana: acc.extra_mana,
            life_cost: acc.life_cost,
            count,
            filter,
        })
    } else {
        Some(SpellAdditionalCostKind::ManaOrLife {
            extra_mana: acc.extra_mana,
            life_cost: acc.life_cost,
        })
    }
}

struct HandSacrificeSpell<'a> {
    card: &'a GameObject,
    cost: &'a AbilityCost,
    total_mana: u32,
    fixed_returned_mana: u32,
    life_cost: i32,
    enters_graveyard: bool,
    fills_graveyard_on_resolve: bool,
    reads_paid_object_mv: bool,
}

struct HandDiscardSpell<'a> {
    card: &'a GameObject,
    discard_count: usize,
    discard_filter: Option<&'a TargetFilter>,
    total_mana: u32,
    fixed_returned_mana: u32,
    life_cost: i32,
    enters_graveyard: bool,
    fills_graveyard_on_resolve: bool,
}

struct HandSpellRoutes<'r, 'a> {
    hand_fillers: &'r mut Vec<(ObjectId, u32, i32)>,
    nonland_phase1: &'r mut Vec<HandGraveyardRoute>,
    nonland_phase2: &'r mut Vec<HandGraveyardRoute>,
    hand_mana_sac_spells: &'r mut Vec<HandSacrificeSpell<'a>>,
    hand_other_sac_spells: &'r mut Vec<HandSacrificeSpell<'a>>,
    hand_discard_spells: &'r mut Vec<HandDiscardSpell<'a>>,
}

/// CR 118.8 + CR 601.3 + CR 601.2c: routes spells with required or choice
/// additional costs into hand-fuel schedules once legal targets exist.
fn record_additional_cost_spell<'a>(
    ctx: &PolicyContext<'_>,
    card: &'a GameObject,
    base_mv: u32,
    is_instant_or_sorcery: bool,
    other_cards_in_hand: usize,
    routes: &mut HandSpellRoutes<'_, 'a>,
) {
    if !spell_has_legal_targets(ctx.state, ctx.ai_player, card) {
        return;
    }
    let costs: &[AbilityCost] = match card.additional_cost.as_ref() {
        Some(AdditionalCost::Required(cost)) => std::slice::from_ref(cost),
        Some(AdditionalCost::Choice(costs)) => costs.as_slice(),
        _ => return,
    };
    let fixed_returned_mana =
        spell_mana_yield_ignoring_additional_cost(ctx.state, ctx.ai_player, card, None);
    let enters_graveyard = is_instant_or_sorcery && !spell_exiles_self_on_resolution(card);
    let spell_fills_gy = |hand_after: usize| {
        if is_instant_or_sorcery {
            card.abilities
                .iter()
                .filter(|ability| ability.kind == AbilityKind::Spell)
                .any(|ability| effects_fill_own_graveyard(ability, hand_after))
        } else {
            has_legal_etb_graveyard_filler(ctx, card, hand_after)
        }
    };
    let reads_paid_object_mv = spell_mana_reads_cost_paid_object_mv(card);

    for cost in costs {
        let Some(kind) = classify_spell_additional_cost(cost) else {
            continue;
        };
        match kind {
            SpellAdditionalCostKind::ManaOrLife {
                extra_mana,
                life_cost,
            } => {
                let total_mana = base_mv.saturating_add(extra_mana);
                if spell_fills_gy(other_cards_in_hand.saturating_sub(1)) {
                    routes.hand_fillers.push((card.id, total_mana, life_cost));
                } else {
                    let route = HandGraveyardRoute {
                        total_mana,
                        returned_mana: fixed_returned_mana,
                        life_cost,
                        card_id: card.id,
                        is_land_drop: false,
                        enters_graveyard,
                        sacrificed_permanent: false,
                    };
                    if fixed_returned_mana >= total_mana
                        && (enters_graveyard || fixed_returned_mana > total_mana)
                    {
                        routes.nonland_phase1.push(route);
                    } else if enters_graveyard {
                        routes.nonland_phase2.push(route);
                    }
                }
            }
            SpellAdditionalCostKind::Sacrifice {
                extra_mana,
                life_cost,
            } => {
                let spell = HandSacrificeSpell {
                    card,
                    cost,
                    total_mana: base_mv.saturating_add(extra_mana),
                    fixed_returned_mana,
                    life_cost,
                    enters_graveyard,
                    fills_graveyard_on_resolve: spell_fills_gy(
                        other_cards_in_hand.saturating_sub(1),
                    ),
                    reads_paid_object_mv,
                };
                if spell.fixed_returned_mana >= spell.total_mana || spell.reads_paid_object_mv {
                    routes.hand_mana_sac_spells.push(spell);
                } else {
                    routes.hand_other_sac_spells.push(spell);
                }
            }
            SpellAdditionalCostKind::Discard {
                extra_mana,
                life_cost,
                count,
                filter,
            } => {
                routes.hand_discard_spells.push(HandDiscardSpell {
                    card,
                    discard_count: count,
                    discard_filter: filter,
                    total_mana: base_mv.saturating_add(extra_mana),
                    fixed_returned_mana,
                    life_cost,
                    enters_graveyard,
                    fills_graveyard_on_resolve: spell_fills_gy(
                        other_cards_in_hand.saturating_sub(1 + count),
                    ),
                });
            }
        }
    }
}

fn run_hand_sacrifice_spell(
    ctx: &PolicyContext<'_>,
    hand: &engine::im::Vector<ObjectId>,
    enabler_id: ObjectId,
    spell: &HandSacrificeSpell<'_>,
    sim: &mut FuelSimState,
) -> bool {
    if sim.fuel.consumed_hand_cards.contains(&spell.card.id)
        || spell.total_mana > sim.remaining_reach
        || !life_cost_affordable(spell.life_cost, sim.remaining_life)
    {
        return false;
    }
    let spare_hand_cards = hand
        .iter()
        .filter(|&&id| {
            id != enabler_id && id != spell.card.id && !sim.fuel.consumed_hand_cards.contains(&id)
        })
        .count();
    let consumed_bf_before = sim.consumed_bf_objects.len();
    let sac_hand_before = sim.sacrificed_hand_objects.len();
    let mut found_filler = false;
    let mut self_sacrificed = false;
    let (candidates, activations_performed) = {
        let mut hand_budget = HandSacrificeBudget {
            enabler_id,
            hand,
            remaining_reach: &mut sim.remaining_reach,
            enabler_deficit: &mut sim.enabler_deficit,
            land_drop_available: &mut sim.land_drop_available,
            activation_mana: spell.total_mana,
            returned_mana: spell.fixed_returned_mana,
            consumed_hand_cards: &sim.fuel.consumed_hand_cards,
            consumed_bf_objects: &mut sim.consumed_bf_objects,
            sacrificed_hand_objects: &mut sim.sacrificed_hand_objects,
            sacrifices_other: true,
            allow_self_fodder: false,
            spare_hand_cards,
            found_sacrifice_filler: &mut found_filler,
            self_sacrificed: &mut self_sacrificed,
        };
        sacrifice_cost_yield_candidates(
            ctx,
            spell.card,
            spell.cost,
            Some(1),
            &sim.fuel.arriving_cards,
            &mut hand_budget,
        )
    };
    if activations_performed == 0 {
        return false;
    }
    sim.remaining_life -= spell.life_cost;
    sim.fuel.consumed_hand_cards.push(spell.card.id);
    if spell.enters_graveyard {
        push_unique_id(&mut sim.fuel.arriving_cards, spell.card.id);
    }
    for id in candidates {
        push_unique_id(&mut sim.fuel.arriving_cards, id);
        push_unique_id(&mut sim.fuel.consumed_hand_cards, id);
    }
    if found_filler || spell.fills_graveyard_on_resolve {
        sim.found_sacrifice_filler = true;
    }
    if spell.reads_paid_object_mv {
        let paid_id = sim
            .consumed_bf_objects
            .get(consumed_bf_before)
            .copied()
            .or_else(|| sim.sacrificed_hand_objects.get(sac_hand_before).copied());
        if let Some(paid_obj) = paid_id.and_then(|id| ctx.state.objects.get(&id)) {
            let extra = spell_mana_yield_ignoring_additional_cost(
                ctx.state,
                ctx.ai_player,
                spell.card,
                Some(paid_obj),
            )
            .saturating_sub(spell.fixed_returned_mana);
            if extra > 0 {
                (sim.remaining_reach, sim.enabler_deficit) =
                    apply_mana_gain(sim.remaining_reach, sim.enabler_deficit, extra);
            }
        }
    }
    true
}

fn run_hand_discard_spell(
    ctx: &PolicyContext<'_>,
    hand: &engine::im::Vector<ObjectId>,
    enabler_id: ObjectId,
    spell: &HandDiscardSpell<'_>,
    sim: &mut FuelSimState,
) -> bool {
    if sim.fuel.consumed_hand_cards.contains(&spell.card.id)
        || spell.total_mana > sim.remaining_reach
        || !life_cost_affordable(spell.life_cost, sim.remaining_life)
    {
        return false;
    }
    let filter_ctx = FilterContext::from_source_with_controller(spell.card.id, ctx.ai_player);
    let card_filter = spell
        .discard_filter
        .map(|f| without_zone_prop(f, Zone::Hand));
    let mut discardable: Vec<(bool, Reverse<u32>, ObjectId)> = hand
        .iter()
        .copied()
        .filter(|&id| {
            id != enabler_id && id != spell.card.id && !sim.fuel.consumed_hand_cards.contains(&id)
        })
        .filter_map(|id| ctx.state.objects.get(&id))
        .filter(|obj| {
            card_filter
                .as_ref()
                .is_none_or(|f| matches_target_filter(ctx.state, obj.id, f, &filter_ctx))
        })
        .map(|obj| {
            let is_instant_or_sorcery = obj.card_types.core_types.contains(&CoreType::Instant)
                || obj.card_types.core_types.contains(&CoreType::Sorcery);
            (
                is_instant_or_sorcery,
                Reverse(obj.mana_cost.mana_value()),
                obj.id,
            )
        })
        .collect();
    if discardable.len() < spell.discard_count {
        return false;
    }
    discardable.sort();
    let spent = sim.remaining_reach.saturating_sub(spell.total_mana);
    (sim.remaining_reach, sim.enabler_deficit) =
        apply_mana_gain(spent, sim.enabler_deficit, spell.fixed_returned_mana);
    sim.remaining_life -= spell.life_cost;
    sim.fuel.consumed_hand_cards.push(spell.card.id);
    if spell.enters_graveyard {
        push_unique_id(&mut sim.fuel.arriving_cards, spell.card.id);
    }
    for (_, _, discarded_id) in discardable.into_iter().take(spell.discard_count) {
        sim.fuel.consumed_hand_cards.push(discarded_id);
        push_unique_id(&mut sim.fuel.arriving_cards, discarded_id);
    }
    if spell.fills_graveyard_on_resolve {
        sim.found_sacrifice_filler = true;
    }
    true
}

/// For an enabler that also reaches cards arriving later this turn (Breach),
/// the [`GraveyardFuel`] in reach with `reach` mana left: hand-zone
/// self-discard activations (CR 113.6m, CR 702.29a), hand-exile mana sources,
/// castable instants and sorceries, castable self-sacrificing permanents (and
/// one unplayed land drop), and the battlefield activated abilities whose costs
/// fit (CR 602.2, CR 119.4, CR 302.6), scheduling net-positive mana lines before
/// net-negative ones and comparing against skipping hand-exile mana when a
/// permanent could instead be cast and sacrificed.
fn graveyard_fuel_in_reach(
    ctx: &PolicyContext<'_>,
    enabler_id: ObjectId,
    reach: u32,
    enabler_deficit: u32,
) -> GraveyardFuel {
    let (with_exile, saw_hand_exile_mana) =
        graveyard_fuel_in_reach_inner(ctx, enabler_id, reach, enabler_deficit, true);
    if saw_hand_exile_mana && !with_exile.unbounded {
        let (without_exile, _) =
            graveyard_fuel_in_reach_inner(ctx, enabler_id, reach, enabler_deficit, false);
        if without_exile.unbounded
            || without_exile.arriving_cards.len() > with_exile.arriving_cards.len()
        {
            return without_exile;
        }
    }
    with_exile
}

fn graveyard_fuel_in_reach_inner(
    ctx: &PolicyContext<'_>,
    enabler_id: ObjectId,
    reach: u32,
    enabler_deficit: u32,
    allow_hand_exile_mana: bool,
) -> (GraveyardFuel, bool) {
    let fuel = GraveyardFuel::default();
    let Some(player) = ctx.state.players.get(ctx.ai_player.0 as usize) else {
        return (fuel, false);
    };
    let other_cards_in_hand = player.hand.iter().filter(|&&id| id != enabler_id).count();
    let mut hand_fillers: Vec<(ObjectId, u32, i32)> = Vec::new();
    let mut nonland_phase1: Vec<HandGraveyardRoute> = Vec::new();
    let mut nonland_phase2: Vec<HandGraveyardRoute> = Vec::new();
    let mut hand_mana_sac_spells: Vec<HandSacrificeSpell<'_>> = Vec::new();
    let mut hand_other_sac_spells: Vec<HandSacrificeSpell<'_>> = Vec::new();
    let mut hand_discard_spells: Vec<HandDiscardSpell<'_>> = Vec::new();
    let mut land_phase1: Vec<HandGraveyardRoute> = Vec::new();
    let mut land_phase2: Vec<HandGraveyardRoute> = Vec::new();
    let mut saw_hand_exile_mana = false;

    for card in player
        .hand
        .iter()
        .filter(|&&id| id != enabler_id)
        .filter_map(|id| ctx.state.objects.get(id))
    {
        // CR 113.6m + CR 702.29a + CR 601.2f + CR 602.2b: hand-zone activated
        // abilities (cycling, channel, hand-exile spirit guides, including
        // runtime-granted cycling) priced via the engine's activation-cost
        // authority so reductions such as Fluctuator apply.
        for (ability_idx, ability) in activated_ability_definitions(ctx.state, card.id)
            .into_iter()
            .filter(|(_, a)| {
                a.kind == AbilityKind::Activated && a.activation_zone == Some(Zone::Hand)
            })
        {
            if !hand_activation_is_legal(ctx.state, ctx.ai_player, card.id, ability_idx, &ability) {
                continue;
            }
            let Some(effective_cost) = activation_cost_before_target_selection(
                ctx.state,
                ctx.ai_player,
                card.id,
                ability_idx,
            ) else {
                continue;
            };
            let Some(hcost) = classify_hand_zone_cost(&effective_cost, player.life) else {
                continue;
            };
            let returned_mana = ability_mana_yield(ctx.state, ctx.ai_player, card.id, &ability);
            if effects_fill_own_graveyard(&ability, other_cards_in_hand.saturating_sub(1)) {
                hand_fillers.push((card.id, hcost.mana, hcost.life));
                continue;
            }
            if hcost.discards_self {
                let entry = HandGraveyardRoute {
                    total_mana: hcost.mana,
                    returned_mana,
                    life_cost: hcost.life,
                    card_id: card.id,
                    is_land_drop: false,
                    enters_graveyard: true,
                    sacrificed_permanent: false,
                };
                if returned_mana >= hcost.mana {
                    nonland_phase1.push(entry);
                } else {
                    nonland_phase2.push(entry);
                }
            } else if hcost.exiles_self_from_hand && returned_mana > hcost.mana {
                saw_hand_exile_mana = true;
                if allow_hand_exile_mana {
                    nonland_phase1.push(HandGraveyardRoute {
                        total_mana: hcost.mana,
                        returned_mana,
                        life_cost: hcost.life,
                        card_id: card.id,
                        is_land_drop: false,
                        enters_graveyard: false,
                        sacrificed_permanent: false,
                    });
                }
            }
        }

        let is_instant_or_sorcery = card.card_types.core_types.contains(&CoreType::Instant)
            || card.card_types.core_types.contains(&CoreType::Sorcery);
        if is_instant_or_sorcery {
            if matches!(card.mana_cost, ManaCost::Cost { .. }) {
                let mv = effective_spell_mana_value(ctx.state, ctx.ai_player, card);
                let hand_after_cast = other_cards_in_hand.saturating_sub(1);
                if matches!(
                    card.additional_cost,
                    Some(AdditionalCost::Required(_) | AdditionalCost::Choice(_))
                ) {
                    let mut routes = HandSpellRoutes {
                        hand_fillers: &mut hand_fillers,
                        nonland_phase1: &mut nonland_phase1,
                        nonland_phase2: &mut nonland_phase2,
                        hand_mana_sac_spells: &mut hand_mana_sac_spells,
                        hand_other_sac_spells: &mut hand_other_sac_spells,
                        hand_discard_spells: &mut hand_discard_spells,
                    };
                    record_additional_cost_spell(
                        ctx,
                        card,
                        mv,
                        true,
                        other_cards_in_hand,
                        &mut routes,
                    );
                } else if card
                    .abilities
                    .iter()
                    .filter(|ability| ability.kind == AbilityKind::Spell)
                    .any(|ability| effects_fill_own_graveyard(ability, hand_after_cast))
                {
                    hand_fillers.push((card.id, mv, 0));
                } else {
                    let returned_mana = spell_mana_yield(ctx.state, ctx.ai_player, card);
                    let enters_graveyard = !spell_exiles_self_on_resolution(card);
                    let route = HandGraveyardRoute {
                        total_mana: mv,
                        returned_mana,
                        life_cost: 0,
                        card_id: card.id,
                        is_land_drop: false,
                        enters_graveyard,
                        sacrificed_permanent: false,
                    };
                    if returned_mana >= mv && (enters_graveyard || returned_mana > mv) {
                        nonland_phase1.push(route);
                    } else if enters_graveyard {
                        nonland_phase2.push(route);
                    }
                }
            }
            continue;
        }
        if card.card_types.core_types.contains(&CoreType::Land) {
            if player.lands_played_this_turn != 0 {
                continue;
            }
            if has_legal_etb_graveyard_filler(ctx, card, other_cards_in_hand.saturating_sub(1)) {
                hand_fillers.push((card.id, 0, 0));
            }
            // CR 702.29b + CR 113.6m: battlefield-activated self-sacrifices only.
            for ability in card.abilities.iter().filter(|ability| {
                ability.kind == AbilityKind::Activated
                    && ability
                        .activation_zone
                        .is_none_or(|z| z == Zone::Battlefield)
            }) {
                let categories = ability.cost_categories();
                let act_mana = ability
                    .cost
                    .as_ref()
                    .and_then(activation_mana_value)
                    .unwrap_or(0);
                if !categories.contains(&CostCategory::SacrificesPermanent) {
                    continue;
                }
                let Some(cost) = ability.cost.as_ref() else {
                    continue;
                };
                let Some(life_cost) = fixed_life_cost(cost) else {
                    continue;
                };
                if cost_can_sacrifice_self(ctx.state, card, cost, ctx.ai_player)
                    && max_sacrifice_activations(
                        ability,
                        cost,
                        &categories,
                        0,
                        0,
                        player.life,
                        0,
                        0,
                    ) != Some(0)
                {
                    let returned_mana =
                        ability_mana_yield(ctx.state, ctx.ai_player, card.id, ability);
                    let entry = HandGraveyardRoute {
                        total_mana: act_mana,
                        returned_mana,
                        life_cost,
                        card_id: card.id,
                        is_land_drop: true,
                        enters_graveyard: true,
                        sacrificed_permanent: true,
                    };
                    if returned_mana >= act_mana {
                        land_phase1.push(entry);
                    } else {
                        land_phase2.push(entry);
                    }
                }
            }
            continue;
        }
        // CR 118.6 + CR 202.1b: `ManaCost::NoCost` cannot be cast from hand.
        if !matches!(card.mana_cost, ManaCost::Cost { .. }) {
            continue;
        }
        let card_mv = effective_spell_mana_value(ctx.state, ctx.ai_player, card);
        let hand_after_cast = other_cards_in_hand.saturating_sub(1);
        if matches!(
            card.additional_cost,
            Some(AdditionalCost::Required(_) | AdditionalCost::Choice(_))
        ) {
            let mut routes = HandSpellRoutes {
                hand_fillers: &mut hand_fillers,
                nonland_phase1: &mut nonland_phase1,
                nonland_phase2: &mut nonland_phase2,
                hand_mana_sac_spells: &mut hand_mana_sac_spells,
                hand_other_sac_spells: &mut hand_other_sac_spells,
                hand_discard_spells: &mut hand_discard_spells,
            };
            record_additional_cost_spell(
                ctx,
                card,
                card_mv,
                false,
                other_cards_in_hand,
                &mut routes,
            );
        } else if card.casting_restrictions.is_empty()
            && has_legal_etb_graveyard_filler(ctx, card, hand_after_cast)
        {
            hand_fillers.push((card.id, card_mv, 0));
        }
        for ability in card.abilities.iter().filter(|ability| {
            ability.kind == AbilityKind::Activated
                && ability
                    .activation_zone
                    .is_none_or(|z| z == Zone::Battlefield)
        }) {
            let categories = ability.cost_categories();
            // CR 302.6: non-haste creatures cannot pay `{T}` the turn they enter.
            if card.card_types.core_types.contains(&CoreType::Creature)
                && categories.contains(&CostCategory::TapsSelf)
                && !card.keywords.contains(&Keyword::Haste)
            {
                continue;
            }
            let act_mana = ability
                .cost
                .as_ref()
                .and_then(activation_mana_value)
                .unwrap_or(0);
            let total_mana = card_mv.saturating_add(act_mana);
            let Some(life_cost) = ability.cost.as_ref().map_or(Some(0), fixed_life_cost) else {
                continue;
            };
            if categories.contains(&CostCategory::Mills)
                || (categories.contains(&CostCategory::Discards) && hand_after_cast > 0)
                || effects_fill_own_graveyard(ability, hand_after_cast)
            {
                hand_fillers.push((card.id, total_mana, life_cost));
            }
            if categories.contains(&CostCategory::SacrificesPermanent)
                && ability.cost.as_ref().is_some_and(|cost| {
                    cost_can_sacrifice_self(ctx.state, card, cost, ctx.ai_player)
                        && max_sacrifice_activations(
                            ability,
                            cost,
                            &categories,
                            0,
                            0,
                            player.life,
                            0,
                            0,
                        ) != Some(0)
                })
            {
                let returned_mana = ability_mana_yield(ctx.state, ctx.ai_player, card.id, ability);
                let entry = HandGraveyardRoute {
                    total_mana,
                    returned_mana,
                    life_cost,
                    card_id: card.id,
                    is_land_drop: false,
                    enters_graveyard: true,
                    sacrificed_permanent: true,
                };
                if returned_mana >= total_mana {
                    nonland_phase1.push(entry);
                } else {
                    nonland_phase2.push(entry);
                }
            }
        }
    }

    nonland_phase1.sort_by_key(|opt| {
        (
            opt.total_mana,
            Reverse(opt.returned_mana.saturating_sub(opt.total_mana)),
            opt.life_cost,
            opt.card_id,
        )
    });
    let mut sim = FuelSimState {
        fuel,
        remaining_reach: reach,
        remaining_life: player.life,
        remaining_library: player.library.len(),
        enabler_deficit,
        land_drop_available: player.lands_played_this_turn == 0,
        consumed_bf_objects: Vec::new(),
        sacrificed_hand_objects: Vec::new(),
        tapped_bf_objects: Vec::new(),
        found_sacrifice_filler: false,
    };
    let hand_filler_ready = |&(card_id, cost, life): &(ObjectId, u32, i32),
                             avail: u32,
                             life_left: i32,
                             consumed: &[ObjectId]| {
        !consumed.contains(&card_id) && cost <= avail && life_cost_affordable(life, life_left)
    };
    if sim.enabler_deficit == 0
        && hand_fillers.iter().any(|entry| {
            hand_filler_ready(
                entry,
                sim.remaining_reach,
                sim.remaining_life,
                &sim.fuel.consumed_hand_cards,
            )
        })
    {
        sim.fuel.unbounded = true;
        return (sim.fuel, saw_hand_exile_mana);
    }
    apply_phase1_hand(
        &nonland_phase1,
        &land_phase1,
        &mut sim.remaining_reach,
        &mut sim.remaining_life,
        &mut sim.enabler_deficit,
        &mut sim.land_drop_available,
        &mut sim.fuel,
        &mut sim.sacrificed_hand_objects,
    );
    if sim.enabler_deficit == 0
        && hand_fillers.iter().any(|entry| {
            hand_filler_ready(
                entry,
                sim.remaining_reach,
                sim.remaining_life,
                &sim.fuel.consumed_hand_cards,
            )
        })
    {
        sim.fuel.unbounded = true;
        return (sim.fuel, saw_hand_exile_mana);
    }

    let mut bf_fillers: Vec<(u32, i32)> = Vec::new();
    let mut bf_mana_outlets: Vec<BfSacrificeOutlet<'_>> = Vec::new();
    let mut bf_other_outlets: Vec<BfSacrificeOutlet<'_>> = Vec::new();
    for object in ctx
        .state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|object| object.controller == ctx.ai_player)
    {
        // CR 702.29b + CR 113.6m: abilities restricted to hand/another zone
        // cannot be activated from the battlefield.
        for (ability_idx, ability) in object.abilities.iter().enumerate().filter(|(_, ability)| {
            ability.kind == AbilityKind::Activated
                && ability
                    .activation_zone
                    .is_none_or(|z| z == Zone::Battlefield)
        }) {
            let categories = ability.cost_categories();
            let effective_cost = ability.cost.as_ref().and_then(|_| {
                activation_cost_before_target_selection(
                    ctx.state,
                    ctx.ai_player,
                    object.id,
                    ability_idx,
                )
            });
            if ability.cost.is_some() && effective_cost.is_none() {
                continue;
            }
            let mana = effective_cost
                .as_ref()
                .and_then(activation_mana_value)
                .unwrap_or(0);
            // CR 302.6 + CR 702.10c: summoning-sick creatures without haste
            // cannot tap for abilities.
            if categories.contains(&CostCategory::TapsSelf)
                && (object.tapped || has_summoning_sickness(object))
            {
                continue;
            }
            let is_bf_filler = categories.contains(&CostCategory::Mills)
                || (categories.contains(&CostCategory::Discards) && other_cards_in_hand > 0)
                || effects_fill_own_graveyard(ability, other_cards_in_hand);
            if is_bf_filler {
                if let Some(life_cost) = effective_cost.as_ref().map_or(Some(0), fixed_life_cost) {
                    if sim.enabler_deficit == 0
                        && mana <= sim.remaining_reach
                        && life_cost_affordable(life_cost, sim.remaining_life)
                    {
                        sim.fuel.unbounded = true;
                        return (sim.fuel, saw_hand_exile_mana);
                    }
                    bf_fillers.push((mana, life_cost));
                }
            }
            if categories.contains(&CostCategory::SacrificesPermanent) {
                let Some(effective_cost) = effective_cost else {
                    continue;
                };
                let raw_returned_mana =
                    ability_mana_yield(ctx.state, ctx.ai_player, object.id, ability);
                let sacrifices_other = cost_sacrifices_other(&effective_cost);
                let tap_base_overlap = if categories.contains(&CostCategory::TapsSelf) {
                    non_sac_object_mana(ctx.state, ctx.ai_player, object)
                } else {
                    0
                };
                let (effective_mana, effective_returned_mana, gate_overlap) =
                    if raw_returned_mana >= tap_base_overlap {
                        (mana, raw_returned_mana - tap_base_overlap, tap_base_overlap)
                    } else {
                        (
                            mana.saturating_add(tap_base_overlap - raw_returned_mana),
                            0,
                            0,
                        )
                    };
                let life_cost = fixed_life_cost(&effective_cost);
                let outlet = BfSacrificeOutlet {
                    object,
                    ability,
                    cost: effective_cost,
                    categories,
                    mana: effective_mana,
                    returned_mana: effective_returned_mana,
                    sacrifices_other,
                    tap_base_overlap: gate_overlap,
                    life_cost,
                    used_activations: 0,
                    self_sacrificed: false,
                };
                if effective_returned_mana > 0 && effective_returned_mana >= effective_mana {
                    bf_mana_outlets.push(outlet);
                } else {
                    bf_other_outlets.push(outlet);
                }
            }
        }
    }

    bf_mana_outlets.sort_by_key(|outlet| {
        (
            outlet.mana,
            Reverse(outlet.returned_mana),
            outlet.sacrifices_other,
        )
    });
    let after_outlet_gain = |reach_before: u32, deficit_before: u32, sim: &mut FuelSimState| {
        if sim.remaining_reach <= reach_before && !(deficit_before > 0 && sim.enabler_deficit == 0)
        {
            return false;
        }
        apply_phase1_hand(
            &nonland_phase1,
            &land_phase1,
            &mut sim.remaining_reach,
            &mut sim.remaining_life,
            &mut sim.enabler_deficit,
            &mut sim.land_drop_available,
            &mut sim.fuel,
            &mut sim.sacrificed_hand_objects,
        );
        let bf_filler_ready = |&(cost, life): &(u32, i32)| {
            cost <= sim.remaining_reach && life_cost_affordable(life, sim.remaining_life)
        };
        if sim.enabler_deficit == 0
            && (hand_fillers.iter().any(|entry| {
                hand_filler_ready(
                    entry,
                    sim.remaining_reach,
                    sim.remaining_life,
                    &sim.fuel.consumed_hand_cards,
                )
            }) || bf_fillers.iter().any(bf_filler_ready))
        {
            sim.fuel.unbounded = true;
            return true;
        }
        false
    };
    hand_mana_sac_spells.sort_by_key(|s| {
        (
            s.total_mana,
            s.life_cost,
            Reverse(s.fixed_returned_mana),
            s.card.id,
        )
    });
    hand_other_sac_spells
        .sort_by_key(|s| (s.total_mana, s.life_cost, !s.enters_graveyard, s.card.id));
    hand_discard_spells.sort_by_key(|s| {
        (
            s.total_mana,
            s.life_cost,
            Reverse(s.discard_count),
            !s.enters_graveyard,
            s.card.id,
        )
    });

    loop {
        let mut progressed = false;
        for outlet in &mut bf_mana_outlets {
            let reach_before = sim.remaining_reach;
            let deficit_before = sim.enabler_deficit;
            if run_bf_sacrifice_outlet(ctx, &player.hand, enabler_id, outlet, false, &mut sim) {
                progressed = true;
                if after_outlet_gain(reach_before, deficit_before, &mut sim) {
                    return (sim.fuel, saw_hand_exile_mana);
                }
            }
        }
        for spell in &hand_mana_sac_spells {
            let reach_before = sim.remaining_reach;
            let deficit_before = sim.enabler_deficit;
            if run_hand_sacrifice_spell(ctx, &player.hand, enabler_id, spell, &mut sim) {
                progressed = true;
                if after_outlet_gain(reach_before, deficit_before, &mut sim) {
                    return (sim.fuel, saw_hand_exile_mana);
                }
            }
        }
        if progressed {
            continue;
        }
        let mut self_progressed = false;
        for outlet in &mut bf_mana_outlets {
            if !outlet.sacrifices_other {
                continue;
            }
            let reach_before = sim.remaining_reach;
            let deficit_before = sim.enabler_deficit;
            if run_bf_sacrifice_outlet(ctx, &player.hand, enabler_id, outlet, true, &mut sim) {
                if after_outlet_gain(reach_before, deficit_before, &mut sim) {
                    return (sim.fuel, saw_hand_exile_mana);
                }
                self_progressed = true;
                break;
            }
        }
        if !self_progressed {
            break;
        }
    }

    if sim.enabler_deficit > 0 {
        return (GraveyardFuel::default(), saw_hand_exile_mana);
    }

    for spell in &hand_other_sac_spells {
        run_hand_sacrifice_spell(ctx, &player.hand, enabler_id, spell, &mut sim);
    }
    for spell in &hand_discard_spells {
        run_hand_discard_spell(ctx, &player.hand, enabler_id, spell, &mut sim);
    }

    let spare_cards_available = player
        .hand
        .iter()
        .filter(|&&id| id != enabler_id && !sim.fuel.consumed_hand_cards.contains(&id))
        .count();
    let mut phase2_queue: Vec<Phase2Fuel<'_>> = nonland_phase2
        .into_iter()
        .chain(land_phase2)
        .map(Phase2Fuel::Hand)
        .collect();
    let mut seen_gy_ids = Vec::new();
    for id in spell_objects_available_to_cast(ctx.state, ctx.ai_player) {
        if seen_gy_ids.contains(&id) {
            continue;
        }
        seen_gy_ids.push(id);
        let Some(gy_spell) =
            classify_graveyard_fuel_spell(ctx, enabler_id, id, spare_cards_available)
        else {
            continue;
        };
        phase2_queue.push(Phase2Fuel::Graveyard(gy_spell));
    }
    phase2_queue.sort_by_key(|entry| match entry {
        Phase2Fuel::Hand(opt) => (
            opt.total_mana.saturating_sub(opt.returned_mana),
            opt.life_cost,
            Reverse(opt.returned_mana),
            0u8,
            opt.is_land_drop,
            opt.card_id,
        ),
        Phase2Fuel::Graveyard(gy) => (
            gy.mana_cost.saturating_sub(gy.returned_mana),
            gy.life_cost,
            Reverse(gy.returned_mana),
            1u8,
            false,
            gy.card.id,
        ),
    });
    for entry in phase2_queue {
        match entry {
            Phase2Fuel::Hand(opt) => {
                if opt.is_land_drop && !sim.land_drop_available {
                    continue;
                }
                if !sim.fuel.consumed_hand_cards.contains(&opt.card_id)
                    && opt.total_mana <= sim.remaining_reach
                    && life_cost_affordable(opt.life_cost, sim.remaining_life)
                {
                    sim.remaining_reach = sim
                        .remaining_reach
                        .saturating_sub(opt.total_mana)
                        .saturating_add(opt.returned_mana);
                    sim.remaining_life -= opt.life_cost;
                    if opt.is_land_drop {
                        sim.land_drop_available = false;
                    }
                    sim.fuel.consumed_hand_cards.push(opt.card_id);
                    if opt.sacrificed_permanent {
                        push_unique_id(&mut sim.sacrificed_hand_objects, opt.card_id);
                    }
                    if opt.enters_graveyard {
                        push_unique_id(&mut sim.fuel.arriving_cards, opt.card_id);
                    }
                }
            }
            Phase2Fuel::Graveyard(gy) => {
                run_graveyard_fuel_spell(ctx, &player.hand, enabler_id, &gy, &mut sim);
            }
        }
    }

    for outlet in &mut bf_other_outlets {
        run_bf_sacrifice_outlet(ctx, &player.hand, enabler_id, outlet, true, &mut sim);
    }

    let spare_hand_cards = player
        .hand
        .iter()
        .filter(|&&id| id != enabler_id && !sim.fuel.consumed_hand_cards.contains(&id))
        .count();
    let sacrificed_filler = sim.consumed_bf_objects.iter().any(|id| {
        ctx.state.objects.get(id).is_some_and(|obj| {
            object_triggers_sacrifice_graveyard_filler(ctx, obj, false, spare_hand_cards)
        })
    }) || sim.sacrificed_hand_objects.iter().any(|id| {
        ctx.state.objects.get(id).is_some_and(|obj| {
            object_triggers_sacrifice_graveyard_filler(ctx, obj, true, spare_hand_cards)
        })
    });
    if sim.found_sacrifice_filler || sacrificed_filler {
        sim.fuel.unbounded = true;
    }
    (sim.fuel, saw_hand_exile_mana)
}

#[derive(Debug, Clone, Copy)]
enum GraveyardHandDiscard {
    None,
    Land,
    Any,
}

struct GraveyardFuelSpell<'a> {
    card: &'a GameObject,
    mana_cost: u32,
    returned_mana: u32,
    life_cost: i32,
    exiles_self_or_leaves: bool,
    repeatable: bool,
    extra_exiled: u32,
    hand_discard: GraveyardHandDiscard,
}

enum Phase2Fuel<'a> {
    Hand(HandGraveyardRoute),
    Graveyard(GraveyardFuelSpell<'a>),
}

fn pure_mana_and_life_cost(cost: &AbilityCost) -> Option<(i32, u32)> {
    match cost {
        AbilityCost::Mana { .. } => Some((0, 0)),
        AbilityCost::PayLife {
            amount: QuantityExpr::Fixed { value },
        } if *value >= 0 => Some((*value, 0)),
        AbilityCost::Exile {
            count,
            zone: Some(Zone::Graveyard),
            filter: None,
        } => Some((0, *count)),
        AbilityCost::Composite { costs } => {
            costs.iter().try_fold((0i32, 0u32), |(life, exile), child| {
                let (cl, ce) = pure_mana_and_life_cost(child)?;
                Some((life.checked_add(cl)?, exile.saturating_add(ce)))
            })
        }
        AbilityCost::OneOf { costs } => costs.iter().filter_map(pure_mana_and_life_cost).min(),
        _ => None,
    }
}

#[derive(Default)]
struct SpellFillAcc {
    drawn_so_far: usize,
    spare_remaining: usize,
    added: u32,
    hand_used: usize,
    from_library: bool,
}

impl SpellFillAcc {
    fn apply_discard(&mut self, wanted: usize) {
        let actual = wanted.min(self.drawn_so_far + self.spare_remaining);
        let from_drawn = actual.min(self.drawn_so_far);
        self.drawn_so_far -= from_drawn;
        let from_hand = actual - from_drawn;
        self.spare_remaining -= from_hand;
        self.hand_used += from_hand;
        self.added += actual as u32;
        if from_drawn > 0 {
            self.from_library = true;
        }
    }
}

/// Walks `ability`'s unconditional chain in execution order while enforcing
/// `library_remaining` (CR 121.4 + CR 704.5b: drawing past the bottom of the
/// library returns `None`). Returns `(cards_added_to_own_graveyard,
/// extra_hand_cards_discarded, added_unknown_cards_from_library)`.
fn graveyard_spell_fill_count(
    state: &GameState,
    player_id: PlayerId,
    card: &GameObject,
    ability: &AbilityDefinition,
    library_remaining: &mut usize,
    spare_hand_cards: usize,
) -> Option<(u32, usize, bool)> {
    let mut acc = SpellFillAcc {
        spare_remaining: spare_hand_cards,
        ..SpellFillAcc::default()
    };
    let mut cursor = Some(ability);

    while let Some(node) = cursor {
        if node.condition.is_none() {
            match &*node.effect {
                Effect::Draw { target, count, .. } if filter_reaches_self(target) => {
                    let n = resolve_mana_count(state, count, player_id, card.id) as usize;
                    if n > *library_remaining {
                        return None;
                    }
                    *library_remaining -= n;
                    acc.drawn_so_far += n;
                }
                Effect::Discard { target, count, .. } if filter_reaches_self(target) => {
                    let wanted = match count {
                        QuantityExpr::Ref {
                            qty:
                                QuantityRef::HandSize {
                                    player: PlayerScope::Controller,
                                },
                        } => acc.drawn_so_far + acc.spare_remaining,
                        other => resolve_mana_count(state, other, player_id, card.id) as usize,
                    };
                    acc.apply_discard(wanted);
                }
                Effect::DiscardCard { target, count, .. } if filter_reaches_self(target) => {
                    acc.apply_discard(*count as usize);
                }
                Effect::Mill {
                    destination: Zone::Graveyard,
                    target,
                    count,
                    ..
                }
                | Effect::Surveil { target, count, .. }
                    if filter_reaches_self(target) =>
                {
                    let n = resolve_mana_count(state, count, player_id, card.id) as usize;
                    let actual = n.min(*library_remaining);
                    *library_remaining -= actual;
                    acc.added += actual as u32;
                    if actual > 0 {
                        acc.from_library = true;
                    }
                }
                Effect::Dig {
                    player,
                    count,
                    keep_count,
                    keep_count_expr,
                    up_to,
                    rest_destination: None | Some(Zone::Graveyard),
                    rest_remainder,
                    rest_split_top_count: None,
                    second_keep: None,
                    ..
                } if filter_reaches_self(player) && rest_remainder.is_route() => {
                    let n = resolve_mana_count(state, count, player_id, card.id) as usize;
                    let looked = n.min(*library_remaining);
                    *library_remaining -= looked;
                    let min_kept = if *up_to {
                        0
                    } else {
                        keep_count_expr
                            .as_ref()
                            .map(|expr| resolve_mana_count(state, expr, player_id, card.id))
                            .or(*keep_count)
                            .unwrap_or(1) as usize
                    };
                    let to_gy = looked.saturating_sub(min_kept);
                    acc.added += to_gy as u32;
                    if to_gy > 0 {
                        acc.from_library = true;
                    }
                }
                _ => {}
            }
        }
        cursor = node.sub_ability.as_deref();
    }
    Some((acc.added, acc.hand_used, acc.from_library))
}

fn eval_graveyard_spell_fill(
    state: &GameState,
    player_id: PlayerId,
    card: &GameObject,
    library_remaining: &mut usize,
    spare_hand_cards: usize,
) -> Option<(u32, usize, bool)> {
    let mut total_added = 0u32;
    let mut total_hand_used = 0usize;
    let mut any_from_library = false;

    let is_instant_or_sorcery = card.card_types.core_types.contains(&CoreType::Instant)
        || card.card_types.core_types.contains(&CoreType::Sorcery);
    if is_instant_or_sorcery {
        for ability in card
            .abilities
            .iter()
            .filter(|ability| ability.kind == AbilityKind::Spell)
        {
            let (added, hand_used, from_lib) = graveyard_spell_fill_count(
                state,
                player_id,
                card,
                ability,
                library_remaining,
                spare_hand_cards.saturating_sub(total_hand_used),
            )?;
            total_added = total_added.saturating_add(added);
            total_hand_used += hand_used;
            any_from_library |= from_lib;
        }
    } else {
        for entry in card.trigger_definitions.iter_unchecked() {
            let trigger = &entry.definition;
            if trigger.optional
                || trigger.condition.is_some()
                || trigger.constraint.is_some()
                || trigger.mode != TriggerMode::ChangesZone
                || trigger.destination != Some(Zone::Battlefield)
                || !trigger
                    .valid_card
                    .as_ref()
                    .is_none_or(|f| matches!(f, TargetFilter::SelfRef))
            {
                continue;
            }
            if let Some(execute) = trigger.execute.as_deref() {
                let (added, hand_used, from_lib) = graveyard_spell_fill_count(
                    state,
                    player_id,
                    card,
                    execute,
                    library_remaining,
                    spare_hand_cards.saturating_sub(total_hand_used),
                )?;
                total_added = total_added.saturating_add(added);
                total_hand_used += hand_used;
                any_from_library |= from_lib;
            }
        }
    }
    Some((total_added, total_hand_used, any_from_library))
}

fn classify_graveyard_fuel_spell<'a>(
    ctx: &PolicyContext<'a>,
    enabler_id: ObjectId,
    object_id: ObjectId,
    spare_cards_upper_bound: usize,
) -> Option<GraveyardFuelSpell<'a>> {
    if object_id == enabler_id {
        return None;
    }
    let card = ctx.state.objects.get(&object_id)?;
    if card.zone != Zone::Graveyard
        || card.owner != ctx.ai_player
        || card.modal.is_some()
        || card.back_face.as_ref().is_some_and(|back| {
            matches!(
                back.layout_kind,
                Some(
                    engine::types::card::LayoutKind::Adventure
                        | engine::types::card::LayoutKind::Omen
                )
            )
        })
        || matches!(
            card.additional_cost,
            Some(AdditionalCost::Required(_) | AdditionalCost::Choice(_))
        )
    {
        return None;
    }
    if !(own_main_phase(ctx)
        || !spell_confined_to_sorcery_timing(ctx.state, ctx.ai_player, card.id))
    {
        return None;
    }
    if !spell_has_legal_targets(ctx.state, ctx.ai_player, card) {
        return None;
    }
    let display_cost = display_spell_cost(ctx.state, ctx.ai_player, card.id)?;
    let ManaCost::Cost { .. } = display_cost else {
        return None;
    };
    let mana_cost = display_cost.mana_value();

    let is_instant_or_sorcery = card.card_types.core_types.contains(&CoreType::Instant)
        || card.card_types.core_types.contains(&CoreType::Sorcery);
    let self_exiles = spell_exiles_self_on_resolution(card);
    let (exiles_self_or_leaves, repeatable, extra_exiled, life_cost, hand_discard) =
        if let Some((_, residual)) = effective_escape_data(ctx.state, card.id) {
            let (life, exile) = pure_mana_and_life_cost(&residual)?;
            let leaves = !is_instant_or_sorcery || self_exiles;
            (leaves, !leaves, exile, life, GraveyardHandDiscard::None)
        } else if object_has_effective_keyword_kind(ctx.state, card.id, KeywordKind::Retrace) {
            if !is_instant_or_sorcery || self_exiles {
                return None;
            }
            (false, true, 0, 0, GraveyardHandDiscard::Land)
        } else if object_has_effective_keyword_kind(ctx.state, card.id, KeywordKind::Harmonize) {
            (true, false, 0, 0, GraveyardHandDiscard::None)
        } else if card.discarded_turn == Some(ctx.state.turn_number)
            && effective_mayhem_cost(ctx.state, card.id).is_some()
        {
            // CR 702.187a-b + CR 400.7: returning from the stack is not being
            // discarded, so a Mayhem spell is castable at most once per discard.
            (
                !is_instant_or_sorcery || self_exiles,
                false,
                0,
                0,
                GraveyardHandDiscard::None,
            )
        } else if let Some(flashback) = effective_flashback_cost(ctx.state, card.id) {
            let life = match flashback {
                FlashbackCost::Mana(_) => 0,
                FlashbackCost::NonMana(ref cost) => {
                    let (life, exile) = pure_mana_and_life_cost(cost)?;
                    if exile > 0 {
                        return None;
                    }
                    life
                }
            };
            (true, false, 0, life, GraveyardHandDiscard::None)
        } else if object_has_effective_keyword_kind(ctx.state, card.id, KeywordKind::Aftermath)
            || effective_disturb_cost(ctx.state, card.id).is_some()
        {
            // CR 702.127a + CR 702.146a: Aftermath and Disturb cast the back
            // face, whose spell/ETB abilities live on `card.back_face` rather
            // than `card.abilities`; fail closed rather than reading the front.
            return None;
        } else if object_has_effective_keyword_kind(ctx.state, card.id, KeywordKind::JumpStart) {
            (true, false, 0, 0, GraveyardHandDiscard::Any)
        } else {
            // Standing GraveyardCastPermission / PlayFromExile: assume the cast
            // leaves the graveyard so an exiled spell or battlefield permanent is
            // never over-credited.
            (true, false, 0, 0, GraveyardHandDiscard::None)
        };

    let mut library_remaining = ctx
        .state
        .players
        .get(ctx.ai_player.0 as usize)
        .map_or(0, |p| p.library.len());
    let (added_from_effect, _, _) = eval_graveyard_spell_fill(
        ctx.state,
        ctx.ai_player,
        card,
        &mut library_remaining,
        spare_cards_upper_bound,
    )?;
    let discard_bonus = u32::from(!matches!(hand_discard, GraveyardHandDiscard::None));
    let departure = u32::from(exiles_self_or_leaves).saturating_add(extra_exiled);
    if added_from_effect.saturating_add(discard_bonus) <= departure {
        return None;
    }

    let returned_mana = if is_instant_or_sorcery {
        spell_mana_yield(ctx.state, ctx.ai_player, card)
    } else {
        0
    };
    Some(GraveyardFuelSpell {
        card,
        mana_cost,
        returned_mana,
        life_cost,
        exiles_self_or_leaves,
        repeatable,
        extra_exiled,
        hand_discard,
    })
}

fn run_graveyard_fuel_spell(
    ctx: &PolicyContext<'_>,
    hand: &engine::im::Vector<ObjectId>,
    enabler_id: ObjectId,
    gy: &GraveyardFuelSpell<'_>,
    sim: &mut FuelSimState,
) {
    loop {
        if gy.mana_cost > sim.remaining_reach
            || !life_cost_affordable(gy.life_cost, sim.remaining_life)
        {
            break;
        }
        if gy.extra_exiled > 0 {
            let base_gy = ctx
                .state
                .players
                .get(ctx.ai_player.0 as usize)
                .map_or(0, |p| p.graveyard.len()) as u32;
            let available_other_gy = base_gy
                .saturating_add(sim.fuel.arriving_cards.len() as u32)
                .saturating_add(sim.fuel.extra_arriving_count)
                .saturating_sub(
                    (sim.fuel.leaving_graveyard_cards.len() as u32)
                        .saturating_add(sim.fuel.extra_exiled_count)
                        .saturating_add(1),
                );
            if gy.extra_exiled > available_other_gy {
                break;
            }
        }
        let unconsumed: Vec<ObjectId> = hand
            .iter()
            .copied()
            .filter(|&id| id != enabler_id && !sim.fuel.consumed_hand_cards.contains(&id))
            .collect();
        let cost_discard_id = match gy.hand_discard {
            GraveyardHandDiscard::None => None,
            GraveyardHandDiscard::Land => {
                let Some(land_id) = unconsumed.iter().copied().find(|id| {
                    ctx.state
                        .objects
                        .get(id)
                        .is_some_and(|obj| obj.card_types.core_types.contains(&CoreType::Land))
                }) else {
                    break;
                };
                Some(land_id)
            }
            GraveyardHandDiscard::Any => {
                let Some(&card_id) = unconsumed.first() else {
                    break;
                };
                Some(card_id)
            }
        };
        let remaining_spare = unconsumed
            .len()
            .saturating_sub(usize::from(cost_discard_id.is_some()));
        let mut library_remaining = sim.remaining_library;
        let Some((added_from_effect, hand_used, from_library)) = eval_graveyard_spell_fill(
            ctx.state,
            ctx.ai_player,
            gy.card,
            &mut library_remaining,
            remaining_spare,
        ) else {
            break;
        };
        let discard_bonus = u32::from(cost_discard_id.is_some());
        let departure = u32::from(gy.exiles_self_or_leaves).saturating_add(gy.extra_exiled);
        if added_from_effect.saturating_add(discard_bonus) <= departure {
            break;
        }

        let lib_before = sim.remaining_library;
        let consumed_before = sim.fuel.consumed_hand_cards.len();

        sim.remaining_library = library_remaining;
        sim.remaining_reach = sim
            .remaining_reach
            .saturating_sub(gy.mana_cost)
            .saturating_add(gy.returned_mana);
        sim.remaining_life -= gy.life_cost;
        if gy.exiles_self_or_leaves {
            push_unique_id(&mut sim.fuel.leaving_graveyard_cards, gy.card.id);
        }
        sim.fuel.extra_exiled_count = sim.fuel.extra_exiled_count.saturating_add(gy.extra_exiled);
        if let Some(discard_id) = cost_discard_id {
            push_unique_id(&mut sim.fuel.consumed_hand_cards, discard_id);
            push_unique_id(&mut sim.fuel.arriving_cards, discard_id);
        }
        let effect_hand_ids: Vec<ObjectId> = unconsumed
            .into_iter()
            .filter(|&id| Some(id) != cost_discard_id)
            .take(hand_used)
            .collect();
        for id in effect_hand_ids {
            push_unique_id(&mut sim.fuel.consumed_hand_cards, id);
            push_unique_id(&mut sim.fuel.arriving_cards, id);
        }
        let effect_from_library = added_from_effect.saturating_sub(hand_used as u32);
        sim.fuel.extra_arriving_count = sim
            .fuel
            .extra_arriving_count
            .saturating_add(effect_from_library);
        sim.fuel.adds_unknown_cards |= from_library;

        if !gy.repeatable
            || (sim.remaining_library == lib_before
                && sim.fuel.consumed_hand_cards.len() == consumed_before)
        {
            break;
        }
    }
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
    use engine::game::scenario_db::GameScenarioDbExt;
    use engine::game::zones::create_object;
    use engine::types::ability::{EffectKind, ResolvedAbility, TargetFilter};
    use engine::types::game_state::{
        PendingCast, TargetEffectDetail, TargetSelectionSlot, WaitingFor,
    };
    use engine::types::identifiers::{CardId, ObjectId};
    use engine::types::keywords::Keyword;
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
    use engine::game::scenario::{GameScenario, P0, P1};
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

    const PETAL_ORACLE: &str = "{T}, Sacrifice this artifact: Add one mana of any color.";
    const FETCH_ORACLE: &str = "{T}, Pay 1 life, Sacrifice this land: Search your library for a Mountain or Forest card, put it onto the battlefield, then shuffle.";
    const SOL_RING_ORACLE: &str = "{T}: Add {C}{C}.";

    /// What the AI can fuel its graveyard with after Breach resolves.
    #[derive(Clone, Copy, PartialEq)]
    enum Fuel {
        None,
        /// Lion's Eye Diamond: discard the hand and sacrifice itself.
        Diamond,
        /// A non-token artifact that sacrifices itself for mana (Lotus Petal).
        Petal,
        /// A fetchland: sacrifices itself.
        Fetch,
        /// The Petal shape as a token (Treasure): it never reaches the graveyard.
        Treasure,
    }

    /// Underworld Breach with `mountains` Mountains, `graveyard` creature
    /// cards in the AI's graveyard, `fuel` on its battlefield and a creature
    /// card in hand when `hand_card`.
    fn breach_fuel_board(
        fuel: Fuel,
        mountains: usize,
        graveyard: usize,
        hand_card: bool,
    ) -> (GameState, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        for _ in 0..mountains {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let id = scenario
            .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Red],
                generic: 1,
            })
            .id();
        for _ in 0..graveyard {
            scenario.add_creature_to_graveyard(P0, "Dead Bear", 2, 2);
        }
        let token = match fuel {
            Fuel::None => None,
            Fuel::Diamond => {
                scenario.add_artifact_from_oracle(P0, "Lion's Eye Diamond", DIAMOND_ORACLE);
                None
            }
            Fuel::Petal => {
                scenario.add_artifact_from_oracle(P0, "Lotus Petal", PETAL_ORACLE);
                None
            }
            Fuel::Fetch => {
                scenario.add_land_from_oracle(P0, "Wooded Foothills", FETCH_ORACLE);
                None
            }
            Fuel::Treasure => Some(
                scenario
                    .add_artifact_from_oracle(P0, "Treasure", PETAL_ORACLE)
                    .id(),
            ),
        };
        if hand_card {
            scenario.add_creature_to_hand(P0, "Hand Bear", 2, 2);
        }
        let mut state = scenario.build().state().clone();
        if let Some(token) = token {
            state.objects.get_mut(&token).unwrap().is_token = true;
        }
        (state, id)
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

    fn scored_cast(state: &GameState, spell: ObjectId) -> bool {
        let config = crate::config::create_config(
            crate::config::AiDifficulty::VeryHard,
            crate::config::Platform::Wasm,
        );
        crate::search::score_candidates(state, P0, &config)
            .iter()
            .any(|(action, score)| {
                matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == spell)
                    && score.is_finite()
            })
    }

    /// S3: a permanent that discards the hand as a cost fills the graveyard
    /// after Breach resolves, so Breach first is the line. With no card to
    /// discard, the Diamond's own sacrifice adds one card: two graveyard cards
    /// plus it stay short of Breach's four (a card and three to exile), three
    /// plus it reach four. No fuel leaves an empty graveyard rejected.
    #[test]
    fn graveyard_fuel_in_reach_keeps_the_breach() {
        let (state, breach) = breach_fuel_board(Fuel::Diamond, 3, 0, true);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
        let (state, breach) = breach_fuel_board(Fuel::Diamond, 3, 2, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable",
            "two graveyard cards plus the Diamond itself stay short of four"
        );
        let (state, breach) = breach_fuel_board(Fuel::Diamond, 3, 3, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable",
            "three graveyard cards plus the Diamond itself reach four"
        );
        let (state, breach) = breach_fuel_board(Fuel::None, 3, 0, true);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = breach_fuel_board(Fuel::Diamond, 3, 0, true);
        assert!(
            scored_cast(&state, breach),
            "Breach before the Diamond is kept"
        );
        let (state, breach) = breach_fuel_board(Fuel::None, 3, 0, true);
        assert!(
            !scored_cast(&state, breach),
            "a blank Breach is still vetoed"
        );
    }

    /// S3: a non-token permanent sacrificed as a cost (CR 701.21a) is one
    /// more graveyard card; a token never gets there (CR 111.7).
    #[test]
    fn sacrificed_non_token_permanent_counts_as_fuel() {
        for (fuel, name) in [(Fuel::Petal, "Lotus Petal"), (Fuel::Fetch, "fetchland")] {
            let (state, breach) = breach_fuel_board(fuel, 3, 3, false);
            assert_eq!(
                kind(&enabler_verdict(&state, breach)),
                "graveyard_enabler_usable",
                "{name} + three graveyard cards"
            );
            assert!(scored_cast(&state, breach), "{name}: Breach is kept");
        }
        let (state, breach) = breach_fuel_board(Fuel::Treasure, 3, 3, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable",
            "a Treasure token never reaches the graveyard"
        );
        assert!(!scored_cast(&state, breach), "Treasure: Breach is vetoed");
    }

    /// When the graveyard holds only lands, sacrificing a nonland
    /// non-token permanent supplies BOTH the escape candidate and the 4th card,
    /// whereas a fetchland supplies only land fodder and cannot be escaped.
    #[test]
    fn sacrificed_nonland_permanent_with_land_graveyard_enables_escape() {
        let land_only_board = |fuel: Fuel| {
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
            for _ in 0..3 {
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
            }
            let token = match fuel {
                Fuel::Petal => {
                    scenario.add_artifact_from_oracle(P0, "Lotus Petal", PETAL_ORACLE);
                    None
                }
                Fuel::Fetch => {
                    scenario.add_land_from_oracle(P0, "Wooded Foothills", FETCH_ORACLE);
                    None
                }
                Fuel::Treasure => Some(
                    scenario
                        .add_artifact_from_oracle(P0, "Treasure", PETAL_ORACLE)
                        .id(),
                ),
                Fuel::None | Fuel::Diamond => unreachable!(),
            };
            let mut state = scenario.build().state().clone();
            if let Some(token) = token {
                state.objects.get_mut(&token).unwrap().is_token = true;
            }
            (state, id)
        };

        let (state, breach) = land_only_board(Fuel::Petal);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable",
            "sacrificed Lotus Petal becomes the matching nonland escape card alongside 3 lands"
        );
        assert!(
            scored_cast(&state, breach),
            "Lotus Petal + 3 graveyard lands keeps Breach in the scored pool"
        );

        let (state, breach) = land_only_board(Fuel::Fetch);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable",
            "sacrificed fetchland is a Land and cannot be escaped by Breach"
        );
        assert!(
            !scored_cast(&state, breach),
            "fetchland + 3 graveyard lands still vetoes Breach"
        );

        let (state, breach) = land_only_board(Fuel::Treasure);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable",
            "Treasure token never enters the graveyard"
        );
    }

    /// Blocking 1: reach reads each source's real yield. One Mountain and a
    /// Sol Ring pay Breach's {1}{R} with {C} to spare for a one-mana instant,
    /// whose arrival makes three graveyard cards enough.
    #[test]
    fn multi_mana_source_reaches_the_later_arrival() {
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Red);
        scenario.add_artifact_from_oracle(P0, "Sol Ring", SOL_RING_ORACLE);
        let breach = scenario
            .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Red],
                generic: 1,
            })
            .id();
        for _ in 0..3 {
            scenario.add_creature_to_graveyard(P0, "Dead Bear", 2, 2);
        }
        scenario
            .add_spell_to_hand_from_oracle(P0, "Cantrip", true, "Draw a card.")
            .with_mana_cost(ManaCost::Cost {
                shards: Vec::new(),
                generic: 1,
            });
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(scored_cast(&state, breach), "Breach off Sol Ring is kept");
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

    /// Free repeatable sacrifice outlets (Ashnod's Altar) supply up to as many
    /// non-token graveyard cards as there are eligible fodder permanents, while
    /// tap-gated, once-per-turn, mana-gated, multi-sacrifice, and token-only
    /// cases stay strictly bounded by reachable activations and CR 111.7.
    #[test]
    fn reusable_sacrifice_outlet_counts_multiple_sacrifices() {
        let outlet_board = |mountains: usize,
                            creatures: usize,
                            tokens: bool,
                            outlet_name: &str,
                            outlet_oracle: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let outlet_id = scenario
                .add_artifact_from_oracle(P0, outlet_name, outlet_oracle)
                .id();
            let mut creature_ids = Vec::with_capacity(creatures);
            for _ in 0..creatures {
                let id = scenario.add_creature(P0, "Savannah Lions", 2, 1).id();
                creature_ids.push(id);
            }
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            let breach = scenario
                .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Red],
                    generic: 1,
                })
                .id();
            let mut state = scenario.build().state().clone();
            if tokens {
                for id in creature_ids {
                    state.objects.get_mut(&id).unwrap().is_token = true;
                }
            }
            (state, outlet_id, breach)
        };

        // Free repeatable outlet + 3 non-token Lions + 1 Bolt reaches Breach's 4 cards.
        let (state, altar, breach) = outlet_board(
            3,
            3,
            false,
            "Ashnod's Altar",
            "Sacrifice a creature: Add {C}{C}.",
        );
        assert!(
            state.objects[&altar].abilities.iter().any(|ability| {
                ability.kind == AbilityKind::Activated
                    && ability
                        .cost_categories()
                        .contains(&CostCategory::SacrificesPermanent)
            }),
            "reach guard: Ashnod's Altar parses with an activated sacrifice cost"
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(
            scored_cast(&state, breach),
            "Altar + 3 Lions + 1 Bolt keeps Breach in the scored pool"
        );

        // 2 non-token Lions + 1 Bolt = 3 cards, short of Escape 3's 4 cards.
        let (state, _, breach) = outlet_board(
            3,
            2,
            false,
            "Ashnod's Altar",
            "Sacrifice a creature: Add {C}{C}.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        assert!(
            !scored_cast(&state, breach),
            "Altar + 2 Lions + 1 Bolt still vetoes Breach"
        );

        // Token fodder never reaches the graveyard (CR 111.7).
        let (state, _, breach) = outlet_board(
            3,
            3,
            true,
            "Ashnod's Altar",
            "Sacrifice a creature: Add {C}{C}.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // Single-use tap outlet yields at most 1 sacrifice this turn.
        let (state, _, breach) = outlet_board(
            3,
            3,
            false,
            "Tap Outlet",
            "{T}, Sacrifice a creature: Scry 1.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // Once-per-turn outlet yields at most 1 sacrifice this turn.
        let (state, once_outlet, breach) = outlet_board(
            3,
            3,
            false,
            "Once Outlet",
            "Sacrifice a creature: Scry 1. Activate only once each turn.",
        );
        assert!(
            state.objects[&once_outlet].abilities.iter().any(|ability| {
                ability.kind == AbilityKind::Activated
                    && ability
                        .activation_restrictions
                        .contains(&ActivationRestriction::OnlyOnceEachTurn)
            }),
            "reach guard: once-per-turn restriction parses on activated ability"
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // Mana-gated outlet scales by remaining mana after casting Breach ({1}{R}).
        let (state, _, breach) = outlet_board(
            3,
            3,
            false,
            "Mana Outlet",
            "{1}, Sacrifice a creature: Scry 1.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable",
            "3 Mountains leaves only 1 mana after Breach -> 1 sacrifice"
        );
        let (state, _, breach) = outlet_board(
            5,
            3,
            false,
            "Mana Outlet",
            "{1}, Sacrifice a creature: Scry 1.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable",
            "5 Mountains leaves 3 mana after Breach -> 3 sacrifices"
        );

        // Multi-sacrifice-per-activation only yields whole activations.
        let (state, _, breach) = outlet_board(
            3,
            3,
            false,
            "Two-Sac Outlet",
            "Sacrifice two creatures: Scry 1.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable",
            "3 Lions allow only 1 activation (2 cards) + 1 Bolt = 3"
        );
        let (state, _, breach) = outlet_board(
            3,
            4,
            false,
            "Two-Sac Outlet",
            "Sacrifice two creatures: Scry 1.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable",
            "4 Lions allow 2 activations (4 cards) + 1 Bolt = 5 > 3"
        );
    }

    /// Castable permanents in hand that can sacrifice themselves (Lotus Petal,
    /// Lion's Eye Diamond, unplayed fetchland) reach the graveyard this turn and
    /// count toward Underworld Breach fuel and escape candidates, while NoCost
    /// cards (CR 118.6 / CR 202.1b), summoning-sick tappers (CR 302.6), used
    /// land drops (CR 305.2), and over-budget permanents do not.
    #[test]
    fn castable_self_sacrificing_permanent_in_hand_counts_as_fuel() {
        let hand_breach_board = |mountains: usize, gy_bolts: usize, gy_lands: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let breach = scenario
                .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Red],
                    generic: 1,
                })
                .id();
            for _ in 0..gy_bolts {
                scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            }
            for _ in 0..gy_lands {
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
            }
            (scenario, breach)
        };

        // 1. 3 Mountains + Breach + Lotus Petal in hand + Bolt + 2 lands in GY.
        let (mut scenario, breach) = hand_breach_board(3, 1, 2);
        scenario
            .add_artifact_to_hand_from_oracle(P0, "Lotus Petal", PETAL_ORACLE)
            .with_mana_cost(ManaCost::zero());
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable",
            "Lotus Petal in hand provides the 4th card for Breach Escape"
        );
        assert!(
            scored_cast(&state, breach),
            "Lotus Petal in hand keeps Breach in the scored pool"
        );

        // 2. 3 Mountains + Breach + Lotus Petal in hand + 3 lands only in GY.
        let (mut scenario, breach) = hand_breach_board(3, 0, 3);
        scenario
            .add_artifact_to_hand_from_oracle(P0, "Lotus Petal", PETAL_ORACLE)
            .with_mana_cost(ManaCost::zero());
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable",
            "Lotus Petal in hand supplies both the 4th card and nonland escape target"
        );

        // 3. CR 118.6 / CR 202.1b: ManaCost::NoCost (Lotus Bloom) cannot be cast from hand.
        let (mut scenario, breach) = hand_breach_board(3, 1, 2);
        scenario
            .add_artifact_to_hand_from_oracle(P0, "Lotus Bloom", PETAL_ORACLE)
            .with_mana_cost(ManaCost::NoCost);
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 4. Mana bound: {2} self-sacrificing artifact needs reach >= 2.
        let (mut scenario, breach) = hand_breach_board(3, 1, 2);
        scenario
            .add_artifact_to_hand_from_oracle(P0, "Expensive Petal", PETAL_ORACLE)
            .with_mana_cost(ManaCost::Cost {
                shards: Vec::new(),
                generic: 2,
            });
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable",
            "3 Mountains leaves only 1 mana after Breach -> {{2}} artifact unreachable"
        );
        let (mut scenario, breach) = hand_breach_board(4, 1, 2);
        scenario
            .add_artifact_to_hand_from_oracle(P0, "Expensive Petal", PETAL_ORACLE)
            .with_mana_cost(ManaCost::Cost {
                shards: Vec::new(),
                generic: 2,
            });
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable",
            "4 Mountains leaves 2 mana after Breach -> {{2}} artifact reachable"
        );

        // 5. CR 302.6: summoning-sick tap+sac creature does not count; tap-free sac creature does.
        let (mut scenario, breach) = hand_breach_board(3, 1, 2);
        scenario
            .add_creature_to_hand_from_oracle(
                P0,
                "Sick Tap Sac",
                1,
                1,
                "{T}, Sacrifice this creature: Add {G}.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: Vec::new(),
                generic: 1,
            });
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (mut scenario, breach) = hand_breach_board(3, 1, 2);
        scenario
            .add_creature_to_hand_from_oracle(
                P0,
                "Free Sac Creature",
                1,
                1,
                "Sacrifice this creature: Add {G}.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: Vec::new(),
                generic: 1,
            });
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        // 6. Lion's Eye Diamond in hand + another hand card fills empty graveyard.
        let (mut scenario, breach) = hand_breach_board(3, 0, 0);
        scenario
            .add_artifact_to_hand_from_oracle(P0, "Lion's Eye Diamond", DIAMOND_ORACLE)
            .with_mana_cost(ManaCost::zero());
        scenario.add_creature_to_hand(P0, "Hand Bear", 2, 2);
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );

        // 7. Fetchland in hand counts iff a land drop remains this turn (CR 305.2).
        let (mut scenario, breach) = hand_breach_board(3, 1, 2);
        scenario
            .add_land_to_hand(P0, "Wooded Foothills")
            .from_oracle_text(FETCH_ORACLE);
        let mut state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable",
            "unplayed land drop lets Wooded Foothills reach graveyard"
        );
        state.players[0].lands_played_this_turn = 1;
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable",
            "spent land drop prevents playing Wooded Foothills this turn"
        );
    }

    /// CR 601.2f: prospective graveyard arrivals are priced with active cost
    /// reductions (`display_spell_cost`), so stacked Goblin Electromancers
    /// keep Underworld Breach when Divination ({2}{U} -> {U}) arrives within reach.
    #[test]
    fn effective_cost_reductions_reach_graveyard_arrivals() {
        const ELECTROMANCER_ORACLE: &str =
            "Instant and sorcery spells you cast cost {1} less to cast.";

        let electromancer_board = |electromancers: usize, divination_cost: ManaCost| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            scenario.add_basic_land(P0, ManaColor::Blue);
            for _ in 0..electromancers {
                scenario.add_creature_from_oracle(
                    P0,
                    "Goblin Electromancer",
                    2,
                    2,
                    ELECTROMANCER_ORACLE,
                );
            }
            let breach = scenario
                .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Red],
                    generic: 1,
                })
                .id();
            let divination = scenario
                .add_spell_to_hand_from_oracle(P0, "Divination", false, "Draw two cards.")
                .with_mana_cost(divination_cost)
                .id();
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            for _ in 0..2 {
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
            }
            (scenario.build().state().clone(), breach, divination)
        };

        let two_u = ManaCost::Cost {
            shards: vec![ManaCostShard::Blue],
            generic: 2,
        };
        // Two Electromancers reduce {2}{U} Divination to MV 1, leaving {R} to escape Bolt.
        let (state, breach, divination) = electromancer_board(2, two_u.clone());
        assert_eq!(
            display_spell_cost(&state, P0, divination).map(|cost| cost.mana_value()),
            Some(1),
            "reach guard: two Electromancers reduce {{2}}{{U}} Divination to MV 1"
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(
            scored_cast(&state, breach),
            "reduced Divination arrival keeps Breach in the scored pool"
        );

        // One Electromancer leaves {2}{U} at MV 2; with only 3 Mountains, Breach leaves reach 1? Wait: board has 4 lands -> reach 2!
        // Use 3 total lands (2 Mountains + 1 Island) for the 1-Electromancer negative control so reach == 1 < 2.
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Red);
        scenario.add_basic_land(P0, ManaColor::Red);
        scenario.add_basic_land(P0, ManaColor::Blue);
        scenario.add_creature_from_oracle(P0, "Goblin Electromancer", 2, 2, ELECTROMANCER_ORACLE);
        let breach_short = scenario
            .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Red],
                generic: 1,
            })
            .id();
        let div_short = scenario
            .add_spell_to_hand_from_oracle(P0, "Divination", false, "Draw two cards.")
            .with_mana_cost(two_u)
            .id();
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        for _ in 0..2 {
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
        }
        let state_short = scenario.build().state().clone();
        assert_eq!(
            display_spell_cost(&state_short, P0, div_short).map(|cost| cost.mana_value()),
            Some(2),
            "reach guard: one Electromancer leaves {{2}}{{U}} at MV 2"
        );
        assert_eq!(
            kind(&enabler_verdict(&state_short, breach_short)),
            "graveyard_enabler_unusable"
        );

        // Negative control: ManaCost::NoCost cannot be cast from hand (CR 118.6).
        let (state_nocost, breach_nocost, _) = electromancer_board(0, ManaCost::NoCost);
        assert_eq!(
            kind(&enabler_verdict(&state_nocost, breach_nocost)),
            "graveyard_enabler_unusable"
        );
    }

    /// Affordable matching permanents in hand (e.g. Ornithopter) can be cast and
    /// fed to an existing battlefield sacrifice outlet (Ashnod's Altar), bounded
    /// by remaining mana and single-use outlet caps.
    #[test]
    fn hand_permanents_feed_battlefield_sacrifice_outlets() {
        let outlet_hand_board =
            |mountains: usize,
             bf_lions: usize,
             gy_lands: usize,
             outlet_oracle: &str,
             hand_creatures: &[(ManaCost, usize)]| {
                let mut scenario = GameScenario::new();
                scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
                for _ in 0..mountains {
                    scenario.add_basic_land(P0, ManaColor::Red);
                }
                scenario.add_artifact_from_oracle(P0, "Sacrifice Outlet", outlet_oracle);
                for _ in 0..bf_lions {
                    scenario.add_creature(P0, "Savannah Lions", 2, 1);
                }
                let breach = scenario
                    .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
                    .with_mana_cost(ManaCost::Cost {
                        shards: vec![ManaCostShard::Red],
                        generic: 1,
                    })
                    .id();
                for (creature_cost, count) in hand_creatures {
                    for _ in 0..*count {
                        scenario
                            .add_creature_to_hand(P0, "Fodder Creature", 0, 2)
                            .with_mana_cost(creature_cost.clone());
                    }
                }
                scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
                for _ in 0..gy_lands {
                    scenario.add_land_to_graveyard(P0, "Spent Mountain");
                }
                (scenario.build().state().clone(), breach)
            };

        let one = || ManaCost::Cost {
            shards: Vec::new(),
            generic: 1,
        };
        let two = || ManaCost::Cost {
            shards: Vec::new(),
            generic: 2,
        };

        // 1. Exact scenario: Ashnod's Altar + Ornithopter ({0}) + Bolt + 2 lands.
        let (state, breach) = outlet_hand_board(
            3,
            0,
            2,
            "Sacrifice a creature: Add {C}{C}.",
            &[(ManaCost::zero(), 1)],
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(
            scored_cast(&state, breach),
            "Ornithopter in hand + Ashnod's Altar keeps Breach in the scored pool"
        );

        // 2. Budget cap: two {1} creatures in hand; 3 Mountains reaches only 1, 4 reaches both.
        let (state, breach) =
            outlet_hand_board(3, 0, 1, "Sacrifice a creature: Scry 1.", &[(one(), 2)]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable",
            "3 Mountains (reach 1) buys only 1 of two {{1}} creatures"
        );
        let (state, breach) =
            outlet_hand_board(4, 0, 1, "Sacrifice a creature: Scry 1.", &[(one(), 2)]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable",
            "4 Mountains (reach 2) buys both {{1}} creatures"
        );

        // 3. Single-use tap outlet uses at most 1 total sacrifice across board + hand.
        let (state, breach) = outlet_hand_board(
            3,
            1,
            1,
            "{T}, Sacrifice a creature: Scry 1.",
            &[(ManaCost::zero(), 2)],
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 4. Unaffordable {2} creature and ManaCost::NoCost creature do not count.
        let (state, breach) =
            outlet_hand_board(3, 0, 2, "Sacrifice a creature: Scry 1.", &[(two(), 1)]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = outlet_hand_board(
            3,
            0,
            2,
            "Sacrifice a creature: Scry 1.",
            &[(ManaCost::NoCost, 1)],
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
    }

    #[test]
    fn mana_returning_sacrifice_fuel_refunds_reach() {
        let one_r = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 0,
        };
        let one_rg = || ManaCost::Cost {
            shards: vec![ManaCostShard::RedGreen],
            generic: 0,
        };
        let breach_cost = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 1,
        };
        let add_breach = |scenario: &mut GameScenario| {
            scenario
                .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
                .with_mana_cost(breach_cost())
                .id()
        };

        // 1. Regression scenario: 3 Mountains, Underworld Breach + two Wild
        //    Cantors ({R/G}, "Sacrifice ~: Add one mana of any color."),
        //    Lightning Bolt + 1 land in graveyard.
        let wild_cantor_scenario = |mountains: usize, gy_lands: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let breach = add_breach(&mut scenario);
            for _ in 0..2 {
                scenario
                    .add_creature_to_hand_from_oracle(
                        P0,
                        "Wild Cantor",
                        1,
                        1,
                        "Sacrifice this creature: Add one mana of any color.",
                    )
                    .with_mana_cost(one_rg());
            }
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            for _ in 0..gy_lands {
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
            }
            (scenario.build().state().clone(), breach)
        };
        let (state, breach) = wild_cantor_scenario(3, 1);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(scored_cast(&state, breach));

        // 2. Negative controls: bounded count (0 extra lands -> 3 total GY cards
        //    not > 3) and zero remaining mana (2 Mountains -> cannot cast first Cantor).
        let (state, breach) = wild_cantor_scenario(3, 0);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = wild_cantor_scenario(2, 1);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 3. Ordering: Wild Cantor refunds {1} to cast a non-mana {R} self-sacrificer,
        //    whereas two non-mana {R} self-sacrificers with 3 Mountains stay short.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario
            .add_artifact_to_hand_from_oracle(
                P0,
                "Seal of Fire",
                "Sacrifice this artifact: This artifact deals 2 damage to any target.",
            )
            .with_mana_cost(one_r());
        scenario
            .add_creature_to_hand_from_oracle(
                P0,
                "Wild Cantor",
                1,
                1,
                "Sacrifice this creature: Add one mana of any color.",
            )
            .with_mana_cost(one_rg());
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        for _ in 0..2 {
            scenario
                .add_artifact_to_hand_from_oracle(
                    P0,
                    "Seal of Fire",
                    "Sacrifice this artifact: This artifact deals 2 damage to any target.",
                )
                .with_mana_cost(one_r());
        }
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 4. Lotus Petal ({0}, +1 mana) with 2 Mountains (reach = 0) unlocks a
        //    {R} instant arrival or a {R} discard sorcery filler.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario
            .add_artifact_to_hand_from_oracle(P0, "Lotus Petal", PETAL_ORACLE)
            .with_mana_cost(ManaCost::zero());
        scenario
            .add_spell_to_hand_from_oracle(P0, "Shock", true, "Shock deals 2 damage to any target.")
            .with_mana_cost(one_r());
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario
            .add_artifact_to_hand_from_oracle(P0, "Lotus Petal", PETAL_ORACLE)
            .with_mana_cost(ManaCost::zero());
        scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Faithless Looting",
                false,
                "Draw two cards, then discard two cards.",
            )
            .with_mana_cost(one_r());
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );

        // 5a. CR 118.3: Phyrexian Altar without a creature to sacrifice adds
        //     0 mana; 2 Mountains spends everything on Breach (reach 0).
        let one_generic = || ManaCost::Cost {
            shards: Vec::new(),
            generic: 1,
        };
        let two_generic = || ManaCost::Cost {
            shards: Vec::new(),
            generic: 2,
        };
        let altar_board =
            |mountains: usize, altar_oracle: &str, bf_creatures: usize, hand_costs: &[ManaCost]| {
                let mut scenario = GameScenario::new();
                scenario.at_phase(Phase::PreCombatMain);
                for _ in 0..mountains {
                    scenario.add_basic_land(P0, ManaColor::Red);
                }
                scenario.add_artifact_from_oracle(P0, "Altar Outlet", altar_oracle);
                for _ in 0..bf_creatures {
                    scenario.add_creature(P0, "Grizzly Bears", 2, 2);
                }
                let breach = add_breach(&mut scenario);
                for cost in hand_costs {
                    scenario
                        .add_creature_to_hand(P0, "Fodder Creature", 0, 2)
                        .with_mana_cost(cost.clone());
                }
                scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
                (scenario.build().state().clone(), breach)
            };
        let (state, breach) = altar_board(
            2,
            "Sacrifice a creature: Add one mana of any color.",
            0,
            &[one_generic(), one_generic()],
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 5b. Positive & double-count controls: 3 Mountains gives reach 1 so two
        //     {1} hand creatures chain through Phyrexian Altar; with 2 Mountains
        //     and Grizzly Bears on board, Altar yields +1 once (buys {1}, not {2}).
        let (state, breach) = altar_board(
            3,
            "Sacrifice a creature: Add one mana of any color.",
            0,
            &[one_generic(), one_generic()],
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = altar_board(
            2,
            "Sacrifice a creature: Add one mana of any color.",
            1,
            &[one_generic()],
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = altar_board(
            2,
            "Sacrifice a creature: Add one mana of any color.",
            1,
            &[two_generic()],
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 5c. Enabler-deficit controls: 1 Mountain leaves {1} unpaid on Breach;
        //     Phyrexian Altar spends Grizzly Bears to cover Breach (0 left for
        //     hand), while Ashnod's Altar ({C}{C}) covers Breach and buys {1}.
        let (state, breach) = altar_board(
            1,
            "Sacrifice a creature: Add one mana of any color.",
            1,
            &[one_generic()],
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) =
            altar_board(1, "Sacrifice a creature: Add {C}{C}.", 1, &[one_generic()]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        // 5d. Phyrexian Tower incremental yield: {T}: Add {C} counts once toward
        //     base mana and {T}, Sacrifice a creature: Add {B}{B} adds only its
        //     +1 incremental mana (1 + 2 = 3 total, buying a {1} instant, not {2}).
        let tower_board = |hand_cost: ManaCost| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Red);
            scenario.add_land_from_oracle(
                P0,
                "Phyrexian Tower",
                "{T}: Add {C}.\n{T}, Sacrifice a creature: Add {B}{B}.",
            );
            scenario.add_creature(P0, "Grizzly Bears", 2, 2);
            let breach = add_breach(&mut scenario);
            scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Shock",
                    true,
                    "Shock deals 2 damage to any target.",
                )
                .with_mana_cost(hand_cost);
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            (scenario.build().state().clone(), breach)
        };
        let (state, breach) = tower_board(one_generic());
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = tower_board(two_generic());
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 5e. Token and stolen self-sacrificers + outside altars, plus Crystal Vein
        //     {T} vs {T}+sacrifice overlap: a Spawn token or stolen Cantor must
        //     never be double-counted, and higher-yield altars take tokens cleanly.
        let three_generic = || ManaCost::Cost {
            shards: Vec::new(),
            generic: 3,
        };
        let spawn_altar_board = |altar_oracle: &str, hand_costs: &[ManaCost]| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..2 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            scenario.add_artifact_from_oracle(P0, "Altar Outlet", altar_oracle);
            let spawn = scenario
                .add_creature_from_oracle(
                    P0,
                    "Eldrazi Spawn",
                    0,
                    1,
                    "Sacrifice this creature: Add {C}.",
                )
                .id();
            let breach = add_breach(&mut scenario);
            for cost in hand_costs {
                scenario
                    .add_creature_to_hand(P0, "Fodder Creature", 0, 2)
                    .with_mana_cost(cost.clone());
            }
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            let mut state = scenario.build().state().clone();
            state.objects.get_mut(&spawn).unwrap().is_token = true;
            (state, breach)
        };
        let (state, breach) = spawn_altar_board(
            "Sacrifice a creature: Add one mana of any color.",
            &[two_generic()],
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = spawn_altar_board(
            "Sacrifice a creature: Add {C}{C}.",
            &[two_generic(), two_generic()],
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = spawn_altar_board(
            "Sacrifice a creature: Add {C}{C}.",
            &[three_generic(), three_generic()],
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let kci_treasure_board = |hand_costs: &[ManaCost]| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..2 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            scenario.add_artifact_from_oracle(
                P0,
                "Krark-Clan Ironworks",
                "Sacrifice an artifact: Add {C}{C}.",
            );
            let treasure = scenario
                .add_artifact_from_oracle(
                    P0,
                    "Treasure",
                    "{T}, Sacrifice this artifact: Add one mana of any color.",
                )
                .id();
            let breach = add_breach(&mut scenario);
            for cost in hand_costs {
                scenario
                    .add_artifact_to_hand_from_oracle(P0, "Fodder Artifact", "")
                    .with_mana_cost(cost.clone());
            }
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            let mut state = scenario.build().state().clone();
            state.objects.get_mut(&treasure).unwrap().is_token = true;
            (state, breach)
        };
        let (state, breach) = kci_treasure_board(&[two_generic(), two_generic()]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = kci_treasure_board(&[three_generic(), three_generic()]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        scenario.add_artifact_from_oracle(
            P0,
            "Phyrexian Altar",
            "Sacrifice a creature: Add one mana of any color.",
        );
        let stolen_cantor = scenario
            .add_creature_from_oracle(
                P0,
                "Wild Cantor",
                1,
                1,
                "Sacrifice this creature: Add one mana of any color.",
            )
            .id();
        let breach = add_breach(&mut scenario);
        scenario
            .add_creature_to_hand(P0, "Fodder Creature", 0, 2)
            .with_mana_cost(two_generic());
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let mut state = scenario.build().state().clone();
        state.objects.get_mut(&stolen_cantor).unwrap().owner = PlayerId(1);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let crystal_vein_board = |hand_cost: ManaCost| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Red);
            scenario.add_land_from_oracle(
                P0,
                "Crystal Vein",
                "{T}: Add {C}.\n{T}, Sacrifice this land: Add {C}{C}.",
            );
            let breach = add_breach(&mut scenario);
            scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Shock",
                    true,
                    "Shock deals 2 damage to any target.",
                )
                .with_mana_cost(hand_cost);
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            (scenario.build().state().clone(), breach)
        };
        let (state, breach) = crystal_vein_board(one_generic());
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = crystal_vein_board(two_generic());
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 5f. Non-matching self-sacrificers unlock higher-yield outlets across
        //     passes, and self-matching outlets defer sacrificing themselves:
        //     - 2 Mountains + Ashnod's Altar + Lotus Petal + {1} creature in hand
        //       + Bolt/land in GY => Petal pays for creature, Altar sacrifices it.
        //     - Treasure token + Ashnod's Altar => Treasure pays {1} creature
        //       which pays {2} creature (two activations -> 2 hand cards).
        //     - KCI + Eldrazi Spawn token + {1} & {2} artifacts in hand => Spawn
        //       pays {1} artifact, KCI stays on board for {2} artifact, then
        //       sacrifices itself last (never before hand fodder).
        let petal_altar_board =
            |hand_cost: ManaCost, use_treasure_token: bool, extra: &[ManaCost]| {
                let mut scenario = GameScenario::new();
                scenario.at_phase(Phase::PreCombatMain);
                for _ in 0..2 {
                    scenario.add_basic_land(P0, ManaColor::Red);
                }
                scenario.add_artifact_from_oracle(
                    P0,
                    "Ashnod's Altar",
                    "Sacrifice a creature: Add {C}{C}.",
                );
                let mana_rock = if use_treasure_token {
                    scenario
                        .add_artifact_from_oracle(
                            P0,
                            "Treasure",
                            "{T}, Sacrifice this artifact: Add one mana of any color.",
                        )
                        .id()
                } else {
                    scenario
                        .add_artifact_from_oracle(P0, "Lotus Petal", PETAL_ORACLE)
                        .id()
                };
                let breach = add_breach(&mut scenario);
                scenario
                    .add_creature_to_hand(P0, "Fodder Creature", 0, 2)
                    .with_mana_cost(hand_cost);
                for cost in extra {
                    scenario
                        .add_creature_to_hand(P0, "Second Creature", 0, 2)
                        .with_mana_cost(cost.clone());
                }
                scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
                let mut state = scenario.build().state().clone();
                if use_treasure_token {
                    state.objects.get_mut(&mana_rock).unwrap().is_token = true;
                }
                (state, breach)
            };
        let (state, breach) = petal_altar_board(one_generic(), false, &[]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(scored_cast(&state, breach));
        let (state, breach) = petal_altar_board(two_generic(), false, &[]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = petal_altar_board(one_generic(), true, &[two_generic()]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = petal_altar_board(two_generic(), true, &[]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let kci_spawn_board = |hand_costs: &[ManaCost]| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..2 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            scenario.add_artifact_from_oracle(
                P0,
                "Krark-Clan Ironworks",
                "Sacrifice an artifact: Add {C}{C}.",
            );
            let spawn = scenario
                .add_creature_from_oracle(
                    P0,
                    "Eldrazi Spawn",
                    0,
                    1,
                    "Sacrifice this creature: Add {C}.",
                )
                .id();
            let breach = add_breach(&mut scenario);
            for cost in hand_costs {
                scenario
                    .add_artifact_to_hand_from_oracle(P0, "Fodder Artifact", "")
                    .with_mana_cost(cost.clone());
            }
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            let mut state = scenario.build().state().clone();
            state.objects.get_mut(&spawn).unwrap().is_token = true;
            (state, breach)
        };
        let (state, breach) = kci_spawn_board(&[one_generic(), two_generic()]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = kci_spawn_board(&[three_generic()]);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 6. CR 106.6: commander-restricted mana (Jeweled Lotus) does NOT
        //    refund non-commander casts in hand.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario
            .add_artifact_to_hand_from_oracle(
                P0,
                "Jeweled Lotus",
                "{T}, Sacrifice this artifact: Add three mana of any one color. Spend this mana only to cast your commander.",
            )
            .with_mana_cost(ManaCost::zero());
        scenario
            .add_artifact_to_hand_from_oracle(
                P0,
                "Seal of Fire",
                "Sacrifice this artifact: This artifact deals 2 damage to any target.",
            )
            .with_mana_cost(one_r());
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
    }

    #[test]
    fn hand_zone_activations_count_as_graveyard_fuel() {
        let db = crate::test_support::shared_integration_card_db();
        let one_r = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 0,
        };
        let breach_cost = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 1,
        };
        let add_breach = |scenario: &mut GameScenario| {
            scenario
                .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
                .with_mana_cost(breach_cost())
                .id()
        };

        // 1. Regression scenario: 3 Mountains, Breach + real Street Wraith
        //    in hand, Lightning Bolt + 2 lands in graveyard.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario.add_real_card(P0, "Street Wraith", Zone::Hand, db);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        scenario.add_land_to_graveyard(P0, "Spent Island");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(scored_cast(&state, breach));

        // 2. Life budget boundaries (CR 119.4): Street Wraith costs 2 life,
        //    which cannot leave life at 0 (conservative `< remaining_life`).
        let wraith_life_board = |wraiths: usize, gy_lands: usize, life: i32| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let breach = add_breach(&mut scenario);
            for _ in 0..wraiths {
                scenario.add_real_card(P0, "Street Wraith", Zone::Hand, db);
            }
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            for _ in 0..gy_lands {
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
            }
            let mut state = scenario.build().state().clone();
            state.players[0].life = life;
            (state, breach)
        };
        let (state, breach) = wraith_life_board(1, 2, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = wraith_life_board(1, 2, 3);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = wraith_life_board(2, 1, 4);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = wraith_life_board(2, 1, 5);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        // 3. Land cycling after the turn's land drop (CR 702.29a): Remote Isle
        //    cycles for {2} with lands_played_this_turn == 1, needs reach >= 2,
        //    and cannot supply the nonland target itself.
        let remote_isle_board = |mountains: usize, gy_bolt: bool, gy_lands: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let breach = add_breach(&mut scenario);
            scenario.add_real_card(P0, "Remote Isle", Zone::Hand, db);
            if gy_bolt {
                scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            }
            for _ in 0..gy_lands {
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
            }
            let mut state = scenario.build().state().clone();
            state.players[0].lands_played_this_turn = 1;
            (state, breach)
        };
        let (state, breach) = remote_isle_board(4, true, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = remote_isle_board(3, true, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = remote_isle_board(4, false, 3);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 4. Instant with Cycling (Censor) is neither double-counted (cycled
        //    plus cast) nor double-spent against a second spell in hand.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..4 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario.add_real_card(P0, "Censor", Zone::Hand, db);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario.add_real_card(P0, "Censor", Zone::Hand, db);
        scenario
            .add_spell_to_hand_from_oracle(P0, "Shock", true, "Shock deals 2 damage to any target.")
            .with_mana_cost(one_r());
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 5. Hand-exile mana source (Simian Spirit Guide): unlocks Shock, never
        //    enters the graveyard itself, and yields to cast+sacrifice when a
        //    battlefield outlet prefers casting it.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario.add_real_card(P0, "Simian Spirit Guide", Zone::Hand, db);
        scenario
            .add_spell_to_hand_from_oracle(P0, "Shock", true, "Shock deals 2 damage to any target.")
            .with_mana_cost(one_r());
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        scenario.add_land_to_graveyard(P0, "Spent Island");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario.add_real_card(P0, "Simian Spirit Guide", Zone::Hand, db);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        scenario.add_land_to_graveyard(P0, "Spent Island");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..5 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        scenario.add_artifact_from_oracle(
            P0,
            "Ashnod's Altar",
            "Sacrifice a creature: Add {C}{C}.",
        );
        let breach = add_breach(&mut scenario);
        scenario.add_real_card(P0, "Simian Spirit Guide", Zone::Hand, db);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        scenario.add_land_to_graveyard(P0, "Spent Island");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        // 6. CR 602.2b: targeted hand activations require a legal target.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Red);
        for _ in 0..4 {
            scenario.add_basic_land(P0, ManaColor::White);
        }
        let breach = add_breach(&mut scenario);
        scenario.add_real_card(P0, "Eiganjo, Seat of the Empire", Zone::Hand, db);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        scenario.add_land_to_graveyard(P0, "Spent Island");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let boseiju_board = |with_opponent_artifact: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Red);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::Green);
            }
            if with_opponent_artifact {
                scenario.add_real_card(PlayerId(1), "Memnite", Zone::Battlefield, db);
            }
            let breach = add_breach(&mut scenario);
            scenario.add_real_card(P0, "Boseiju, Who Endures", Zone::Hand, db);
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            scenario.add_land_to_graveyard(P0, "Spent Island");
            (scenario.build().state().clone(), breach)
        };
        let (state, breach) = boseiju_board(false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = boseiju_board(true);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        // 7. CR 702.29b: hand-only cycling does not fire from the battlefield.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        scenario.add_real_card(P0, "Street Wraith", Zone::Battlefield, db);
        let breach = add_breach(&mut scenario);
        scenario.add_real_card(P0, "Mountain", Zone::Hand, db);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        scenario.add_land_to_graveyard(P0, "Spent Island");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 8. CR 601.2f + CR 602.2b: effective activation cost pricing via
        //    `activation_cost_before_target_selection` applies Fluctuator to
        //    hand cycling (Capital City) and Training Grounds to battlefield
        //    activations.
        let fluctuator_board = |with_fluctuator: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            if with_fluctuator {
                scenario.add_real_card(P0, "Fluctuator", Zone::Battlefield, db);
            }
            let breach = add_breach(&mut scenario);
            let city = scenario.add_real_card(P0, "Capital City", Zone::Hand, db);
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            scenario.add_land_to_graveyard(P0, "Spent Island");
            let mut state = scenario.build().state().clone();
            state.lands_played_this_turn = 1;
            state.players[0].lands_played_this_turn = 1;
            (state, breach, city)
        };
        let (state, breach, city) = fluctuator_board(true);
        let cycling_idx = activated_ability_definitions(&state, city)
            .into_iter()
            .find(|(_, a)| a.activation_zone == Some(Zone::Hand))
            .map(|(idx, _)| idx)
            .expect("Capital City has hand cycling");
        assert_eq!(
            activation_cost_before_target_selection(&state, P0, city, cycling_idx)
                .as_ref()
                .and_then(activation_mana_value),
            Some(0),
            "reach guard: Fluctuator reduces Capital City cycling to {{0}}"
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(scored_cast(&state, breach));
        let (state, breach, _) = fluctuator_board(false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let training_grounds_board = |with_grounds: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            if with_grounds {
                scenario.add_real_card(P0, "Training Grounds", Zone::Battlefield, db);
            }
            let adept = scenario
                .add_creature_from_oracle(P0, "Mill Adept", 1, 1, "{2}: Mill three cards.")
                .id();
            let breach = add_breach(&mut scenario);
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            (scenario.build().state().clone(), breach, adept)
        };
        let (state, breach, adept) = training_grounds_board(true);
        assert_eq!(
            activation_cost_before_target_selection(&state, P0, adept, 0)
                .as_ref()
                .and_then(activation_mana_value),
            Some(1),
            "reach guard: Training Grounds reduces Mill Adept activation to {{1}}"
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
        let (state, breach, _) = training_grounds_board(false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 9. CR 702.29a + CR 602.2b: alternative cycling cost (New Perspectives)
        //    lowers cycling to {0} via `AbilityCost::OneOf` while 7+ cards stay
        //    in hand, keeping Capital City reachable as graveyard fuel.
        let new_perspectives_board = |extra_lands: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..3 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            scenario.add_real_card(P0, "New Perspectives", Zone::Battlefield, db);
            let breach = add_breach(&mut scenario);
            let city = scenario.add_real_card(P0, "Capital City", Zone::Hand, db);
            for _ in 0..extra_lands {
                scenario.add_real_card(P0, "Mountain", Zone::Hand, db);
            }
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            scenario.add_land_to_graveyard(P0, "Spent Island");
            let mut state = scenario.build().state().clone();
            state.lands_played_this_turn = 1;
            state.players[0].lands_played_this_turn = 1;
            (state, breach, city)
        };
        // `new_perspectives_board(6)` puts 8 cards in hand pre-cast (7 remain
        // after casting Breach -> {0} cycling); `new_perspectives_board(4)`
        // puts 6 in hand pre-cast (5 remain after -> full {2} cycling).
        let (state, breach, city) = new_perspectives_board(6);
        let cycling_idx = activated_ability_definitions(&state, city)
            .into_iter()
            .find(|(_, a)| a.activation_zone == Some(Zone::Hand))
            .map(|(idx, _)| idx)
            .expect("Capital City has hand cycling");
        let effective_cycling =
            activation_cost_before_target_selection(&state, P0, city, cycling_idx)
                .expect("Capital City has prepared cycling cost");
        let mut saw_one_of = false;
        effective_cycling.for_each_cost_node(&mut |node| {
            saw_one_of |= matches!(node, AbilityCost::OneOf { .. });
        });
        assert!(
            saw_one_of,
            "reach guard: New Perspectives offers alternative cycling cost"
        );
        assert_eq!(
            classify_hand_zone_cost(&effective_cycling, state.players[0].life).map(|c| c.mana),
            Some(0),
            "reach guard: New Perspectives reduces Capital City cycling to {{0}}"
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(scored_cast(&state, breach));
        let (state, breach, _) = new_perspectives_board(4);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
    }

    #[test]
    fn mana_producing_spells_credit_returned_mana_for_graveyard_arrivals() {
        let db = crate::test_support::shared_integration_card_db();
        let one_r = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 0,
        };
        let two_r = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 2,
        };
        let breach_cost = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 1,
        };
        let add_breach = |scenario: &mut GameScenario| {
            scenario
                .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
                .with_mana_cost(breach_cost())
                .id()
        };

        // 1. Regression scenario: 4 Mountains (reach 2 after Breach),
        //    Pyretic Ritual + Desperate Ritual in hand, Bolt + 1 land in GY.
        let ritual_board = |mountains: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let breach = add_breach(&mut scenario);
            scenario.add_real_card(P0, "Pyretic Ritual", Zone::Hand, db);
            scenario.add_real_card(P0, "Desperate Ritual", Zone::Hand, db);
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            (scenario.build().state().clone(), breach)
        };
        let (state, breach) = ritual_board(4);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(scored_cast(&state, breach));

        // 2. Negative control: 3 Mountains leaves reach 1 (< Pyretic Ritual's 2).
        let (state, breach) = ritual_board(3);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 3a. Chained net-positive rituals sorted cheapest first: reach 1 buys
        //     Dark Ritual ({B} -> +3) which refunds Seething Song ({2}{R} -> +5).
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario
            .add_spell_to_hand_from_oracle(P0, "Seething Song", true, "Add {R}{R}{R}{R}{R}.")
            .with_mana_cost(two_r());
        scenario.add_real_card(P0, "Dark Ritual", Zone::Hand, db);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        // 3b. Phase 1 net-neutral Manamorphose ({1}{R/G} -> +2) refunds Shock ({R}).
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..4 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario.add_real_card(P0, "Manamorphose", Zone::Hand, db);
        scenario
            .add_spell_to_hand_from_oracle(P0, "Shock", true, "Shock deals 2 damage to any target.")
            .with_mana_cost(one_r());
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        // 3c. Phase 1 Pyretic Ritual (2 -> +3, reach 2 -> 3) unlocks a 3-mana
        //     discard/mill filler spell.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..4 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario.add_real_card(P0, "Pyretic Ritual", Zone::Hand, db);
        scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Wheel Filler",
                false,
                "Draw three cards, then discard three cards.",
            )
            .with_mana_cost(two_r());
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );

        // 4. Fail-closed controls:
        //    (a) Restricted spell mana (Meeting of the Five) yields 0.
        //    (b) Mandatory additional cost (Sacrifice) yields 0.
        //    (c) Targeted mana spell (Narset's Rebuke) needs a legal target (CR 601.2c).
        //    (d) Self-exiling mana spell (Rousing Refrain) does not enter graveyard.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..10 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let meeting = scenario.add_real_card(P0, "Meeting of the Five", Zone::Hand, db);
        let sacrifice = scenario.add_real_card(P0, "Sacrifice", Zone::Hand, db);
        let rebuke = scenario.add_real_card(P0, "Narset's Rebuke", Zone::Hand, db);
        let refrain = scenario.add_real_card(P0, "Rousing Refrain", Zone::Hand, db);
        scenario.add_creature_from_oracle(P0, "Bear", 2, 2, "");
        let no_creature_state = {
            let mut s = GameScenario::new();
            s.at_phase(Phase::PreCombatMain);
            let r = s.add_real_card(P0, "Narset's Rebuke", Zone::Hand, db);
            (s.build().state().clone(), r)
        };
        let state = scenario.build().state().clone();
        assert_eq!(spell_mana_yield(&state, P0, &state.objects[&meeting]), 0);
        assert_eq!(spell_mana_yield(&state, P0, &state.objects[&sacrifice]), 0);
        assert_eq!(
            spell_mana_yield(
                &no_creature_state.0,
                P0,
                &no_creature_state.0.objects[&no_creature_state.1]
            ),
            0
        );
        assert_eq!(spell_mana_yield(&state, P0, &state.objects[&rebuke]), 3);
        assert!(spell_exiles_self_on_resolution(&state.objects[&refrain]));
    }

    #[test]
    fn castable_etb_triggers_count_as_graveyard_fillers() {
        let db = crate::test_support::shared_integration_card_db();
        let black = || ManaCost::Cost {
            shards: vec![ManaCostShard::Black],
            generic: 0,
        };
        let breach_cost = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 1,
        };
        let add_breach = |scenario: &mut GameScenario| {
            scenario
                .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
                .with_mana_cost(breach_cost())
                .id()
        };

        // 1. Regression scenario: 2 Swamps + 2 Mountains, Breach +
        //    Stitcher's Supplier in hand, Lightning Bolt + 2 lands in GY.
        let supplier_board = |swamps: usize, mountains: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..swamps {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let breach = add_breach(&mut scenario);
            scenario
                .add_creature_to_hand_from_oracle(
                    P0,
                    "Stitcher's Supplier",
                    1,
                    1,
                    "When this creature enters or dies, mill three cards.",
                )
                .with_mana_cost(black());
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            scenario.add_land_to_graveyard(P0, "Spent Swamp");
            (scenario.build().state().clone(), breach)
        };
        let (state, breach) = supplier_board(2, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
        assert!(scored_cast(&state, breach));

        // 2. Negative control: 2 Mountains leaves reach 0 (< Supplier's 1).
        let (state, breach) = supplier_board(0, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 3. Real fixture ETB fillers (Mire Triton, Satyr Wayfinder, Seasoned
        //    Pyromancer, and conditional Corpse Appraiser fail-closed guard).
        let fixture_etb_board =
            |lands: usize, card_name: &str, extra_hand_mountain: bool, gy_lands: usize| {
                let mut scenario = GameScenario::new();
                scenario.at_phase(Phase::PreCombatMain);
                for _ in 0..lands {
                    scenario.add_basic_land(P0, ManaColor::Red);
                }
                let breach = add_breach(&mut scenario);
                scenario.add_real_card(P0, card_name, Zone::Hand, db);
                if extra_hand_mountain {
                    scenario.add_real_card(P0, "Mountain", Zone::Hand, db);
                }
                scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
                for _ in 0..gy_lands {
                    scenario.add_land_to_graveyard(P0, "Spent Mountain");
                }
                (scenario.build().state().clone(), breach)
            };

        let (state, breach) = fixture_etb_board(4, "Mire Triton", false, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
        let (state, breach) = fixture_etb_board(3, "Mire Triton", false, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let (state, breach) = fixture_etb_board(4, "Satyr Wayfinder", false, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );

        let (state, breach) = fixture_etb_board(5, "Seasoned Pyromancer", true, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
        let (state, breach) = fixture_etb_board(5, "Seasoned Pyromancer", false, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let (state, breach) = fixture_etb_board(5, "Corpse Appraiser", false, 0);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 4. Phase 1 Lotus Petal refunds mana to reach Stitcher's Supplier.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario);
        scenario
            .add_artifact_to_hand_from_oracle(P0, "Lotus Petal", PETAL_ORACLE)
            .with_mana_cost(ManaCost::zero());
        scenario
            .add_creature_to_hand_from_oracle(
                P0,
                "Stitcher's Supplier",
                1,
                1,
                "When this creature enters or dies, mill three cards.",
            )
            .with_mana_cost(black());
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
    }

    #[test]
    fn sacrifice_triggered_abilities_count_as_graveyard_fillers() {
        let two_generic = || ManaCost::Cost {
            shards: Vec::new(),
            generic: 2,
        };
        let breach_cost = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 1,
        };
        let add_breach = |scenario: &mut GameScenario| {
            scenario
                .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
                .with_mana_cost(breach_cost())
                .id()
        };

        // 1. Regression scenario: 3 Mountains, Ashnod's Altar + Stitcher's Supplier
        //    on battlefield, Breach in hand, Bolt + 1 land in GY.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        scenario.add_artifact_from_oracle(
            P0,
            "Ashnod's Altar",
            "Sacrifice a creature: Add {C}{C}.",
        );
        scenario.add_creature_from_oracle(
            P0,
            "Stitcher's Supplier",
            1,
            1,
            "When this creature enters or dies, mill three cards.",
        );
        let breach = add_breach(&mut scenario);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
        assert!(scored_cast(&state, breach));

        // 2. Negative controls: no outlet, unpayable outlet, opponent-only dies mill,
        //    conditional dies mill, and leaves-without-dying mill.
        let supplier_negative_board =
            |mountains: usize, outlet_oracle: Option<&str>, trigger_oracle: &str| {
                let mut scenario = GameScenario::new();
                scenario.at_phase(Phase::PreCombatMain);
                for _ in 0..mountains {
                    scenario.add_basic_land(P0, ManaColor::Red);
                }
                if let Some(outlet) = outlet_oracle {
                    scenario.add_artifact_from_oracle(P0, "Sacrifice Outlet", outlet);
                }
                scenario.add_creature_from_oracle(P0, "Fodder Creature", 1, 1, trigger_oracle);
                let breach = add_breach(&mut scenario);
                scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
                (scenario.build().state().clone(), breach)
            };
        let (state, breach) = supplier_negative_board(
            3,
            None,
            "When this creature enters or dies, mill three cards.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = supplier_negative_board(
            2,
            Some("{1}, Sacrifice a creature: Scry 1."),
            "When this creature enters or dies, mill three cards.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = supplier_negative_board(
            3,
            Some("Sacrifice a creature: Add {C}{C}."),
            "When this creature dies, target opponent mills three cards.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = supplier_negative_board(
            3,
            Some("Sacrifice a creature: Add {C}{C}."),
            "When this creature dies, if you control a Plains, mill three cards.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = supplier_negative_board(
            3,
            Some("Sacrifice a creature: Add {C}{C}."),
            "When this creature leaves the battlefield without dying, mill three cards.",
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 3a. Watcher dies trigger with token fodder on Ashnod's Altar.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        scenario.add_artifact_from_oracle(
            P0,
            "Ashnod's Altar",
            "Sacrifice a creature: Add {C}{C}.",
        );
        scenario.add_creature_from_oracle(
            P0,
            "Self-Mill Watcher",
            2,
            2,
            "Whenever this creature or another creature dies, target player mills a card.",
        );
        let spawn = scenario
            .add_creature_from_oracle(
                P0,
                "Eldrazi Spawn",
                0,
                1,
                "Sacrifice this creature: Add {C}.",
            )
            .id();
        let breach = add_breach(&mut scenario);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let mut state = scenario.build().state().clone();
        state.objects.get_mut(&spawn).unwrap().is_token = true;
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );

        // 3b. Battlefield sacrifice-watcher trigger ("Whenever you sacrifice a creature").
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        scenario.add_creature_from_oracle(
            P0,
            "Viscera Seer",
            1,
            1,
            "Sacrifice a creature: Scry 1.",
        );
        scenario.add_creature_from_oracle(
            P0,
            "Sacrifice Watcher",
            2,
            2,
            "Whenever you sacrifice a creature, mill two cards.",
        );
        scenario.add_creature(P0, "Grizzly Bears", 2, 2);
        let breach = add_breach(&mut scenario);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );

        // 3c. Bounded single-activation outlet picks Stitcher's Supplier ahead
        //     of an earlier non-filler creature.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        scenario.add_artifact_from_oracle(
            P0,
            "Tap Outlet",
            "{T}, Sacrifice a creature: You gain 1 life.",
        );
        scenario.add_creature(P0, "Grizzly Bears", 2, 2);
        scenario.add_creature_from_oracle(
            P0,
            "Stitcher's Supplier",
            1,
            1,
            "When this creature enters or dies, mill three cards.",
        );
        let breach = add_breach(&mut scenario);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );

        // 4. Cast-from-hand dies-only creature sacrificed to a free outlet.
        let hand_dies_board = |mountains: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            scenario.add_creature_from_oracle(
                P0,
                "Viscera Seer",
                1,
                1,
                "Sacrifice a creature: Scry 1.",
            );
            let breach = add_breach(&mut scenario);
            scenario
                .add_creature_to_hand_from_oracle(
                    P0,
                    "Dies Mill",
                    2,
                    2,
                    "When this creature dies, mill four cards.",
                )
                .with_mana_cost(two_generic());
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            (scenario.build().state().clone(), breach)
        };
        let (state, breach) = hand_dies_board(4);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
        let (state, breach) = hand_dies_board(3);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 5. Cheaper non-filler fodder never masks an affordable sacrifice-filler
        //    candidate (tight mana budget, single-activation outlet cap, and
        //    snowballing mana through an Altar into a filler).
        let one_generic = || ManaCost::Cost {
            shards: Vec::new(),
            generic: 1,
        };
        let tight_filler_board = |mountains: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            scenario.add_creature_from_oracle(
                P0,
                "Viscera Seer",
                1,
                1,
                "Sacrifice a creature: Scry 1.",
            );
            let breach = add_breach(&mut scenario);
            scenario
                .add_creature_to_hand(P0, "Cheap Nonfiller", 1, 1)
                .with_mana_cost(one_generic());
            scenario
                .add_creature_to_hand_from_oracle(
                    P0,
                    "Dies Mill",
                    2,
                    2,
                    "When this creature dies, mill four cards.",
                )
                .with_mana_cost(two_generic());
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            (scenario.build().state().clone(), breach)
        };
        let (state, breach) = tight_filler_board(4);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
        assert!(scored_cast(&state, breach));
        let (state, breach) = tight_filler_board(3);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = tight_filler_board(2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let bounded_tap_filler_board = |with_bf_bears: bool, with_zero_nonfiller: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..4 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            scenario.add_artifact_from_oracle(
                P0,
                "Tap Outlet",
                "{T}, Sacrifice a creature: You gain 1 life.",
            );
            if with_bf_bears {
                scenario.add_creature(P0, "Grizzly Bears", 2, 2);
            }
            let breach = add_breach(&mut scenario);
            if with_zero_nonfiller {
                scenario
                    .add_creature_to_hand(P0, "Free Nonfiller", 0, 1)
                    .with_mana_cost(ManaCost::zero());
            }
            scenario
                .add_creature_to_hand_from_oracle(
                    P0,
                    "Dies Mill",
                    2,
                    2,
                    "When this creature dies, mill four cards.",
                )
                .with_mana_cost(two_generic());
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            (scenario.build().state().clone(), breach)
        };
        let (state, breach) = bounded_tap_filler_board(false, true);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
        let (state, breach) = bounded_tap_filler_board(true, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        scenario.add_artifact_from_oracle(
            P0,
            "Ashnod's Altar",
            "Sacrifice a creature: Add {C}{C}.",
        );
        let breach = add_breach(&mut scenario);
        scenario
            .add_creature_to_hand(P0, "Free Nonfiller", 0, 1)
            .with_mana_cost(ManaCost::zero());
        scenario
            .add_creature_to_hand_from_oracle(
                P0,
                "Dies Mill",
                2,
                2,
                "When this creature dies, mill four cards.",
            )
            .with_mana_cost(two_generic());
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );
    }

    #[test]
    fn additional_cost_spells_count_as_graveyard_fuel() {
        let db = crate::test_support::shared_integration_card_db();
        let breach_cost = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 1,
        };
        let two_generic = || ManaCost::Cost {
            shards: Vec::new(),
            generic: 2,
        };
        let one_generic = || ManaCost::Cost {
            shards: Vec::new(),
            generic: 1,
        };
        let add_breach = |scenario: &mut GameScenario| {
            scenario
                .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", BREACH_ORACLE)
                .with_mana_cost(breach_cost())
                .id()
        };

        // 1. Regression scenario: 2 Swamps + 1 Mountain, Grizzly Bears on BF,
        //    Breach + Sacrifice in hand, Sign in Blood + 1 land in GY.
        let sacrifice_board =
            |swamps: usize, mountains: usize, bf_bears: bool, extra_gy_land: bool| {
                let mut scenario = GameScenario::new();
                scenario.at_phase(Phase::PreCombatMain);
                for _ in 0..swamps {
                    scenario.add_basic_land(P0, ManaColor::Black);
                }
                for _ in 0..mountains {
                    scenario.add_basic_land(P0, ManaColor::Red);
                }
                if bf_bears {
                    scenario.add_real_card(P0, "Grizzly Bears", Zone::Battlefield, db);
                }
                let breach = add_breach(&mut scenario);
                scenario.add_real_card(P0, "Sacrifice", Zone::Hand, db);
                scenario.add_real_card(P0, "Sign in Blood", Zone::Graveyard, db);
                scenario.add_land_to_graveyard(P0, "Spent Swamp");
                if extra_gy_land {
                    scenario.add_land_to_graveyard(P0, "Spent Mountain");
                }
                (scenario.build().state().clone(), breach)
            };
        let (state, breach) = sacrifice_board(2, 1, true, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(scored_cast(&state, breach));

        // 2. Negative controls: missing creature fodder, or insufficient mana to cast Sacrifice.
        let (state, breach) = sacrifice_board(2, 1, false, true);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = sacrifice_board(1, 1, true, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 3. CostPaidObject mana yield (CR 608.2k) with token fodder:
        //    MV 2 token yields {B}{B} to cast {1} Shock -> 2 non-token arrivals;
        //    MV 0 token yields 0 mana -> Shock unaffordable -> 1 arrival.
        let token_sacrifice_board = |token_mv: Option<ManaCost>| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..2 {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            scenario.add_basic_land(P0, ManaColor::Red);
            let mut tok = scenario.add_creature(P0, "Token Creature", 2, 2);
            if let Some(cost) = token_mv {
                tok.with_mana_cost(cost);
            }
            let tok_id = tok.id();
            let breach = add_breach(&mut scenario);
            scenario.add_real_card(P0, "Sacrifice", Zone::Hand, db);
            scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Shock",
                    true,
                    "Shock deals 2 damage to any target.",
                )
                .with_mana_cost(one_generic());
            scenario.add_real_card(P0, "Sign in Blood", Zone::Graveyard, db);
            scenario.add_land_to_graveyard(P0, "Spent Swamp");
            let mut state = scenario.build().state().clone();
            state.objects.get_mut(&tok_id).unwrap().is_token = true;
            (state, breach)
        };
        let (state, breach) = token_sacrifice_board(Some(two_generic()));
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = token_sacrifice_board(None);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 4. Non-mana sacrifice additional cost (Village Rites): usable with
        //    Grizzly Bears, rejected without a creature, filler with Supplier.
        let village_rites_board = |with_bears: bool, with_supplier: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..2 {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            scenario.add_basic_land(P0, ManaColor::Red);
            if with_bears {
                scenario.add_creature(P0, "Grizzly Bears", 2, 2);
            }
            if with_supplier {
                scenario.add_creature_from_oracle(
                    P0,
                    "Stitcher's Supplier",
                    1,
                    1,
                    "When this creature enters or dies, mill three cards.",
                );
            }
            let breach = add_breach(&mut scenario);
            scenario.add_real_card(P0, "Village Rites", Zone::Hand, db);
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            if !with_supplier {
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
                if !with_bears {
                    scenario.add_land_to_graveyard(P0, "Spent Swamp");
                }
            }
            (scenario.build().state().clone(), breach)
        };
        let (state, breach) = village_rites_board(true, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = village_rites_board(false, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = village_rites_board(false, true);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_filler"
        );

        // 5. Discard additional cost (Thrill of Possibility shape): discarded
        //    card + spell put two cards into graveyard; rejected if hand is empty.
        let discard_spell_board = |with_spare_mountain: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..4 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let breach = add_breach(&mut scenario);
            scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Thrill of Possibility",
                    true,
                    "As an additional cost to cast this spell, discard a card.\nDraw two cards.",
                )
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Red],
                    generic: 1,
                });
            if with_spare_mountain {
                scenario.add_real_card(P0, "Mountain", Zone::Hand, db);
            } else {
                scenario.add_land_to_graveyard(P0, "Spent Island");
            }
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Mountain");
            let mut state = scenario.build().state().clone();
            state.lands_played_this_turn = 1;
            state.players[0].lands_played_this_turn = 1;
            (state, breach)
        };
        let (state, breach) = discard_spell_board(true);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = discard_spell_board(false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 6. CR 202.3b + CR 608.2h: transformed double-faced sacrifice fodder
        //    credits and ranks by `effective_mana_value()` (front face MV 2),
        //    beating a 1-MV creature and unlocking `{2}` burn to reach 4 cards.
        let dfc_sacrifice_board = |with_dfc: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..2 {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            scenario.add_basic_land(P0, ManaColor::Red);
            scenario
                .add_creature(P0, "Small Probe", 1, 1)
                .with_mana_cost(one_generic());
            let dfc_id = with_dfc.then(|| {
                let mut builder = scenario.add_creature(P0, "Transformed Wolf", 3, 2);
                builder.with_mana_cost(two_generic());
                builder.id()
            });
            let breach = add_breach(&mut scenario);
            scenario.add_real_card(P0, "Sacrifice", Zone::Hand, db);
            scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Two-Mana Burn",
                    true,
                    "Two-Mana Burn deals 2 damage to any target.",
                )
                .with_mana_cost(two_generic());
            scenario.add_real_card(P0, "Sign in Blood", Zone::Graveyard, db);
            let mut state = scenario.build().state().clone();
            if let Some(id) = dfc_id {
                let front = {
                    let obj = state.objects.get(&id).expect("DFC creature exists");
                    engine::game::printed_cards::snapshot_object_face(obj)
                };
                let obj = state.objects.get_mut(&id).expect("DFC creature exists");
                obj.back_face = Some(front);
                obj.mana_cost = ManaCost::NoCost;
                obj.base_mana_cost = ManaCost::NoCost;
                obj.transformed = true;
            }
            (state, breach, dfc_id)
        };
        let (state, breach, dfc_id) = dfc_sacrifice_board(true);
        let dfc_id = dfc_id.expect("DFC present");
        assert_eq!(state.objects[&dfc_id].mana_cost.mana_value(), 0);
        assert_eq!(state.objects[&dfc_id].effective_mana_value(), 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach, _) = dfc_sacrifice_board(false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
    }

    /// CR 702.34a + CR 702.81a + CR 121.4 + CR 307.1 + CR 601.2f: castable
    /// graveyard spells that fill the graveyard net of their own departure
    /// (Faithless Looting Flashback, Raven's Crime Retrace) feed Underworld
    /// Breach, while insufficient graveyard/library/mana counts, non-netting
    /// spells, or wrong timing keep Breach rejected.
    #[test]
    fn castable_graveyard_spells_serve_as_prospective_fuel() {
        let db = crate::test_support::shared_integration_card_db();
        let one_r = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 0,
        };
        let breach_cost = || ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 1,
        };
        let add_breach = |scenario: &mut GameScenario, oracle: &str| {
            scenario
                .add_enchantment_to_hand_from_oracle(P0, "Underworld Breach", oracle)
                .with_mana_cost(breach_cost())
                .id()
        };
        let scored_cast = |state: &GameState, spell: ObjectId| {
            let config = AiConfig::default();
            crate::search::score_candidates(state, P0, &config)
                .iter()
                .any(|(action, score)| {
                    matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == spell)
                        && score.is_finite()
                })
        };

        let looting_board = |mountains: usize,
                             with_land_in_gy: bool,
                             library_size: usize,
                             with_electromancer: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            if with_electromancer {
                scenario.add_creature_from_oracle(
                    P0,
                    "Goblin Electromancer",
                    2,
                    2,
                    "Instant and sorcery spells you cast cost {1} less to cast.",
                );
            }
            let breach = add_breach(&mut scenario, BREACH_ORACLE);
            scenario
                .add_spell_to_graveyard(P0, "Lightning Bolt", true)
                .with_mana_cost(one_r());
            scenario.add_real_card(P0, "Faithless Looting", Zone::Graveyard, db);
            if with_land_in_gy {
                scenario.add_land_to_graveyard(P0, "Spent Mountain");
            }
            for i in 0..library_size {
                scenario.add_card_to_library_top(P0, &format!("Lib {i}"));
            }
            (scenario.build().state().clone(), breach)
        };

        // 1. Regression board: 6 Mountains, Bolt + Faithless Looting + Mountain
        //    in graveyard, library >= 2 -> usable and kept in scored pool.
        let (state, breach) = looting_board(6, true, 2, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(scored_cast(&state, breach));

        // 2. Negative control: only 2 cards in graveyard (Bolt + Looting) ->
        //    2 - 1 + 2 = 3 <= 3 (Escape needs 3 other cards).
        let (state, breach) = looting_board(6, false, 2, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 3. Negative control (CR 121.4 + CR 704.5b): library of 1 or 0 cards
        //    cannot safely draw two cards for Faithless Looting.
        for lib in [0, 1] {
            let (state, breach) = looting_board(6, true, lib, false);
            assert_eq!(
                kind(&enabler_verdict(&state, breach)),
                "graveyard_enabler_unusable"
            );
        }

        // 4. Mana reach & cost reduction: 4 Mountains leaves reach 2 < Flashback
        //    {2}{R}, rejected; Goblin Electromancer lowers {2}{R} to {1}{R}.
        let (state, breach) = looting_board(4, true, 2, false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = looting_board(4, true, 2, true);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        // 5. Negative controls (net <= 0): Think Twice (Draw 1, Flashback {2}{U})
        //    shrinks the graveyard; Draw 2 + Discard 1 nets 0.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..6 {
            scenario.add_basic_land(P0, ManaColor::Blue);
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario, BREACH_ORACLE);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        scenario.add_real_card(P0, "Think Twice", Zone::Graveyard, db);
        scenario.with_library_top(P0, &["Lib A", "Lib B"]);
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..6 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario, BREACH_ORACLE);
        scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
        scenario.add_land_to_graveyard(P0, "Spent Mountain");
        scenario
            .add_spell_to_graveyard(P0, "Cantrip Discard", false)
            .from_oracle_text("Draw two cards, then discard a card.\nFlashback {1}{R}")
            .with_mana_cost(breach_cost());
        scenario.with_library_top(P0, &["Lib A", "Lib B"]);
        let state = scenario.build().state().clone();
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 6. Negative control (CR 307.1): sorcery Faithless Looting is not
        //    castable at the opponent's end step.
        let (mut state, breach) = looting_board(6, true, 2, false);
        state.active_player = P1;
        state.priority_player = P0;
        state.phase = Phase::End;
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 7. Positive control (CR 702.81a Retrace): Raven's Crime ({B}) stays in
        //    the graveyard and discards a spare Mountain from hand.
        let retrace_board = |with_hand_land: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            for _ in 0..2 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let breach = add_breach(&mut scenario, BREACH_ORACLE);
            scenario.add_spell_to_graveyard(P0, "Lightning Bolt", true);
            scenario.add_land_to_graveyard(P0, "Spent Swamp");
            scenario.add_real_card(P0, "Raven's Crime", Zone::Graveyard, db);
            if with_hand_land {
                scenario.add_real_card(P0, "Mountain", Zone::Hand, db);
            }
            let mut state = scenario.build().state().clone();
            state.lands_played_this_turn = 1;
            state.players[0].lands_played_this_turn = 1;
            (state, breach)
        };
        let (state, breach) = retrace_board(true);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        let (state, breach) = retrace_board(false);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        // 8. Shared library budget (CR 121.4 + CR 704.5b): two Flashback
        //    Faithless Lootings share one library; with only 2 cards in library,
        //    only the first can draw without decking (GY 2 -> 3 <= 3), whereas 4
        //    cards in library lets both resolve (GY 2 -> 4 > 3).
        let dual_looting_board = |library_size: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..8 {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let breach = add_breach(&mut scenario, BREACH_ORACLE);
            scenario.add_real_card(P0, "Faithless Looting", Zone::Graveyard, db);
            scenario.add_real_card(P0, "Faithless Looting", Zone::Graveyard, db);
            for i in 0..library_size {
                scenario.add_card_to_library_top(P0, &format!("Lib {i}"));
            }
            (scenario.build().state().clone(), breach)
        };
        let (state, breach) = dual_looting_board(2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = dual_looting_board(4);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );

        // 9. Repeatable Retrace (CR 702.81a): 5 untapped Mountains, Underworld
        //    Breach + two Mountains in hand, and Flame Jab + Lightning Bolt in
        //    graveyard retraces Flame Jab twice (GY 2 -> 4 > 3), while 1 hand
        //    land, 3 Mountains, or non-repeatable Mayhem (CR 702.187a-b +
        //    CR 400.7) stay rejected.
        let flame_jab_board = |mountains: usize, hand_lands: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..mountains {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let breach = add_breach(&mut scenario, BREACH_ORACLE);
            for _ in 0..hand_lands {
                scenario.add_real_card(P0, "Mountain", Zone::Hand, db);
            }
            scenario
                .add_spell_to_graveyard(P0, "Lightning Bolt", true)
                .with_mana_cost(one_r());
            scenario.add_real_card(P0, "Flame Jab", Zone::Graveyard, db);
            let mut state = scenario.build().state().clone();
            state.lands_played_this_turn = 1;
            state.players[0].lands_played_this_turn = 1;
            (state, breach)
        };
        let (state, breach) = flame_jab_board(5, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_usable"
        );
        assert!(scored_cast(&state, breach));
        let (state, breach) = flame_jab_board(5, 1);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );
        let (state, breach) = flame_jab_board(3, 2);
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable"
        );

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..6 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let breach = add_breach(&mut scenario, BREACH_ORACLE);
        scenario
            .add_spell_to_graveyard(P0, "Lightning Bolt", true)
            .with_mana_cost(one_r());
        let mayhem_id = scenario
            .add_spell_to_graveyard(P0, "Mayhem Probe", false)
            .from_oracle_text("Draw a card, then discard a card.")
            .with_mana_cost(breach_cost())
            .id();
        scenario.with_library_top(P0, &["Lib A", "Lib B", "Lib C", "Lib D"]);
        let mut state = scenario.build().state().clone();
        {
            let obj = state.objects.get_mut(&mayhem_id).unwrap();
            obj.keywords.push(Keyword::Mayhem(one_r()));
            obj.base_keywords.push(Keyword::Mayhem(one_r()));
            obj.discarded_turn = Some(state.turn_number);
        }
        assert!(
            effective_mayhem_cost(&state, mayhem_id).is_some(),
            "reach guard: Mayhem Probe parsed its Mayhem keyword"
        );
        assert_eq!(
            kind(&enabler_verdict(&state, breach)),
            "graveyard_enabler_unusable",
            "Mayhem is one-shot per discard and must not loop in the fuel check"
        );
    }
}
