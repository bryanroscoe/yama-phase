use engine::types::actions::GameAction;
use engine::types::card_type::CoreType;
use engine::types::game_state::GameState;
use engine::types::identifiers::ObjectId;
use engine::types::player::PlayerId;

use super::activation::arch_times_turn;
use super::context::PolicyContext;
use super::registry::{DecisionKind, PolicyId, PolicyReason, PolicyVerdict, TacticalPolicy};
use super::ritual_sink::{too_large_to_scan_per_offer, ProbeBudget, MAX_SINK_SCAN_OBJECTS};
use super::strategy_helpers::{best_proactive_cast_score, board_presence_score, is_own_main_phase};
use crate::deck_profile::DeckArchetype;
use crate::features::mana_ramp::is_vanilla_hand_exile_burst_mana;
use crate::features::DeckFeatures;

/// Penalty for hard-casting a card whose only text is "exile this card from
/// your hand: add one mana" as a body, while the seat has a use for that mana.
const HARDCAST_BURST_MANA_PENALTY: f64 = 1.0;

pub struct BoardDevelopmentPolicy;

impl BoardDevelopmentPolicy {
    fn archetype_scale(archetype: DeckArchetype) -> f64 {
        match archetype {
            DeckArchetype::Aggro => 1.0,
            DeckArchetype::Control => 1.0,
            DeckArchetype::Midrange => 1.0,
            DeckArchetype::Ramp => 1.4,
            DeckArchetype::Combo => 0.8,
        }
    }

    /// Inherent helper preserved for direct test invocation; mirrors the
    /// scalar produced by the trait's `verdict` (without registry-level
    /// activation scaling).
    pub fn score(&self, ctx: &PolicyContext<'_>) -> f64 {
        if !is_own_main_phase(ctx) {
            return 0.0;
        }

        match &ctx.candidate.action {
            GameAction::CastSpell { .. } => score_cast(ctx),
            GameAction::PassPriority => {
                let best_proactive = best_proactive_cast_score(ctx);
                if best_proactive >= 0.26 {
                    -0.4
                } else {
                    0.0
                }
            }
            _ => 0.0,
        }
    }
}

impl TacticalPolicy for BoardDevelopmentPolicy {
    fn id(&self) -> PolicyId {
        PolicyId::BoardDevelopment
    }

    fn decision_kinds(&self) -> &'static [DecisionKind] {
        &[
            DecisionKind::CastSpell,
            DecisionKind::ActivateAbility,
            DecisionKind::PlayLand,
        ]
    }

    fn activation(
        &self,
        features: &DeckFeatures,
        state: &GameState,
        _player: PlayerId,
    ) -> Option<f32> {
        arch_times_turn(features, state, Self::archetype_scale)
    }

    fn verdict(&self, ctx: &PolicyContext<'_>) -> PolicyVerdict {
        let delta = self.score(ctx);
        PolicyVerdict::Score {
            delta,
            reason: PolicyReason::new("board_development_score"),
        }
    }
}

fn score_cast(ctx: &PolicyContext<'_>) -> f64 {
    let Some(facts) = ctx.cast_facts() else {
        return 0.0;
    };
    let object = facts.object;

    if is_vanilla_hand_exile_burst_mana(object) && hand_has_burst_mana_use(ctx, object.id) {
        return -HARDCAST_BURST_MANA_PENALTY;
    }

    if object.card_types.core_types.iter().all(|core_type| {
        !matches!(
            core_type,
            CoreType::Artifact
                | CoreType::Battle
                | CoreType::Creature
                | CoreType::Enchantment
                | CoreType::Planeswalker
        )
    }) {
        return 0.0;
    }

    let mana_scale = (facts.mana_value as f64 / 8.0).min(0.18);
    let presence = board_presence_score(object);
    let etb_discount = if facts.immediate_etb_triggers.is_empty() {
        0.0
    } else {
        0.04
    };

    0.12 + mana_scale + presence + etb_discount
}

