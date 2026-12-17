//! Ramp timing policy.
//!
//! Scores ramp spell casts and mana ability activations based on the current
//! turn and hand state. On-curve ramp (turns 1–3) is strongly preferred;
//! late ramp is contextually valued when it enables expensive threats; casting
//! non-ramp over an available ramp spell is penalized. One-shot burst mana
//! (rituals, self-consuming mana abilities) is not ramp: it is valued only when
//! this window's mana needs it.
//!
//! CR 305.2: one land per turn normally; ramp spells effectively extend this
//! limit by accelerating mana availability. CR 605.1a: activated mana abilities
//! resolve immediately — they don't go on the stack. CR 601.2f: cost reductions
//! interact with the total cost after it's locked in.

use engine::game::mana_abilities::is_renewable_mana_ability;
use engine::types::actions::GameAction;
use engine::types::card_type::CoreType;
use engine::types::game_state::GameState;
use engine::types::player::PlayerId;

use super::context::PolicyContext;
use super::registry::{DecisionKind, PolicyId, PolicyReason, PolicyVerdict, TacticalPolicy};
use super::ritual_sink::{assess_ritual_cast, RitualAssessment};
use crate::features::mana_ramp::{
    chain_has_mana_effect, is_hand_exile_mana_ability, is_land_fetch_spell_parts, is_ritual_parts,
};
use crate::features::DeckFeatures;
#[cfg(test)]
use engine::types::game_state::CastPaymentMode;

/// Minimum commitment required to activate this policy at all.
const COMMITMENT_FLOOR: f32 = 0.1;
/// Bonus for casting a ramp spell on curve (turn ≤ 3).
const DELTA_RAMP_ON_CURVE: f64 = 2.5;
/// Bonus for casting ramp when there are unreachable threats in hand.
const DELTA_RAMP_ENABLES_THREAT: f64 = 1.0;
/// Penalty for casting a non-ramp spell while an unplayed ramp spell sits in hand.
const DELTA_DEFER_TO_RAMP: f64 = -1.0;

pub struct RampTimingPolicy;

impl TacticalPolicy for RampTimingPolicy {
    fn id(&self) -> PolicyId {
        PolicyId::RampTiming
    }

    fn decision_kinds(&self) -> &'static [DecisionKind] {
        &[
            DecisionKind::CastSpell,
            DecisionKind::ActivateManaAbility,
            DecisionKind::ActivateAbility,
        ]
    }

    fn activation(
        &self,
        features: &DeckFeatures,
        state: &GameState,
        _player: PlayerId,
    ) -> Option<f32> {
        // CR 305.2: ramp decks need land acceleration most in early turns.
        if features.mana_ramp.commitment < COMMITMENT_FLOOR {
            return None;
        }
        // After turn 4 the mana curve has mostly resolved — ramp guidance
        // becomes less useful and may interfere with threat-based decisions.
        if state.turn_number >= 5 {
            return None;
        }
        Some(features.mana_ramp.commitment)
    }

    fn verdict(&self, ctx: &PolicyContext<'_>) -> PolicyVerdict {
        let shape = ramp_shape_of_action(ctx);
        let turn = ctx.state.turn_number;

        // CR 106.4: one-shot burst mana (a ritual, a self-sacrificing mana
        // artifact, a card exiled from hand) empties at the end of the step or
        // phase, so it develops nothing for later turns. It earns a bonus only
        // when this window's mana actually needs it ([`assess_ritual_cast`]);
        // whether it has anywhere to go at all is `RitualSink`'s veto.
        if shape == RampShape::OneShot {
            if matches!(assess_ritual_cast(ctx), RitualAssessment::Needed(_)) {
                return PolicyVerdict::preference(
                    DELTA_RAMP_ENABLES_THREAT,
                    PolicyReason::new("burst_mana_enables_cast").with_fact("turn", turn as i64),
                );
            }
            return PolicyVerdict::neutral(PolicyReason::new("burst_mana_not_ramp"));
        }
        let action_is_ramp = shape == RampShape::Permanent;

        // CR 605.1a + CR 305.2: ramp on turns ≤ 3 has the strongest payoff —
        // one extra mana source now multiplies over all remaining turns.
        if action_is_ramp && turn <= 3 {
            return PolicyVerdict::Score {
                delta: DELTA_RAMP_ON_CURVE,
                reason: PolicyReason::new("ramp_on_curve").with_fact("turn", turn as i64),
            };
        }

        // Late ramp (turn 4+) is still valuable if there are threats in hand
        // that cost more than current available lands + 1.
        if action_is_ramp && turn >= 4 {
            let land_count = count_ai_lands(ctx.state, ctx.ai_player);
            let has_expensive_threat = hand_has_expensive_spell(ctx, land_count + 1);
            if has_expensive_threat {
                return PolicyVerdict::Score {
                    delta: DELTA_RAMP_ENABLES_THREAT,
                    reason: PolicyReason::new("ramp_enables_threat")
                        .with_fact("turn", turn as i64)
                        .with_fact("land_count", land_count as i64),
                };
            }
        }

        // Casting a non-ramp spell while an unplayed ramp spell is in hand
        // suggests we should have ramped first.
        if !action_is_ramp && hand_has_ramp_spell(ctx) {
            return PolicyVerdict::Score {
                delta: DELTA_DEFER_TO_RAMP,
                reason: PolicyReason::new("defer_to_ramp"),
            };
        }

        PolicyVerdict::Score {
            delta: 0.0,
            reason: PolicyReason::new("ramp_timing_na"),
        }
    }
}

