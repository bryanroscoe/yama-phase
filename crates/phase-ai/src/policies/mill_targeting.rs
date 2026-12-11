//! Mill Targeting Optimization Policy
//!
//! Improves targeting for mill effects with conditional payoff, like Szarekh
//! which mills 3 cards and lets you put artifact creature/Vehicle cards from
//! those milled cards into your hand. This policy evaluates target selection
//! based on the probability of hitting desired card types.
//!
//! CR 701.17a: To mill a player, a player puts the top cards of their library
//! into their graveyard. This policy optimizes targeting for mill effects that
//! have conditional retrieval from the milled cards.
//!
//! It also vetoes casting a pure-mill Storm spell (CR 702.40a) for a trivial
//! mill outside a mill or graveyard plan; see [`storm_mill_verdict`].

use engine::game::casting::spell_objects_available_to_cast;
use engine::game::game_object::GameObject;
use engine::game::players;
use engine::types::ability::{AbilityKind, Effect, QuantityExpr, TargetFilter, TargetRef};
use engine::types::actions::GameAction;
use engine::types::card_type::CoreType;
use engine::types::game_state::GameState;
use engine::types::identifiers::ObjectId;
use engine::types::keywords::Keyword;
use engine::types::mana::ManaCost;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;

use super::context::PolicyContext;
use super::recursion_awareness::{
    effective_spell_mana_value, same_turn_graveyard_enabler, static_graveyard_access,
};
use super::registry::{DecisionKind, PolicyId, PolicyReason, PolicyVerdict, TacticalPolicy};
use crate::ability_chain::collect_chain_effects;
use crate::features::lifegain::filter_is_opponent_scoped;
use crate::features::DeckFeatures;
use crate::tactical_gate::object_pays_off_casts;

/// Bonus for targeting opponents likely to have desired card types.
const TARGET_BONUS: f64 = 0.3;

/// Penalty for self-milling when not beneficial.
const SELF_MILL_PENALTY: f64 = -0.2;

/// Penalty for targeting opponents with empty libraries.
const EMPTY_LIBRARY_PENALTY: f64 = -1.0;

pub struct MillTargetingPolicy;

impl TacticalPolicy for MillTargetingPolicy {
    fn id(&self) -> PolicyId {
        PolicyId::MillTargeting
    }

    fn decision_kinds(&self) -> &'static [DecisionKind] {
        &[DecisionKind::SelectTarget, DecisionKind::CastSpell]
    }

    fn activation(
        &self,
        _features: &DeckFeatures,
        _state: &GameState,
        _player: PlayerId,
    ) -> Option<f32> {
        Some(1.0) // activation-constant:
    }

    fn verdict(&self, ctx: &PolicyContext<'_>) -> PolicyVerdict {
        if let GameAction::CastSpell { object_id, .. } = &ctx.candidate.action {
            return storm_mill_verdict(ctx, *object_id);
        }
        let GameAction::SelectTargets { targets } = &ctx.candidate.action else {
            return PolicyVerdict::Score {
                delta: 0.0,
                reason: PolicyReason::new("mill_targeting_na"),
            };
        };

        if targets.is_empty() {
            return PolicyVerdict::Score {
                delta: 0.0,
                reason: PolicyReason::new("mill_targeting_no_target"),
            };
        }

        // Check if the ability has mill with conditional payoff
        let has_conditional_payoff = has_mill_with_conditional_payoff(ctx);
        if !has_conditional_payoff {
            return PolicyVerdict::Score {
                delta: 0.0,
                reason: PolicyReason::new("mill_targeting_no_conditional"),
            };
        }

        let target = &targets[0];
        let mut delta = 0.0;

        // Check if targeting self
        if let TargetRef::Player(player) = target {
            if *player == ctx.ai_player {
                delta += SELF_MILL_PENALTY;
            } else {
                // Bonus for targeting opponent
                delta += TARGET_BONUS;
            }

            // CR 401.3 + CR 400.1: library size is public; read it from `library_of`, which resolves a shared pile.
            if ctx.state.players.get(player.0 as usize).is_some()
                && ctx.state.library_of(*player).is_empty()
            {
                delta += EMPTY_LIBRARY_PENALTY;
            }
        }

        PolicyVerdict::Score {
            delta,
            reason: PolicyReason::new("mill_targeting_score"),
        }
    }
}

