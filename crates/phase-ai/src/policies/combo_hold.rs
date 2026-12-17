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
//! The same holds for a combo card already on the battlefield whose ability
//! costs the card itself (Lotus Petal's "{T}, Sacrifice this artifact"): the
//! policy rejects activating it, whether to pay for a spell or to float mana,
//! and finishing a payment the engine would make with it, unless the spell
//! being paid for is itself one of the combo's cards or the seat is under
//! lethal threat. With every way to finish a payment rejected, the seat
//! withdraws the spell (`search::withdrawal_from_rejected_payment`).
//!
//! A rejection, not a score: at an ordinary root decision the search weighs a
//! policy score at a tenth of the position it leads to, and a small creature
//! on the board outweighs any score in the strong band there.

use engine::types::ability::{AbilityCost, TargetFilter};
use engine::types::actions::GameAction;
use engine::types::game_state::{GameState, WaitingFor};
use engine::types::identifiers::ObjectId;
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
        &[
            DecisionKind::CastSpell,
            DecisionKind::ManaPayment,
            DecisionKind::ActivateAbility,
            DecisionKind::ActivateManaAbility,
        ]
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
        if spends_combo_permanent(ctx) {
            return PolicyVerdict::reject(PolicyReason::new("combo_card_kept_on_battlefield"));
        }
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

/// The permanent `action` activates an ability of when that ability's cost
/// sacrifices (CR 701.21a) or exiles (CR 406.2) the permanent itself.
fn source_given_up_by(state: &GameState, action: &GameAction) -> Option<ObjectId> {
    let (source, index) = match action {
        GameAction::ActivateAbility {
            source_id,
            ability_index,
            ..
        } => (*source_id, *ability_index),
        GameAction::TapLandForMana { selection } | GameAction::ActivateManaSource { selection } => {
            (selection.source.object_id, selection.ability_index?)
        }
        _ => return None,
    };
    let cost = state
        .objects
        .get(&source)?
        .abilities
        .get(index)?
        .cost
        .as_ref()?;
    cost_gives_up_source(cost).then_some(source)
}

fn cost_gives_up_source(cost: &AbilityCost) -> bool {
    match cost {
        AbilityCost::Sacrifice(sacrifice) => sacrifice.target == TargetFilter::SelfRef,
        AbilityCost::Exile { filter, .. } => filter.as_ref() == Some(&TargetFilter::SelfRef),
        AbilityCost::Composite { costs } => costs.iter().any(cost_gives_up_source),
        _ => false,
    }
}

