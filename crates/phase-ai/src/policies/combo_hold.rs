//! Hold a combo's payoff until the rest of the combo is in place.
//!
//! A seat that rehearsed a combo and won with it ([`crate::combo::plan`]) is
//! putting it together. Its payoff (Walking Ballista behind a mana loop) and
//! the combo's own cards its winning line casts score well alone: Ballista for
//! X=1 is a fine creature. Cast that way it is gone when the line could be
//! played, and the loop has nothing to spend its mana on. This policy rejects
//! such a cast while the seat is putting the combo together, and once it holds
//! it: the certified line casts them itself, before any policy is asked. Once
//! a missing card can no longer be found (it was exiled, or the library ran out
//! of it), the combo is not pursued and the cards are free again.
//!
//! A rejection, not a score: at an ordinary root decision the search weighs a
//! policy score at a tenth of the position it leads to, and a small creature
//! on the board outweighs any score in the strong band there.

use engine::types::game_state::GameState;
use engine::types::player::PlayerId;

use crate::features::DeckFeatures;

use super::context::PolicyContext;
use super::registry::{DecisionKind, PolicyId, PolicyReason, PolicyVerdict, TacticalPolicy};

pub struct ComboHoldPolicy;

impl TacticalPolicy for ComboHoldPolicy {
    fn id(&self) -> PolicyId {
        PolicyId::ComboHold
    }

    fn decision_kinds(&self) -> &'static [DecisionKind] {
        &[DecisionKind::CastSpell]
    }

    fn activation(
        &self,
        _features: &DeckFeatures,
        _state: &GameState,
        _player: PlayerId,
    ) -> Option<f32> {
        // Whether there is a combo to hold for is the session's to say, in
        // `verdict`; a seat with none gets a neutral verdict there.
        // activation-constant: a rejection carries no weight to scale.
        Some(1.0)
    }

    fn verdict(&self, ctx: &PolicyContext<'_>) -> PolicyVerdict {
        // Every way of casting a card, not only from hand.
        let Some(object) = crate::cast_facts::cast_object_for_action(
            ctx.state,
            &ctx.candidate.action,
            ctx.ai_player,
        ) else {
            return PolicyVerdict::neutral(PolicyReason::new("combo_hold_not_a_cast"));
        };
        if ctx
            .context
            .pursuit
            .holds(ctx.state, ctx.ai_player, &object.name)
        {
            PolicyVerdict::reject(PolicyReason::new("combo_card_held"))
        } else {
            PolicyVerdict::neutral(PolicyReason::new("combo_hold_nothing_held"))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use engine::ai_support::{ActionMetadata, AiDecisionContext, CandidateAction, TacticalClass};
    use engine::game::zones::create_object;
    use engine::types::actions::GameAction;
    use engine::types::card_type::CoreType;
    use engine::types::game_state::{CastPaymentMode, WaitingFor};
    use engine::types::identifiers::CardId;
    use engine::types::zones::Zone;

    use super::*;
    use crate::combo::{CatalogCombo, Rehearsal};
    use crate::config::AiConfig;
    use crate::planner::PlannerServices;
    use crate::policies::context::SearchDepth;
    use crate::policies::registry::PolicyRegistry;
    use crate::search::build_ai_context_with_session;
    use crate::session::AiSession;

    const P0: PlayerId = PlayerId(0);
    const P1: PlayerId = PlayerId(1);

    /// What P1 rehearsed is P1's own analysis of its hidden cards: P0 does not
    /// know it (CR 401.2, CR 402.3: P1's library and hand are hidden from P0).
    /// So when P0's search scores P1's reply at an opponent node, P1's
    /// rehearsal must not reach that score: the same P1 cast scores the same
    /// with or without it. P1 deciding for itself still holds the card.
    #[test]
    fn an_opponents_rehearsal_does_not_reach_the_deciding_seats_search() {
        let mut state = GameState::new_two_player(42);
        create_object(
            &mut state,
            CardId(1),
            P1,
            "Engine".to_string(),
            Zone::Battlefield,
        );
        let payoff = create_object(&mut state, CardId(2), P1, "Payoff".to_string(), Zone::Hand);
        state
            .objects
            .get_mut(&payoff)
            .unwrap()
            .card_types
            .core_types
            .push(CoreType::Creature);
        // CR 401.1: P1 knows its deck list, without which it pursues nothing.
        crate::test_support::register_deck_lists(&mut state, None);
        state.active_player = P1;
        state.priority_player = P1;
        state.waiting_for = WaitingFor::Priority { player: P1 };
        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id: payoff,
                card_id: CardId(2),
                targets: Vec::new(),
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(P1), TacticalClass::Spell),
        };
        let decision = AiDecisionContext {
            waiting_for: state.waiting_for.clone(),
            candidates: vec![candidate.clone()],
        };
        let config = AiConfig::default();
        let policies = PolicyRegistry::default();
        let combo = CatalogCombo {
            id: "c".to_string(),
            cards: vec!["Engine".to_string(), "Payoff".to_string()],
        };
        // Both sessions give P1 the same catalog; only what P1's rehearsal
        // showed differs.
        let session = |outcome: Rehearsal| {
            Arc::new(
                AiSession::from_game(&state)
                    .with_combos(P1, vec![combo.clone()])
                    .with_rehearsals(P1, [("c".to_string(), outcome)]),
            )
        };
        let unknown = session(Rehearsal::NoWin);
        let rehearsed = session(Rehearsal::Wins {
            with: Vec::new(),
            cast: vec!["Payoff".to_string()],
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        });
        // P1's reply as `decider`'s search scores it.
        let score = |decider: PlayerId, session: Arc<AiSession>| {
            let context = build_ai_context_with_session(&state, decider, &config, session);
            PlannerServices::new(decider, &config, &policies, context).tactical_score(
                &state,
                &decision,
                &candidate,
                P1,
                SearchDepth::Lookahead,
            )
        };

        assert_eq!(
            score(P0, Arc::clone(&rehearsed)),
            score(P0, unknown),
            "P1's rehearsal changed how P0's search scores P1's cast"
        );
        // Control: deciding for itself, P1 holds the card its line casts.
        let context = build_ai_context_with_session(&state, P1, &config, rehearsed);
        let ctx = PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: P1,
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: SearchDepth::Root,
        };
        assert!(matches!(
            ComboHoldPolicy.verdict(&ctx),
            PolicyVerdict::Reject { .. }
        ));
    }
}