/// How much smaller than the smallest opponent library the whole storm mill
/// must be before the cast counts as trivial: a quarter of the library or less
/// is disruption at best, never the win this card class exists for.
const TRIVIAL_MILL_LIBRARY_FRACTION: u32 = 4;

/// One copy of a pure-mill Storm spell: how many cards it mills, and whether
/// it may be aimed at the AI itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StormMill {
    per_copy: u32,
    can_target_self: bool,
}

/// The fixed cards one copy of a pure-mill Storm spell mills (Brain Freeze:
/// "Target player mills three cards." + storm), or `None` for anything else.
///
/// Card-local: an instant or sorcery with storm (CR 702.40a) whose every
/// unconditional spell instruction is a fixed-count mill into the graveyard
/// (CR 701.17a). Any other instruction — a draw, damage, a retrieval of the
/// milled cards — or a variable count leaves the card outside the class. A
/// mill not aimed only at opponents can mill the AI too.
fn pure_storm_mill_count(object: &GameObject) -> Option<StormMill> {
    let core = &object.card_types.core_types;
    if !(core.contains(&CoreType::Instant) || core.contains(&CoreType::Sorcery))
        || !object.has_keyword(&Keyword::Storm)
    {
        return None;
    }
    let mut per_copy = 0u32;
    let mut can_target_self = false;
    for ability in object
        .abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
    {
        for effect in collect_chain_effects(ability) {
            let Effect::Mill {
                count: QuantityExpr::Fixed { value },
                destination: Zone::Graveyard,
                target,
                ..
            } = effect
            else {
                return None;
            };
            per_copy = per_copy.saturating_add(u32::try_from(*value).ok()?);
            can_target_self |= !matches!(target, TargetFilter::Opponent)
                && !filter_is_opponent_scoped(Some(target));
        }
    }
    (per_copy > 0).then_some(StormMill {
        per_copy,
        can_target_self,
    })
}

/// A pure-mill Storm spell (see [`pure_storm_mill_count`]) cast for a trivial
/// mill spends the card for a few milled cards; held until more spells have
/// been cast, its copies can mill a whole library. Rejected when all hold:
///
/// * the deck is not a mill deck (`features.mill.commitment` below its floor);
/// * the original and its copies (CR 702.40a: one per other spell cast before
///   it this turn) mill at most a quarter of the smallest library it can
///   reach — every living opponent's, and the AI's own when the mill may
///   target the AI — so nobody comes near decking (CR 704.5b) and no real
///   self-mill happens;
/// * no other castable storm spell is in hand (this cast raises its count);
/// * nothing the AI has turns its own milled cards into value: no permanent
///   granting graveyard casting on its battlefield, no same-turn graveyard
///   enabler in hand, no reanimator commitment, and no cast payoff on its
///   battlefield.
///
/// Card-local class check first; then counts and one battlefield walk.
fn storm_mill_verdict(ctx: &PolicyContext<'_>, object_id: ObjectId) -> PolicyVerdict {
    let neutral = |kind: &'static str| PolicyVerdict::neutral(PolicyReason::new(kind));
    let Some(object) = ctx.state.objects.get(&object_id) else {
        return neutral("storm_mill_na");
    };
    let Some(StormMill {
        per_copy,
        can_target_self,
    }) = pure_storm_mill_count(object)
    else {
        return neutral("storm_mill_na");
    };
    let features = ctx.context.session.features.get(&ctx.ai_player);
    if features.is_some_and(|features| {
        features.mill.commitment >= crate::features::mill::COMMITMENT_FLOOR
            || features.reanimator.commitment >= crate::features::reanimator::COMMITMENT_FLOOR
    }) {
        return neutral("storm_mill_deck_plan");
    }
    let storm_count = ctx
        .state
        .spells_cast_this_turn_by_player
        .values()
        .fold(0u32, |count, spells| {
            count.saturating_add(spells.len() as u32)
        });
    let total = per_copy.saturating_mul(storm_count.saturating_add(1));
    let Some(smallest_library) = players::opponents(ctx.state, ctx.ai_player)
        .into_iter()
        .filter(|opponent| {
            ctx.state
                .players
                .get(opponent.0 as usize)
                .is_some_and(|player| !player.is_eliminated)
        })
        .chain(can_target_self.then_some(ctx.ai_player))
        .map(|player| ctx.state.library_of(player).len() as u32)
        .min()
    else {
        return neutral("storm_mill_na");
    };
    if total.saturating_mul(TRIVIAL_MILL_LIBRARY_FRACTION) > smallest_library {
        return neutral("storm_mill_meaningful");
    }
    let reach = crate::reach::mana_capacity(ctx.state, ctx.ai_player)
        .saturating_sub(effective_spell_mana_value(ctx.state, ctx.ai_player, object));
    let storm_follow_up_in_reach = |card: &GameObject| {
        card.id != object_id
            && card.has_keyword(&Keyword::Storm)
            && matches!(card.mana_cost, ManaCost::Cost { .. })
            && effective_spell_mana_value(ctx.state, ctx.ai_player, card) <= reach
    };
    let hand = ctx
        .state
        .players
        .get(ctx.ai_player.0 as usize)
        .map(|player| player.hand.iter().filter(|&&id| id != object_id))
        .into_iter()
        .flatten()
        .filter_map(|id| ctx.state.objects.get(id));
    for card in hand {
        if storm_follow_up_in_reach(card) {
            return neutral("storm_mill_storm_follow_up");
        }
        if same_turn_graveyard_enabler(card).is_some() {
            return neutral("storm_mill_graveyard_payoff");
        }
    }
    if spell_objects_available_to_cast(ctx.state, ctx.ai_player)
        .into_iter()
        .filter_map(|id| ctx.state.objects.get(&id))
        .any(storm_follow_up_in_reach)
    {
        return neutral("storm_mill_storm_follow_up");
    }
    for permanent in ctx
        .state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .filter(|permanent| permanent.controller == ctx.ai_player)
    {
        if permanent
            .static_definitions
            .iter_unchecked()
            .any(|definition| static_graveyard_access(definition).is_some())
        {
            return neutral("storm_mill_graveyard_payoff");
        }
        if object_pays_off_casts(permanent) {
            return neutral("storm_mill_cast_payoff");
        }
    }
    PolicyVerdict::reject(
        PolicyReason::new("storm_mill_trivial")
            .with_fact("mill", total as i64)
            .with_fact("library", smallest_library as i64),
    )
}