/// What kind of mana acceleration the candidate action is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RampShape {
    /// Not mana acceleration.
    None,
    /// Mana that lasts beyond this turn: a land-fetch spell or a renewable
    /// mana ability.
    Permanent,
    /// Mana for this step or phase only (CR 106.4): a ritual, or a mana ability
    /// that consumes its own source.
    OneShot,
}

/// The [`RampShape`] of the current candidate action — a mana ability
/// activation, land-fetch spell, or ritual. Delegates to the feature module's
/// parts-based classifiers so there is a single structural source of truth
/// across feature detection and runtime policy scoring.
///
/// A mana ability is one-shot when it does not renew
/// (`is_renewable_mana_ability`: a Treasure or another self-sacrificing mana
/// artifact sacrifices itself, CR 701.21) or is activated from the hand by
/// exiling the card ([`is_hand_exile_mana_ability`], CR 113.6m).
///
/// Note: `GameAction::TapLandForMana` is deliberately NOT handled here. It
/// routes to `DecisionKind::ManaPayment` (see `decision_kind.rs`) and
/// `engine::ai_support::candidates` explicitly excludes it from priority
/// candidates, so this policy — which declares `CastSpell`,
/// `ActivateManaAbility`, `ActivateAbility` — never sees it.
fn ramp_shape_of_action(ctx: &PolicyContext<'_>) -> RampShape {
    match &ctx.candidate.action {
        GameAction::ActivateAbility {
            source_id,
            ability_index,
            ..
        } => {
            let Some(ability) = ctx
                .state
                .objects
                .get(source_id)
                .and_then(|obj| obj.abilities.get(*ability_index))
            else {
                return RampShape::None;
            };
            // A dork/rock activation: the ability chain contains Effect::Mana.
            if !chain_has_mana_effect(ability) {
                RampShape::None
            } else if is_hand_exile_mana_ability(ability) || !is_renewable_mana_ability(ability) {
                RampShape::OneShot
            } else {
                RampShape::Permanent
            }
        }
        GameAction::CastSpell { object_id, .. } => {
            let Some(obj) = ctx.state.objects.get(object_id) else {
                return RampShape::None;
            };
            if is_land_fetch_spell_parts(&obj.card_types.core_types, &obj.abilities) {
                RampShape::Permanent
            } else if is_ritual_parts(&obj.card_types.core_types, &obj.abilities) {
                RampShape::OneShot
            } else {
                RampShape::None
            }
        }
        _ => RampShape::None,
    }
}