/// Whether the seat has something the free mana of a hand-exile burst-mana
/// card ([`is_vanilla_hand_exile_burst_mana`]) could later pay for: a combo it
/// is putting together, or another nonland spell in hand. CR 113.6m: that mana
/// ability works only while the card is in hand, so hard-casting the card
/// trades an instant-speed mana for a body that costs more than it is worth.
/// A state or decision too large to scan ([`too_large_to_scan_per_offer`]),
/// or a use not found within [`MAX_SINK_SCAN_OBJECTS`] hand cards or the
/// verdict's time, leaves the cast unpenalised.
fn hand_has_burst_mana_use(ctx: &PolicyContext<'_>, burst_card: ObjectId) -> bool {
    if !ctx.context.pursuit.is_empty() {
        return true;
    }
    if too_large_to_scan_per_offer(ctx) {
        return false;
    }
    let Some(player) = ctx.state.players.get(ctx.ai_player.0 as usize) else {
        return false;
    };
    let scans = ProbeBudget::new(MAX_SINK_SCAN_OBJECTS as u32);
    for id in player.hand.iter() {
        if !scans.take(ctx) {
            return false;
        }
        let is_use = *id != burst_card
            && ctx.state.objects.get(id).is_some_and(|card| {
                !card.card_types.core_types.contains(&CoreType::Land)
                    && !is_vanilla_hand_exile_burst_mana(card)
            });
        if is_use {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AiConfig;
    use crate::context::AiContext;
    use engine::ai_support::{ActionMetadata, AiDecisionContext, CandidateAction, TacticalClass};
    use engine::game::scenario::{GameScenario, P0};
    use engine::types::game_state::{CastPaymentMode, WaitingFor};
    use engine::types::mana::{ManaColor, ManaCost, ManaCostShard};
    use engine::types::phase::Phase;

    const GUIDE_ORACLE: &str = "Exile this card from your hand: Add {R}.";

    /// The AI's precombat main with three Mountains and a spirit-guide-shaped
    /// 2/2 for {2}{R} in hand, plus optionally another spell.
    fn guide_board(other_spell: bool) -> (engine::types::game_state::GameState, ObjectId) {
        guide_board_after(0, other_spell)
    }

    /// [`guide_board`] with `lands_in_hand` lands in hand between the guide
    /// and the other spell.
    fn guide_board_after(
        lands_in_hand: usize,
        other_spell: bool,
    ) -> (engine::types::game_state::GameState, ObjectId) {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..3 {
            scenario.add_basic_land(P0, ManaColor::Red);
        }
        let guide = scenario
            .add_creature_to_hand_from_oracle(P0, "Guide", 2, 2, GUIDE_ORACLE)
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Red],
                generic: 2,
            })
            .id();
        for _ in 0..lands_in_hand {
            scenario.add_land_to_hand(P0, "Mountain");
        }
        if other_spell {
            scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Bolt",
                    true,
                    "Lightning Bolt deals 3 damage to any target.",
                )
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Red],
                    generic: 0,
                });
        }
        (scenario.build().state().clone(), guide)
    }

    fn cast_score(state: &engine::types::game_state::GameState, spell: ObjectId) -> f64 {
        let config = AiConfig::default();
        cast_score_in(state, spell, 0, &AiContext::empty(&config.weights))
    }

    /// [`cast_score`] in a decision of `offers` copies of the cast, with
    /// `context`.
    fn cast_score_in(
        state: &engine::types::game_state::GameState,
        spell: ObjectId,
        offers: usize,
        context: &AiContext,
    ) -> f64 {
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
            candidates: vec![candidate.clone(); offers],
        };
        let config = AiConfig::default();
        BoardDevelopmentPolicy.score(&PolicyContext {
            state,
            decision: &decision,
            candidate: &candidate,
            ai_player: P0,
            config: &config,
            context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        })
    }

    #[test]
    fn spirit_guide_shape_is_recognised_from_its_parsed_text() {
        let (state, guide) = guide_board(false);
        assert!(is_vanilla_hand_exile_burst_mana(&state.objects[&guide]));
    }

    /// Hard-casting the guide as a 2/2 while another spell could use its free
    /// mana is penalised; with nothing else in hand it is ordinary development.
    #[test]
    fn hard_casting_a_burst_mana_creature_with_a_use_for_its_mana_is_penalised() {
        let (state, guide) = guide_board(true);
        assert_eq!(cast_score(&state, guide), -HARDCAST_BURST_MANA_PENALTY);
        let (state, guide) = guide_board(false);
        assert!(cast_score(&state, guide) > 0.0);
    }

    /// The hand scan is bounded: a decision with more offers than a per-offer
    /// scan weighs, a verdict out of time, or a use past the hand-scan cap
    /// stands the penalty down instead of scanning on.
    #[test]
    fn a_crowded_or_late_hand_scan_stands_the_burst_mana_penalty_down() {
        let config = AiConfig::default();
        let context = AiContext::empty(&config.weights);
        let (state, guide) = guide_board(true);
        assert_eq!(
            cast_score_in(&state, guide, 256, &context),
            -HARDCAST_BURST_MANA_PENALTY
        );
        assert!(cast_score_in(&state, guide, 257, &context) > 0.0);
        let mut late = AiContext::empty(&config.weights);
        late.deadline = engine::util::Deadline::after(0);
        assert!(cast_score_in(&state, guide, 0, &late) > 0.0);

        // The guide plus 126 lands leaves the spell the 128th hand card; one
        // more land puts it past the cap.
        let (state, guide) = guide_board_after(126, true);
        assert_eq!(cast_score(&state, guide), -HARDCAST_BURST_MANA_PENALTY);
        let (state, guide) = guide_board_after(127, true);
        assert!(cast_score(&state, guide) > 0.0);
    }
}