/// Check if the ability being activated has a mill effect with conditional payoff
/// (e.g., "mill X cards, you may put [type] cards from among them into your hand").
fn has_mill_with_conditional_payoff(ctx: &PolicyContext<'_>) -> bool {
    // Check if the source has a mill ability with conditional retrieval
    ctx.source_object()
        .map(|obj| {
            obj.abilities.iter().any(|ability| {
                let effects = crate::cast_facts::collect_definition_effects(ability);
                let has_mill = effects.iter().any(|e| matches!(e, Effect::Mill { .. }));
                let has_retrieval = effects.iter().any(|e| match e {
                    // CR 701.17a: milled cards go to the graveyard, so a payoff
                    // that retrieves milled cards must source from the graveyard.
                    // A bare library-top `Draw` (Thought Scour) is a cantrip, not
                    // milled-card retrieval, and must not qualify.
                    Effect::ChooseFromZone {
                        zone,
                        additional_zones,
                        ..
                    } => *zone == Zone::Graveyard || additional_zones.contains(&Zone::Graveyard),
                    Effect::ChangeZone {
                        origin: Some(Zone::Graveyard),
                        ..
                    } => true,
                    _ => false,
                });
                has_mill && has_retrieval
            })
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::config::AiConfig;
    use crate::context::AiContext;
    use engine::ai_support::{ActionMetadata, AiDecisionContext, CandidateAction, TacticalClass};
    use engine::game::zones::create_object;
    use engine::types::ability::{
        AbilityDefinition, AbilityKind, Chooser, QuantityExpr, ResolvedAbility, TargetFilter,
        ZoneChoiceCandidateSource, ZoneOwner,
    };
    use engine::types::game_state::WaitingFor;
    use engine::types::identifiers::{CardId, ObjectId};
    use engine::types::zones::Zone;

    const AI: PlayerId = PlayerId(0);
    const OPP: PlayerId = PlayerId(1);

    fn add_source_with_ability(state: &mut GameState, ability: AbilityDefinition) -> ObjectId {
        let id = create_object(
            state,
            CardId(state.objects.len() as u64 + 1),
            AI,
            "Mill Source".to_string(),
            Zone::Battlefield,
        );
        Arc::make_mut(&mut state.objects.get_mut(&id).unwrap().abilities).push(ability);
        id
    }

    fn mill_effect() -> Effect {
        Effect::Mill {
            count: QuantityExpr::Fixed { value: 3 },
            target: TargetFilter::Player,
            destination: Zone::Graveyard,
            position: engine::types::ability::LibraryPosition::Top,
        }
    }

    fn choose_from_zone_effect() -> Effect {
        Effect::ChooseFromZone {
            count: 1,
            zone: Zone::Graveyard,
            additional_zones: Vec::new(),
            zone_owner: ZoneOwner::Controller,
            filter: None,
            chooser: Chooser::Controller.into(),
            candidate_source: ZoneChoiceCandidateSource::Legacy,
            reciprocal_role: None,
            gather_role: None,
            up_to: false,
            selection: engine::types::ability::CardSelectionMode::Chosen,
            constraint: None,
        }
    }

    fn mill_with_payoff_ability() -> AbilityDefinition {
        let mut ability = AbilityDefinition::new(AbilityKind::Activated, mill_effect());
        ability.sub_ability = Some(Box::new(AbilityDefinition::new(
            AbilityKind::Activated,
            choose_from_zone_effect(),
        )));
        ability
    }

    fn score_target(state: &GameState, source_id: ObjectId, target: TargetRef) -> PolicyVerdict {
        let pending = ResolvedAbility::new(mill_effect(), Vec::new(), source_id, AI);
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::MultiTargetSelection {
                player: AI,
                legal_targets: Vec::new(),
                min_targets: 1,
                max_targets: 1,
                pending_ability: Box::new(pending),
            },
            candidates: Vec::new(),
        };
        let candidate = CandidateAction {
            action: GameAction::SelectTargets {
                targets: vec![target],
            },
            metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Target),
        };
        let config = AiConfig::default();
        let context = AiContext::empty(&config.weights);
        let ctx = PolicyContext {
            state,
            decision: &decision,
            candidate: &candidate,
            ai_player: AI,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };
        MillTargetingPolicy.verdict(&ctx)
    }

    fn add_library_card(state: &mut GameState, owner: PlayerId) {
        create_object(
            state,
            CardId(state.objects.len() as u64 + 1),
            owner,
            "Library Card".to_string(),
            Zone::Library,
        );
    }

    fn score_delta(verdict: PolicyVerdict, expected_reason: &str) -> f64 {
        let PolicyVerdict::Score { delta, reason } = verdict else {
            panic!("expected score verdict");
        };
        assert_eq!(reason.kind, expected_reason);
        delta
    }

    #[test]
    fn opponent_target_gets_bonus_for_mill_with_choose_from_zone_payoff() {
        let mut state = GameState::new_two_player(42);
        let source_id = add_source_with_ability(&mut state, mill_with_payoff_ability());
        add_library_card(&mut state, OPP);

        let delta = score_delta(
            score_target(&state, source_id, TargetRef::Player(OPP)),
            "mill_targeting_score",
        );

        assert_eq!(delta, TARGET_BONUS);
    }

    #[test]
    fn self_target_gets_self_mill_penalty_for_conditional_payoff() {
        let mut state = GameState::new_two_player(42);
        let source_id = add_source_with_ability(&mut state, mill_with_payoff_ability());
        add_library_card(&mut state, AI);

        let delta = score_delta(
            score_target(&state, source_id, TargetRef::Player(AI)),
            "mill_targeting_score",
        );

        assert_eq!(delta, SELF_MILL_PENALTY);
    }

    fn draw_effect() -> Effect {
        Effect::Draw {
            count: QuantityExpr::Fixed { value: 1 },
            target: TargetFilter::Controller,
        }
    }

    fn change_zone_from_graveyard_effect() -> Effect {
        Effect::ChangeZone {
            actor: engine::types::ability::LibraryInstructionActor::Controller,
            library_shuffle: Default::default(),
            origin: Some(Zone::Graveyard),
            destination: Zone::Hand,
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
        }
    }

    fn mill_with_sub_effect(sub: Effect) -> AbilityDefinition {
        let mut ability = AbilityDefinition::new(AbilityKind::Activated, mill_effect());
        ability.sub_ability = Some(Box::new(AbilityDefinition::new(
            AbilityKind::Activated,
            sub,
        )));
        ability
    }

    #[test]
    fn mill_plus_library_draw_is_not_conditional_payoff() {
        // Thought Scour class: `Mill{Player}` + `Draw{Controller}` is a library-top
        // cantrip, not milled-card retrieval (milled cards land in the graveyard,
        // CR 701.17a). It must NOT qualify — reverting the tightening (re-adding the
        // bare `Effect::Draw` arm) flips this to `mill_targeting_score`.
        let mut state = GameState::new_two_player(42);
        let source_id = add_source_with_ability(&mut state, mill_with_sub_effect(draw_effect()));
        add_library_card(&mut state, OPP);

        let delta = score_delta(
            score_target(&state, source_id, TargetRef::Player(OPP)),
            "mill_targeting_no_conditional",
        );

        assert_eq!(delta, 0.0);
    }

    #[test]
    fn mill_plus_change_zone_from_graveyard_qualifies() {
        // Positive reach-guard: a graveyard-sourced retrieval
        // (`ChangeZone{ origin: Graveyard }`) after a mill IS milled-card retrieval,
        // so it still qualifies for the opponent-target bonus.
        let mut state = GameState::new_two_player(42);
        let source_id = add_source_with_ability(
            &mut state,
            mill_with_sub_effect(change_zone_from_graveyard_effect()),
        );
        add_library_card(&mut state, OPP);

        let delta = score_delta(
            score_target(&state, source_id, TargetRef::Player(OPP)),
            "mill_targeting_score",
        );

        assert_eq!(delta, TARGET_BONUS);
    }

    #[test]
    fn mill_without_retrieval_payoff_is_neutral() {
        let mut state = GameState::new_two_player(42);
        let source_id = add_source_with_ability(
            &mut state,
            AbilityDefinition::new(AbilityKind::Activated, mill_effect()),
        );

        let delta = score_delta(
            score_target(&state, source_id, TargetRef::Player(OPP)),
            "mill_targeting_no_conditional",
        );

        assert_eq!(delta, 0.0);
    }

    fn dandan_state_with_pile(pile: usize) -> (GameState, ObjectId) {
        let mut state = GameState::new(engine::types::format::FormatConfig::dandan(), 2, 42);
        let source_id = add_source_with_ability(&mut state, mill_with_payoff_ability());
        for _ in 0..pile {
            add_library_card(&mut state, OPP);
        }
        assert_eq!(state.library_of(OPP).len(), pile, "reach: pile is shared");
        assert!(
            state.players[OPP.0 as usize].library.is_empty(),
            "reach: the pile is held by the canonical seat"
        );
        (state, source_id)
    }

    #[test]
    fn shared_pile_is_not_an_empty_library_for_the_non_holder_seat() {
        let (state, source_id) = dandan_state_with_pile(3);
        let delta = score_delta(
            score_target(&state, source_id, TargetRef::Player(OPP)),
            "mill_targeting_score",
        );
        assert_eq!(delta, TARGET_BONUS);
    }

    #[test]
    fn empty_shared_pile_keeps_the_empty_library_penalty() {
        let (state, source_id) = dandan_state_with_pile(0);
        let delta = score_delta(
            score_target(&state, source_id, TargetRef::Player(OPP)),
            "mill_targeting_score",
        );
        assert_eq!(delta, TARGET_BONUS + EMPTY_LIBRARY_PENALTY);
    }
}