/// Count lands on the battlefield under the AI player's control. Used to
/// gauge whether expensive threats are reachable without more ramp.
fn count_ai_lands(state: &GameState, player: PlayerId) -> u32 {
    state
        .battlefield
        .iter()
        .filter_map(|id| state.objects.get(id))
        .filter(|obj| {
            obj.controller == player && obj.card_types.core_types.contains(&CoreType::Land)
        })
        .count() as u32
}

/// True if any card in the AI player's hand costs more than `threshold` mana.
/// CR 202.3: a spell's mana cost determines its mana value (CMC). We compare
/// the object's declared mana value against the available-land threshold to
/// approximate "unreachable this turn."
fn hand_has_expensive_spell(ctx: &PolicyContext<'_>, threshold: u32) -> bool {
    let Some(player) = ctx.state.players.get(ctx.ai_player.0 as usize) else {
        return false;
    };
    player.hand.iter().any(|&oid| {
        let Some(obj) = ctx.state.objects.get(&oid) else {
            return false;
        };
        // Skip lands — they have no mana cost to compare.
        if obj.card_types.core_types.contains(&CoreType::Land) {
            return false;
        }
        obj.mana_cost.mana_value() > threshold
    })
}

/// True if the AI player has a land-fetch spell in hand that has not been
/// played yet. Used to penalize playing non-ramp over available ramp. A ritual
/// is not counted: its mana lasts one step or phase (CR 106.4), so casting a
/// real spell first defers nothing.
fn hand_has_ramp_spell(ctx: &PolicyContext<'_>) -> bool {
    let Some(player) = ctx.state.players.get(ctx.ai_player.0 as usize) else {
        return false;
    };
    player.hand.iter().any(|&oid| {
        let Some(obj) = ctx.state.objects.get(&oid) else {
            return false;
        };
        is_land_fetch_spell_parts(&obj.card_types.core_types, &obj.abilities)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AiConfig;
    use crate::context::AiContext;
    use crate::features::{DeckFeatures, ManaRampFeature};
    use crate::session::AiSession;
    use engine::ai_support::{ActionMetadata, AiDecisionContext, CandidateAction, TacticalClass};
    use engine::game::zones::create_object;
    use engine::types::ability::{
        AbilityDefinition, AbilityKind, ControllerRef, Effect, ManaContribution, ManaProduction,
        QuantityExpr, TargetFilter, TypedFilter,
    };
    use engine::types::card_type::{CardType, CoreType};
    use engine::types::game_state::{GameState, WaitingFor};
    use engine::types::identifiers::{CardId, ObjectId};
    use engine::types::player::PlayerId;
    use engine::types::zones::Zone;
    use std::sync::Arc;

    const AI: PlayerId = PlayerId(0);

    fn ramp_features(commitment: f32) -> DeckFeatures {
        DeckFeatures {
            mana_ramp: ManaRampFeature {
                dork_count: 4,
                land_fetch_count: 4,
                commitment,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn context_with_features(features: DeckFeatures) -> (AiContext, AiConfig) {
        let config = AiConfig::default();
        let mut session = AiSession::empty();
        session.features.insert(AI, features);
        let mut context = AiContext::empty(&config.weights);
        context.session = Arc::new(session);
        context.player = AI;
        (context, config)
    }

    fn cast_candidate(object_id: ObjectId, card_id: CardId) -> CandidateAction {
        CandidateAction {
            action: GameAction::CastSpell {
                object_id,
                card_id,
                targets: Vec::new(),

                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Spell),
        }
    }

    fn activate_candidate(source_id: ObjectId, ability_index: usize) -> CandidateAction {
        CandidateAction {
            action: GameAction::ActivateAbility {
                source_id,
                ability_index,
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(AI), TacticalClass::Ability),
        }
    }

    fn decision() -> AiDecisionContext {
        AiDecisionContext {
            waiting_for: WaitingFor::Priority { player: AI },
            candidates: Vec::new(),
        }
    }

    fn make_mana_ability() -> AbilityDefinition {
        let mut ability = AbilityDefinition::new(
            AbilityKind::Activated,
            Effect::Mana {
                produced: ManaProduction::Fixed {
                    colors: Vec::new(),
                    contribution: ManaContribution::Base,
                },
                restrictions: Vec::new(),
                grants: Vec::new(),
                expiry: None,
                target: None,
            },
        );
        ability.cost = Some(engine::types::ability::AbilityCost::Tap);
        ability
    }

    fn make_fetch_spell_ability() -> AbilityDefinition {
        let mut ability = AbilityDefinition::new(
            AbilityKind::Spell,
            Effect::SearchLibrary {
                filter: TargetFilter::Typed(TypedFilter::land()),
                count: QuantityExpr::Fixed { value: 1 },
                reveal: false,
                target_player: None,
                selection_constraint: engine::types::ability::SearchSelectionConstraint::None,
                split: None,
                source_zones: vec![engine::types::zones::Zone::Library],
            },
        );
        ability.sub_ability = Some(Box::new(AbilityDefinition::new(
            AbilityKind::Spell,
            Effect::ChangeZone {
                actor: engine::types::ability::LibraryInstructionActor::Controller,
                library_shuffle: Default::default(),
                origin: Some(Zone::Library),
                destination: Zone::Battlefield,
                target: TargetFilter::Typed(TypedFilter::land()),
                owner_library: false,
                enter_transformed: false,
                enters_under: Some(ControllerRef::You),
                enter_tapped: engine::types::zones::EtbTapState::Tapped,
                enters_attacking: false,
                up_to: false,
                enter_with_counters: vec![],
                conditional_enter_with_counters: vec![],
                face_down_profile: None,
                enters_modified_if: None,
            },
        )));
        ability
    }

    #[test]
    fn activation_opts_out_below_floor() {
        let features = ramp_features(0.0);
        let state = GameState::new_two_player(42);
        assert!(RampTimingPolicy.activation(&features, &state, AI).is_none());
    }

    #[test]
    fn activation_opts_out_past_turn_four() {
        let features = ramp_features(0.8);
        let mut state = GameState::new_two_player(42);
        state.turn_number = 5;
        assert!(RampTimingPolicy.activation(&features, &state, AI).is_none());
    }

    #[test]
    fn ramp_on_curve_bonus_for_turn_two_fetch() {
        let mut state = GameState::new_two_player(42);
        state.turn_number = 2;

        // Add a fetch-shaped spell to hand.
        let card_id = CardId(10);
        let spell_id = create_object(
            &mut state,
            card_id,
            AI,
            "Rampant Growth".to_string(),
            Zone::Hand,
        );
        let obj = state.objects.get_mut(&spell_id).unwrap();
        obj.card_types = CardType {
            supertypes: Vec::new(),
            core_types: vec![CoreType::Sorcery],
            subtypes: Vec::new(),
        };
        Arc::make_mut(&mut obj.abilities).push(make_fetch_spell_ability());

        let candidate = cast_candidate(spell_id, card_id);
        let decision = decision();
        let (context, config) = context_with_features(ramp_features(0.5));
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: AI,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };

        let verdict = RampTimingPolicy.verdict(&ctx);
        match verdict {
            PolicyVerdict::Score { delta, reason } => {
                assert_eq!(reason.kind, "ramp_on_curve");
                assert!(delta > 0.0, "expected positive delta for on-curve ramp");
            }
            PolicyVerdict::Reject { .. } => panic!("unexpected Reject"),
        }
    }

    #[test]
    fn penalty_for_non_ramp_cast_with_ramp_in_hand() {
        let mut state = GameState::new_two_player(42);
        state.turn_number = 2;

        // Add a fetch-shaped spell to hand (the unplayed ramp).
        let ramp_id = create_object(
            &mut state,
            CardId(20),
            AI,
            "Cultivate".to_string(),
            Zone::Hand,
        );
        let ramp_obj = state.objects.get_mut(&ramp_id).unwrap();
        ramp_obj.card_types = CardType {
            supertypes: Vec::new(),
            core_types: vec![CoreType::Sorcery],
            subtypes: Vec::new(),
        };
        Arc::make_mut(&mut ramp_obj.abilities).push(make_fetch_spell_ability());

        // The candidate action: cast a non-ramp creature spell.
        let creature_id = create_object(&mut state, CardId(21), AI, "Bear".to_string(), Zone::Hand);
        let creature_obj = state.objects.get_mut(&creature_id).unwrap();
        creature_obj.card_types = CardType {
            supertypes: Vec::new(),
            core_types: vec![CoreType::Creature],
            subtypes: Vec::new(),
        };

        let candidate = cast_candidate(creature_id, CardId(21));
        let decision = decision();
        let (context, config) = context_with_features(ramp_features(0.5));
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: AI,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };

        let verdict = RampTimingPolicy.verdict(&ctx);
        match verdict {
            PolicyVerdict::Score { delta, reason } => {
                assert_eq!(reason.kind, "defer_to_ramp");
                assert!(delta < 0.0, "expected negative delta");
            }
            PolicyVerdict::Reject { .. } => panic!("unexpected Reject"),
        }
    }

    #[test]
    fn no_penalty_for_irrelevant_spell_with_no_ramp_in_hand() {
        let mut state = GameState::new_two_player(42);
        state.turn_number = 2;

        let creature_id =
            create_object(&mut state, CardId(30), AI, "Filler".to_string(), Zone::Hand);
        let creature_obj = state.objects.get_mut(&creature_id).unwrap();
        creature_obj.card_types = CardType {
            supertypes: Vec::new(),
            core_types: vec![CoreType::Creature],
            subtypes: Vec::new(),
        };

        let candidate = cast_candidate(creature_id, CardId(30));
        let decision = decision();
        let (context, config) = context_with_features(ramp_features(0.5));
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: AI,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };

        let verdict = RampTimingPolicy.verdict(&ctx);
        match verdict {
            PolicyVerdict::Score { delta, reason } => {
                assert_eq!(reason.kind, "ramp_timing_na");
                assert_eq!(delta, 0.0);
            }
            PolicyVerdict::Reject { .. } => panic!("unexpected Reject"),
        }
    }

    #[test]
    fn mana_ability_activation_yields_ramp_on_curve() {
        let mut state = GameState::new_two_player(42);
        state.turn_number = 2;

        let source_id = create_object(
            &mut state,
            CardId(40),
            AI,
            "Llanowar Elves".to_string(),
            Zone::Battlefield,
        );
        let obj = state.objects.get_mut(&source_id).unwrap();
        obj.card_types = CardType {
            supertypes: Vec::new(),
            core_types: vec![CoreType::Creature],
            subtypes: Vec::new(),
        };
        Arc::make_mut(&mut obj.abilities).push(make_mana_ability());

        let candidate = activate_candidate(source_id, 0);
        let decision = decision();
        let (context, config) = context_with_features(ramp_features(0.5));
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: AI,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        };

        let verdict = RampTimingPolicy.verdict(&ctx);
        match verdict {
            PolicyVerdict::Score { delta, reason } => {
                assert_eq!(reason.kind, "ramp_on_curve");
                assert!(delta > 0.0);
            }
            PolicyVerdict::Reject { .. } => panic!("unexpected Reject"),
        }
    }

    fn verdict_of(state: &GameState, candidate: &CandidateAction) -> PolicyVerdict {
        let decision = decision();
        let (context, config) = context_with_features(ramp_features(0.5));
        RampTimingPolicy.verdict(&PolicyContext {
            state,
            decision: &decision,
            candidate,
            ai_player: AI,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        })
    }

    fn assert_score(verdict: PolicyVerdict, kind: &str, expected: f64) {
        match verdict {
            PolicyVerdict::Score { delta, reason } => {
                assert_eq!(reason.kind, kind);
                assert_eq!(delta, expected);
            }
            PolicyVerdict::Reject { .. } => panic!("unexpected Reject"),
        }
    }

    /// A `{B}` instant adding {B}{B}{B} in hand, on turn 2 of the AI's own
    /// precombat main with one untapped land.
    fn ritual_turn_two() -> (GameState, ObjectId) {
        let mut state = GameState::new_two_player(42);
        state.turn_number = 2;
        state.active_player = AI;
        state.phase = engine::types::phase::Phase::PreCombatMain;
        let land = create_object(
            &mut state,
            CardId(9),
            AI,
            "Swamp".to_string(),
            Zone::Battlefield,
        );
        state
            .objects
            .get_mut(&land)
            .unwrap()
            .card_types
            .core_types
            .push(CoreType::Land);
        let ritual = create_object(&mut state, CardId(10), AI, "Ritual".to_string(), Zone::Hand);
        let obj = state.objects.get_mut(&ritual).unwrap();
        obj.card_types.core_types.push(CoreType::Instant);
        obj.mana_cost = engine::types::mana::ManaCost::generic(1);
        Arc::make_mut(&mut obj.abilities).push(AbilityDefinition::new(
            AbilityKind::Spell,
            Effect::Mana {
                produced: ManaProduction::Fixed {
                    colors: vec![engine::types::mana::ManaColor::Black; 3],
                    contribution: ManaContribution::Base,
                },
                restrictions: Vec::new(),
                grants: Vec::new(),
                expiry: None,
                target: None,
            },
        ));
        (state, ritual)
    }

    fn creature_in_hand(state: &mut GameState, card_id: CardId, mana_value: u32) -> ObjectId {
        let id = create_object(state, card_id, AI, "Threat".to_string(), Zone::Hand);
        let obj = state.objects.get_mut(&id).unwrap();
        obj.card_types.core_types.push(CoreType::Creature);
        obj.mana_cost = engine::types::mana::ManaCost::generic(mana_value);
        id
    }

    /// CR 106.4: a ritual on curve with nothing to spend on develops nothing,
    /// so it takes no on-curve ramp bonus.
    #[test]
    fn ritual_on_curve_is_not_permanent_ramp() {
        let (state, ritual) = ritual_turn_two();
        assert_score(
            verdict_of(&state, &cast_candidate(ritual, CardId(10))),
            "burst_mana_not_ramp",
            0.0,
        );
    }

    /// The ritual reaches a three-drop one land cannot: the burst is worth it.
    #[test]
    fn ritual_enabling_an_unaffordable_cast_is_valued() {
        let (mut state, ritual) = ritual_turn_two();
        creature_in_hand(&mut state, CardId(11), 3);
        assert_score(
            verdict_of(&state, &cast_candidate(ritual, CardId(10))),
            "burst_mana_enables_cast",
            DELTA_RAMP_ENABLES_THREAT,
        );
    }

    /// A ritual in hand is not ramp the AI should have played first: a real
    /// spell cast now defers nothing.
    #[test]
    fn ritual_in_hand_does_not_penalise_a_real_spell() {
        let (mut state, _ritual) = ritual_turn_two();
        let threat = creature_in_hand(&mut state, CardId(11), 1);
        assert_score(
            verdict_of(&state, &cast_candidate(threat, CardId(11))),
            "ramp_timing_na",
            0.0,
        );
    }

    /// "Exile this card from your hand: Add {R}." is one mana, once (CR 113.6m)
    /// — never on-curve ramp.
    #[test]
    fn hand_exile_mana_activation_is_one_shot() {
        let mut state = GameState::new_two_player(42);
        state.turn_number = 2;
        let guide = create_object(&mut state, CardId(40), AI, "Guide".to_string(), Zone::Hand);
        let obj = state.objects.get_mut(&guide).unwrap();
        obj.card_types.core_types.push(CoreType::Creature);
        let mut ability = make_mana_ability();
        ability.cost = Some(engine::types::ability::AbilityCost::Exile {
            count: 1,
            zone: Some(Zone::Hand),
            filter: Some(TargetFilter::SelfRef),
        });
        ability.activation_zone = Some(Zone::Hand);
        Arc::make_mut(&mut obj.abilities).push(ability);
        assert_score(
            verdict_of(&state, &activate_candidate(guide, 0)),
            "burst_mana_not_ramp",
            0.0,
        );
    }
}