/// Whether the candidate gives up a permanent of a combo the deciding seat is
/// putting together for that permanent's own mana: it activates an ability
/// whose cost sacrifices or exiles its source (`source_given_up_by`), or, at a
/// mana payment, the engine's payment it makes spends such a permanent. Not
/// while the spell being paid for is itself a card of that combo, nor while
/// the seat is under lethal threat. The certified line plays its own cards
/// before any policy is asked.
fn spends_combo_permanent(ctx: &PolicyContext<'_>) -> bool {
    let (state, action) = (ctx.state, &ctx.candidate.action);
    let pursuit = &ctx.context.pursuit;
    if pursuit.is_empty() {
        return false;
    }
    let source = source_given_up_by(state, action);
    let at_payment = matches!(state.waiting_for, WaitingFor::ManaPayment { .. })
        && !matches!(action, GameAction::CancelCast);
    // At a payment, only a permanent of the seat's whose own ability gives it
    // up can be spent; a seat with none needs no roles and no simulation.
    let spendable: Vec<ObjectId> = if source.is_none() && at_payment {
        state
            .battlefield
            .iter()
            .filter_map(|id| state.objects.get(id))
            .filter(|object| {
                object.controller == ctx.ai_player
                    && object
                        .abilities
                        .iter()
                        .any(|ability| ability.cost.as_ref().is_some_and(cost_gives_up_source))
            })
            .map(|object| object.id)
            .collect()
    } else {
        Vec::new()
    };
    if source.is_none() && spendable.is_empty() {
        return false;
    }
    let Some(roles) = pursuit.roles(state) else {
        return false;
    };
    let given_up = match source {
        Some(source) => roles.of(source).is_some(),
        None => {
            let protected: Vec<ObjectId> = spendable
                .into_iter()
                .filter(|&id| roles.of(id).is_some())
                .collect();
            !protected.is_empty() && {
                let mut paid = state.clone();
                engine::game::engine::apply_as_current_for_simulation(&mut paid, action.clone())
                    .is_ok_and(|_| protected.iter().any(|id| !paid.battlefield.contains(id)))
            }
        }
    };
    if !given_up {
        return false;
    }
    let paying_for_combo_card = state.pending_cast.as_deref().is_some_and(|pending| {
        roles.of(pending.object_id).is_some()
            || state
                .objects
                .get(&pending.object_id)
                .is_some_and(|spell| pursuit.holds(state, ctx.ai_player, &spell.name))
    });
    !paying_for_combo_card && !crate::tactical_gate::under_lethal_threat(state, ctx.ai_player)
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

    /// P0 in its first main phase with Lotus Petal and an Island out, Grizzly
    /// Bears and Brain Freeze in hand and Underworld Breach in its library;
    /// P1 has Grizzly Bears of its own. Returns the state and P0's cards in
    /// that order.
    fn petal_table(p0_life: i32) -> (GameState, Vec<engine::types::identifiers::ObjectId>) {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        scenario.with_life(P0, p0_life);
        scenario.with_library_top(P0, &["Underworld Breach"]);
        scenario.with_library_top(P1, &["Wastes"; 10]);
        let ids = [
            ("Lotus Petal", Zone::Battlefield),
            ("Island", Zone::Battlefield),
            ("Grizzly Bears", Zone::Hand),
            ("Brain Freeze", Zone::Hand),
        ]
        .into_iter()
        .map(|(name, zone)| scenario.add_real_card(P0, name, zone, db))
        .collect();
        scenario.add_real_card(P1, "Grizzly Bears", Zone::Battlefield, db);
        let mut runner = scenario.build();
        let state = runner.state_mut();
        state.active_player = P0;
        state.priority_player = P0;
        state.waiting_for = WaitingFor::Priority { player: P0 };
        crate::test_support::register_deck_lists(state, Some(db));
        (runner.state().clone(), ids)
    }

    /// A session in which P0 rehearsed a win with Lotus Petal, Brain Freeze
    /// and Underworld Breach.
    fn breach_session(state: &GameState) -> Arc<AiSession> {
        let pieces = ["Lotus Petal", "Brain Freeze", "Underworld Breach"];
        let combo = CatalogCombo {
            id: "breach".to_string(),
            cards: pieces.iter().map(|piece| piece.to_string()).collect(),
        };
        let wins = Rehearsal::Wins {
            with: Vec::new(),
            cast: vec!["Brain Freeze".to_string()],
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        };
        Arc::new(
            AiSession::from_game(state)
                .with_combos(P0, vec![combo])
                .with_rehearsals(P0, [("breach".to_string(), wins)]),
        )
    }

    /// The verdict on each of `candidates` at `state`, for P0 with `session`.
    fn verdicts(
        state: &GameState,
        candidates: Vec<CandidateAction>,
        session: Arc<AiSession>,
    ) -> Vec<PolicyVerdict> {
        let config = AiConfig::default();
        let context = build_ai_context_with_session(state, P0, &config, session);
        let decision = engine::ai_support::build_decision_context(state);
        candidates
            .iter()
            .map(|candidate| {
                ComboHoldPolicy.verdict(&PolicyContext {
                    state,
                    decision: &decision,
                    candidate,
                    ai_player: P0,
                    config: &config,
                    context: &context,
                    cast_facts: None,
                    search_depth: SearchDepth::Root,
                })
            })
            .collect()
    }

    /// The verdict on each engine-issued action at `state` that uses Lotus
    /// Petal (`petal`), for P0 with `session`.
    fn petal_verdicts(
        state: &GameState,
        petal: engine::types::identifiers::ObjectId,
        session: Arc<AiSession>,
    ) -> Vec<PolicyVerdict> {
        let petal_actions: Vec<_> = engine::ai_support::build_decision_context(state)
            .candidates
            .into_iter()
            .filter(|candidate| source_given_up_by(state, &candidate.action) == Some(petal))
            .collect();
        assert!(!petal_actions.is_empty(), "reach: Lotus Petal is issued");
        verdicts(state, petal_actions, session)
    }

    fn cast_manually(state: &mut GameState, card: engine::types::identifiers::ObjectId) {
        let action = GameAction::CastSpell {
            object_id: card,
            card_id: state.objects[&card].card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Manual,
        };
        engine::game::engine::apply_as_current_for_simulation(state, action).unwrap();
        // CR 601.2c: Brain Freeze targets a player; take the first one offered.
        while matches!(state.waiting_for, WaitingFor::TargetSelection { .. }) {
            let target = engine::ai_support::candidate_actions(state)
                .into_iter()
                .map(|candidate| candidate.action)
                .find(|action| !matches!(action, GameAction::CancelCast))
                .expect("a target is offered");
            engine::game::engine::apply_as_current_for_simulation(state, target).unwrap();
        }
        assert!(
            matches!(state.waiting_for, WaitingFor::ManaPayment { .. }),
            "reach: a mana payment, not {:?}",
            state.waiting_for
        );
    }

    /// CR 701.21a: Lotus Petal sacrifices itself to make its mana. While P0 is
    /// putting together a combo Petal is a card of, it keeps Petal: neither
    /// floated at priority nor spent on Grizzly Bears. Paying for Brain Freeze,
    /// a card of the same combo, it may spend Petal.
    #[test]
    fn a_combo_card_that_sacrifices_itself_is_kept_for_the_combo() {
        let rejected = |verdicts: Vec<PolicyVerdict>| {
            verdicts
                .iter()
                .all(|verdict| matches!(verdict, PolicyVerdict::Reject { .. }))
        };
        let (state, ids) = petal_table(20);
        let petal = ids[0];
        // CR 605.3a: floating Petal's mana at priority.
        let float = CandidateAction {
            action: GameAction::ActivateAbility {
                source_id: petal,
                ability_index: 0,
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(P0), TacticalClass::Ability),
        };
        assert!(rejected(verdicts(
            &state,
            vec![float],
            breach_session(&state)
        )));

        let mut bears = state.clone();
        cast_manually(&mut bears, ids[2]);
        assert!(rejected(petal_verdicts(
            &bears,
            petal,
            breach_session(&state)
        )));

        let mut freeze = state.clone();
        cast_manually(&mut freeze, ids[3]);
        assert!(!rejected(petal_verdicts(
            &freeze,
            petal,
            breach_session(&state)
        )));
    }

    /// Negative controls: a seat with no combo, or under lethal threat, spends
    /// Lotus Petal freely.
    #[test]
    fn a_self_sacrificing_source_is_free_without_a_combo_or_under_lethal_threat() {
        let free = |verdicts: Vec<PolicyVerdict>| {
            verdicts
                .iter()
                .all(|verdict| !matches!(verdict, PolicyVerdict::Reject { .. }))
        };
        let (state, ids) = petal_table(20);
        let mut bears = state.clone();
        cast_manually(&mut bears, ids[2]);
        let no_combo = Arc::new(AiSession::from_game(&state));
        assert!(free(petal_verdicts(&bears, ids[0], no_combo)));

        // P1's Grizzly Bears deals P0 at 2 lethal damage.
        let (dying, ids) = petal_table(2);
        let mut bears = dying.clone();
        cast_manually(&mut bears, ids[2]);
        assert!(free(petal_verdicts(&bears, ids[0], breach_session(&dying))));
    }
}