#[cfg(test)]
mod storm_mill_tests {
    use super::*;
    use crate::config::AiConfig;
    use crate::context::AiContext;
    use engine::ai_support::{ActionMetadata, AiDecisionContext, CandidateAction, TacticalClass};
    use engine::game::scenario::{GameScenario, P0, P1};
    use engine::game::scenario_db::GameScenarioDbExt;
    use engine::types::ability::{
        CardPlayMode, CastingPermission, Duration, PlayFromExileProvenance,
    };
    use engine::types::game_state::{CastPaymentMode, SpellCastRecord, WaitingFor};
    use engine::types::mana::{ManaColor, ManaCost, ManaCostShard};
    use engine::types::phase::Phase;
    use engine::types::statics::CastFrequency;
    use engine::types::zones::{EtbTapState, Zone};

    // Storm itself comes from the card's keyword list (as MTGJSON supplies
    // it), added by the builder below; the Oracle text carries the effect.
    const BRAIN_FREEZE_ORACLE: &str = "Target player mills three cards.";
    const STORM_DRAIN_ORACLE: &str = "Target player mills three cards. You draw a card.";
    const OPPONENT_MILL_ORACLE: &str = "Target opponent mills three cards.";
    const BREACH_ORACLE: &str = "Each nonland card in your graveyard has escape. The escape cost is equal to the card's mana cost plus exile three other cards from your graveyard.\nAt the beginning of the end step, sacrifice this enchantment.";
    const GUTTERSNIPE_ORACLE: &str =
        "Whenever you cast an instant or sorcery spell, this creature deals 2 damage to each opponent.";

    #[derive(Clone, Copy, PartialEq)]
    enum Support {
        None,
        BreachInHand,
        CastPayoff,
        /// Another storm spell in hand, castable (with a third Island) or not.
        StormInHand {
            affordable: bool,
        },
    }

    /// The AI's own library in most boards: a Commander-sized deck after a
    /// few turns, so a trivial mill aimed at the AI is trivial too.
    const OWN_LIBRARY: usize = 85;

    /// The AI's main phase with two Islands, `oracle` in hand, `library` cards
    /// in the opponent's library, [`OWN_LIBRARY`] in the AI's, and
    /// `prior_spells` already cast this turn.
    fn storm_board(
        oracle: &str,
        library: usize,
        prior_spells: usize,
        support: Support,
    ) -> (GameState, ObjectId) {
        storm_board_with_own_library(oracle, library, OWN_LIBRARY, prior_spells, support)
    }

    fn storm_board_with_own_library(
        oracle: &str,
        library: usize,
        own_library: usize,
        prior_spells: usize,
        support: Support,
    ) -> (GameState, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..2 {
            scenario.add_basic_land(P0, ManaColor::Blue);
        }
        for index in 0..own_library {
            scenario.add_card_to_library_top(P0, &format!("Own Card {index}"));
        }
        let id = scenario
            .add_spell_to_hand_from_oracle(P0, "Storm Mill", true, oracle)
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Blue],
                generic: 1,
            })
            .with_keyword(Keyword::Storm)
            .id();
        for index in 0..library {
            scenario.add_card_to_library_top(P1, &format!("Library Card {index}"));
        }
        match support {
            Support::None => {}
            Support::BreachInHand => {
                scenario.add_enchantment_to_hand_from_oracle(
                    P0,
                    "Underworld Breach",
                    BREACH_ORACLE,
                );
            }
            Support::CastPayoff => {
                scenario.add_creature_from_oracle(P0, "Guttersnipe", 2, 2, GUTTERSNIPE_ORACLE);
            }
            Support::StormInHand { affordable } => {
                if affordable {
                    scenario.add_basic_land(P0, ManaColor::Blue);
                }
                scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Storm Finisher",
                        true,
                        "Storm Finisher deals 1 damage to any target.",
                    )
                    .with_mana_cost(ManaCost::Cost {
                        shards: Vec::new(),
                        generic: 1,
                    })
                    .with_keyword(Keyword::Storm);
            }
        }
        let mut state = scenario.build().state().clone();
        state.spells_cast_this_turn_by_player.insert(
            P0,
            (0..prior_spells)
                .map(|_| SpellCastRecord::default())
                .collect(),
        );
        (state, id)
    }

    fn verdict(state: &GameState, spell: ObjectId) -> PolicyVerdict {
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
        MillTargetingPolicy.verdict(&PolicyContext {
            state,
            decision: &decision,
            candidate: &candidate,
            ai_player: P0,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        })
    }

    fn kind(verdict: &PolicyVerdict) -> &'static str {
        match verdict {
            PolicyVerdict::Reject { reason } | PolicyVerdict::Score { reason, .. } => reason.kind,
        }
    }

    /// Reach guard: the parsed pure-mill storm spell is in the class, and a
    /// storm mill that also draws is not.
    #[test]
    fn pure_storm_mill_is_recognised_from_its_parsed_text() {
        let (state, spell) = storm_board(BRAIN_FREEZE_ORACLE, 0, 0, Support::None);
        assert_eq!(
            pure_storm_mill_count(&state.objects[&spell]),
            Some(StormMill {
                per_copy: 3,
                can_target_self: true
            })
        );
        let (state, spell) = storm_board(OPPONENT_MILL_ORACLE, 0, 0, Support::None);
        assert_eq!(
            pure_storm_mill_count(&state.objects[&spell]),
            Some(StormMill {
                per_copy: 3,
                can_target_self: false
            })
        );
        let (state, spell) = storm_board(STORM_DRAIN_ORACLE, 0, 0, Support::None);
        assert_eq!(pure_storm_mill_count(&state.objects[&spell]), None);
        let (mut state, spell) = storm_board(BRAIN_FREEZE_ORACLE, 0, 0, Support::None);
        state
            .objects
            .get_mut(&spell)
            .unwrap()
            .keywords
            .retain(|keyword| *keyword != Keyword::Storm);
        assert_eq!(
            pure_storm_mill_count(&state.objects[&spell]),
            None,
            "a mill spell without storm is outside the class"
        );
    }

    #[test]
    fn trivial_storm_mill_is_rejected() {
        let (state, spell) = storm_board(BRAIN_FREEZE_ORACLE, 40, 0, Support::None);
        let trivial = verdict(&state, spell);
        assert!(
            matches!(trivial, PolicyVerdict::Reject { .. }),
            "{trivial:?}"
        );
        assert_eq!(kind(&trivial), "storm_mill_trivial");
        let (state, spell) = storm_board(STORM_DRAIN_ORACLE, 40, 0, Support::None);
        assert_eq!(kind(&verdict(&state, spell)), "storm_mill_na");
    }

    /// The storm count multiplies the mill: three copies plus the original
    /// mill twelve, over a quarter of a 40-card library.
    #[test]
    fn storm_count_makes_the_mill_meaningful() {
        let (state, spell) = storm_board(BRAIN_FREEZE_ORACLE, 40, 2, Support::None);
        assert_eq!(kind(&verdict(&state, spell)), "storm_mill_trivial");
        let (state, spell) = storm_board(BRAIN_FREEZE_ORACLE, 40, 3, Support::None);
        assert_eq!(kind(&verdict(&state, spell)), "storm_mill_meaningful");
        let (state, spell) = storm_board(BRAIN_FREEZE_ORACLE, 8, 0, Support::None);
        assert_eq!(
            kind(&verdict(&state, spell)),
            "storm_mill_meaningful",
            "three of eight cards is real pressure on a short library"
        );
    }

    #[test]
    fn storm_mill_with_a_graveyard_or_cast_payoff_stands_down() {
        let (state, spell) = storm_board(BRAIN_FREEZE_ORACLE, 40, 0, Support::BreachInHand);
        assert_eq!(kind(&verdict(&state, spell)), "storm_mill_graveyard_payoff");
        let (state, spell) = storm_board(BRAIN_FREEZE_ORACLE, 40, 0, Support::CastPayoff);
        assert_eq!(kind(&verdict(&state, spell)), "storm_mill_cast_payoff");
    }

    /// S4: a mill that may target the AI counts the AI's own library, so a
    /// real self-mill (three of eight cards) is kept; aimed only at opponents
    /// it is still trivial.
    #[test]
    fn self_mill_against_a_short_own_library_is_kept() {
        let (state, spell) =
            storm_board_with_own_library(BRAIN_FREEZE_ORACLE, 40, 8, 0, Support::None);
        assert_eq!(kind(&verdict(&state, spell)), "storm_mill_meaningful");
        let (state, spell) =
            storm_board_with_own_library(OPPONENT_MILL_ORACLE, 40, 8, 0, Support::None);
        assert_eq!(kind(&verdict(&state, spell)), "storm_mill_trivial");
    }

    /// S4: another castable storm spell in hand gets a copy from this cast,
    /// so the cast is part of a chain; one the AI can't pay for is not.
    #[test]
    fn castable_storm_spell_in_hand_stands_down() {
        let (state, spell) = storm_board(
            BRAIN_FREEZE_ORACLE,
            40,
            0,
            Support::StormInHand { affordable: true },
        );
        assert_eq!(kind(&verdict(&state, spell)), "storm_mill_storm_follow_up");
        let (state, spell) = storm_board(
            BRAIN_FREEZE_ORACLE,
            40,
            0,
            Support::StormInHand { affordable: false },
        );
        assert_eq!(kind(&verdict(&state, spell)), "storm_mill_trivial");
    }

    #[test]
    fn trivial_storm_mill_is_dropped_from_the_scored_pool() {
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
        let (state, spell) = storm_board(BRAIN_FREEZE_ORACLE, 40, 0, Support::None);
        assert!(
            engine::ai_support::candidate_actions(&state)
                .iter()
                .any(|candidate| matches!(
                    candidate.action,
                    GameAction::CastSpell { object_id, .. } if object_id == spell
                )),
            "reach guard: the engine issues the storm mill cast"
        );
        assert!(!scored(&state, spell), "the trivial storm mill is vetoed");
        let (state, spell) = storm_board(BRAIN_FREEZE_ORACLE, 8, 0, Support::None);
        assert!(scored(&state, spell), "a meaningful mill keeps the cast");
        let (state, spell) =
            storm_board_with_own_library(BRAIN_FREEZE_ORACLE, 40, 8, 0, Support::None);
        assert!(scored(&state, spell), "a real self-mill keeps the cast");
    }

    #[test]
    fn storm_follow_up_prices_both_spells_with_effective_casting_costs() {
        let db = crate::test_support::shared_integration_card_db();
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

        // 1. Regression scenario: Goblin Electromancer reduces Brain Freeze
        //    ({1}{U} -> {U}) and Grapeshot ({1}{R} -> {R}) with Island + Mountain.
        let electromancer_storm_board = |with_electromancer: bool, add_mountain: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            if add_mountain {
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
            let brain_freeze = scenario.add_real_card(P0, "Brain Freeze", Zone::Hand, db);
            scenario.add_real_card(P0, "Grapeshot", Zone::Hand, db);
            for index in 0..40 {
                scenario.add_card_to_library_top(P1, &format!("Opp Card {index}"));
            }
            for index in 0..OWN_LIBRARY {
                scenario.add_card_to_library_top(P0, &format!("Own Card {index}"));
            }
            (scenario.build().state().clone(), brain_freeze)
        };

        let (state, brain_freeze) = electromancer_storm_board(true, true);
        assert_eq!(
            kind(&verdict(&state, brain_freeze)),
            "storm_mill_storm_follow_up"
        );
        assert!(scored(&state, brain_freeze));

        // 2. Negative controls: without Electromancer (printed 2+2 > 2), or
        //    with Electromancer and only 1 Island (reach 0 < 1).
        let (state, brain_freeze) = electromancer_storm_board(false, true);
        assert_eq!(kind(&verdict(&state, brain_freeze)), "storm_mill_trivial");

        let (state, brain_freeze) = electromancer_storm_board(true, false);
        assert_eq!(kind(&verdict(&state, brain_freeze)), "storm_mill_trivial");

        // 3. Off-hand PlayFromExile storm follow-up with Electromancer reduction.
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Blue);
        scenario.add_basic_land(P0, ManaColor::Red);
        scenario.add_creature_from_oracle(
            P0,
            "Goblin Electromancer",
            2,
            2,
            "Instant and sorcery spells you cast cost {1} less to cast.",
        );
        let brain_freeze = scenario.add_real_card(P0, "Brain Freeze", Zone::Hand, db);
        let exiled_grapeshot = scenario.add_real_card(P0, "Grapeshot", Zone::Exile, db);
        for index in 0..40 {
            scenario.add_card_to_library_top(P1, &format!("Opp Card {index}"));
        }
        for index in 0..OWN_LIBRARY {
            scenario.add_card_to_library_top(P0, &format!("Own Card {index}"));
        }
        let mut state = scenario.build().state().clone();
        state
            .objects
            .get_mut(&exiled_grapeshot)
            .expect("exiled grapeshot")
            .casting_permissions
            .push(CastingPermission::PlayFromExile {
                graveyard_replacement: None,
                provenance: PlayFromExileProvenance::Impulse,
                mode: CardPlayMode::Play,
                duration: Duration::Permanent,
                granted_to: P0,
                frequency: CastFrequency::Unlimited,
                source_id: None,
                invalidation: None,
                source_name: None,
                exiled_by_ability_controller: None,
                mana_spend_permission: None,
                card_filter: None,
                single_use_group: None,
                single_use: false,
                cast_cost_modifier: None,
                alt_ability_cost: None,
                without_paying_mana_cost: false,
                land_enter_tapped: EtbTapState::Unspecified,
            });
        assert_eq!(
            kind(&verdict(&state, brain_freeze)),
            "storm_mill_storm_follow_up"
        );
    }
}
