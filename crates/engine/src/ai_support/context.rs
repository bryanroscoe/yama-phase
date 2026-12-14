use crate::types::action_rejection::ActionRejection;
use crate::types::game_state::{ActionResult, CostResume, GameState, PayCostKind, WaitingFor};

use crate::analysis::decision_template::{declaration_conforms, AimContext, IterationCount};
use crate::game::turn_control;
use crate::types::ability::ChoiceType;
use crate::types::actions::GameAction;
use crate::types::player::PlayerId;

use super::{
    candidates::{candidate_actions_for_semantic_owner_with_probe, CandidateAction},
    FilterPipeline,
};

#[derive(Debug, Clone)]
pub struct AiDecisionContext {
    pub waiting_for: WaitingFor,
    pub candidates: Vec<CandidateAction>,
}

/// The action bounds issued by the engine for one AI decision.
///
/// `WaitingFor` carries the typed bounds for individual choice fields; this
/// contract is the corresponding complete bound for compound actions. Discrete
/// choices are issued as candidates, while combinatorial combat declarations
/// are bounded by the authoritative combat validators. A consumer must submit
/// an in-bound action for the semantic owner and authorized actor recorded here,
/// rather than reconstructing an action from partial UI state.
#[derive(Debug, Clone)]
pub struct AiDecisionContract {
    pub semantic_owner: PlayerId,
    pub authorized_actor: PlayerId,
    pub state_revision: u64,
    pub candidates: Vec<CandidateAction>,
}

/// The engine's outcome when it applies an action bound to an issued AI
/// decision contract. Transport adapters use `Stale` to request a fresh
/// decision and surface only `Rejected` as an action failure.
#[derive(Debug)]
pub enum AiProposalApplication {
    AppliedStackPass { result: ActionResult },
    AppliedAction { result: ActionResult },
    Stale,
    Rejected { rejection: ActionRejection },
}

/// Applies an AI proposal after re-validating its engine-issued contract.
///
/// A verified stack-priority pass takes the retained stack-resolution path;
/// all other actions use the normal interaction boundary. An invalidated
/// contract is an expected race with state progression, not a rejected action.
pub fn apply_ai_action_proposal(
    state: &mut GameState,
    contract: &AiDecisionContract,
    actor: PlayerId,
    action: GameAction,
) -> AiProposalApplication {
    let verified_stack_pass =
        crate::game::engine::verified_ai_stack_pass_player(state, &action).is_some();
    if !contract.permits(state, actor, &action) {
        return AiProposalApplication::Stale;
    }
    let applied = if verified_stack_pass {
        crate::game::engine::apply_verified_ai_priority_pass_with_rejection(
            state, actor, contract, action,
        )
    } else {
        crate::game::engine::apply_interaction_with_rejection(
            state,
            actor,
            contract.semantic_owner,
            action,
        )
    };
    match applied {
        Ok(result) if verified_stack_pass => AiProposalApplication::AppliedStackPass { result },
        Ok(result) => AiProposalApplication::AppliedAction { result },
        Err(rejection) => AiProposalApplication::Rejected { rejection },
    }
}

impl AiDecisionContract {
    /// CR 723.5: the player who makes `semantic_owner`'s decisions at `state`
    /// and submits them: `semantic_owner` itself, or the player controlling
    /// its turn. The actor every contract issued for `semantic_owner` at
    /// `state` carries.
    pub fn authorized_actor_for(state: &GameState, semantic_owner: PlayerId) -> PlayerId {
        turn_control::contract_actor_for_owner(state, semantic_owner)
    }

    pub fn issue(state: &GameState, semantic_owner: PlayerId) -> Self {
        Self {
            semantic_owner,
            authorized_actor: Self::authorized_actor_for(state, semantic_owner),
            state_revision: state.state_revision,
            // The engine's candidate enumerator is the authoritative finite
            // domain for this prompt. Combat and search continuations remain
            // reducer-owned. Choices that can change either a pending spell's
            // target requirements or its final mana obligation cross the reducer
            // before issue. Submission still performs the public action-boundary
            // apply after exact-membership and owner checks.
            candidates: {
                let mut candidates =
                    candidate_actions_for_semantic_owner_with_probe(state, semantic_owner, None);
                if decision_contract_requires_reducer_validation(state) {
                    candidates = FilterPipeline::default_pipeline().apply(state, candidates);
                }
                candidates.sort_by(|left, right| left.action.cmp_stable(&right.action));
                candidates
            },
        }
    }

    /// Checks the values that are stable within an engine state. Transport
    /// session/generation invalidation belongs to the authority that mints the
    /// opaque proposal token (WASM/server), because a restored state resets its
    /// serialized revision.
    pub fn permits(&self, state: &GameState, actor: PlayerId, action: &GameAction) -> bool {
        // CR 805.5a: the semantic owner is whoever owns this decision. On a
        // shared-turn Priority window that is every living teammate — the
        // window names one member at a time, but any member may act —
        // not just the single holder named by `acting_players`. Gating on
        // the holder here rejected every AI teammate action, so the AI
        // driver stopped with ApplyFailed and allies never acted.
        let semantic_owner_is_active = turn_control::decision_owners(state)
            .contains(&self.semantic_owner)
            || matches!(
                action,
                GameAction::RevokeResolveAllConsent { representative, .. }
                    if *representative == self.semantic_owner
            );
        let authorized_actor = match action {
            GameAction::RevokeResolveAllConsent {
                epoch,
                representative,
            } => turn_control::resolve_all_granted_submitter(state, *epoch, *representative),
            _ => Some(turn_control::authorized_submitter_for_player(
                state,
                self.semantic_owner,
            )),
        };
        self.state_revision == state.state_revision
            && semantic_owner_is_active
            && self.authorized_actor == actor
            && authorized_actor == Some(actor)
            && self.contains_action(state, action)
    }

    /// Whether an action is in this contract's finite domain.
    ///
    /// `SelectCards` is a selection, not an ordering instruction; the engine
    /// exposes separate actions for ordered choices. Preserve its issued card
    /// set and exact cardinality while accepting any presentation order. The
    /// exception is a `Sacrifice` or `ExileFromZone` cost payment (outside a
    /// mana ability): there any distinct subset of the offered choices whose
    /// size lies within `[min_count, count]` is in the domain, issued or not.
    ///
    /// Combat declaration vectors have a combinatorial legal domain, so their
    /// bounds are checked by the engine's single combat validator rather than
    /// by the heuristic candidate sample.
    pub fn contains_action(&self, state: &GameState, action: &GameAction) -> bool {
        match (&state.waiting_for, action) {
            (
                WaitingFor::DeclareAttackers { player, .. },
                GameAction::DeclareAttackers { attacks, bands },
            ) if *player == self.semantic_owner => {
                crate::game::combat::validate_attack_declaration(state, attacks, bands).is_ok()
            }
            (
                WaitingFor::DeclareBlockers { player, .. },
                GameAction::DeclareBlockers { assignments },
            ) if *player == self.semantic_owner => {
                crate::game::combat::validate_blockers_for_player(state, *player, assignments)
                    .is_ok()
            }
            // CR 118.3 + CR 601.2h: a sacrifice or zone-exile cost is paid by any
            // distinct subset of its eligible objects inside [min_count, count].
            // The candidate sample enumerates a capped pool, and an escape
            // graveyard routinely exceeds it, so this arm admits every other
            // in-bound subset under the bounds the payment handler enforces. A
            // mana ability's sacrifice keeps to its issued exact-count sample.
            (
                WaitingFor::PayCost {
                    player,
                    kind: PayCostKind::Sacrifice | PayCostKind::ExileFromZone { .. },
                    choices,
                    count,
                    min_count,
                    resume,
                },
                GameAction::SelectCards { cards },
            ) if *player == self.semantic_owner
                && !matches!(resume, CostResume::ManaAbility { .. }) =>
            {
                self.issued(action)
                    || ((*min_count..=*count).contains(&cards.len())
                        && !super::selection_mismatch(cards, choices, None))
            }
            // CR 605.3a: a player may activate a mana ability whenever they have
            // priority. The candidate sample leaves a permanent's mana abilities out
            // of the priority domain, where each would be one more branch at every
            // search node, so a seat that plays one for its own sake (a lap of a mana
            // loop) is checked against the engine's mana-source enumerator, the
            // authority the payment window and the human boundary already share.
            (WaitingFor::Priority { player }, GameAction::ActivateAbility { .. })
                if *player == self.semantic_owner =>
            {
                self.issued(action)
                    || crate::game::mana_sources::activatable_mana_actions_for_player(
                        state, *player,
                    )
                    .contains(action)
            }
            // CR 732.2a: the proposer of a counted loop may specify any number of
            // repetitions the offer can deliver. The candidate sample publishes one
            // count, the suggestion; this arm admits the others under the checks the
            // declare handler and the human boundary make of a count: a counted
            // offer, a count inside the offer's capacity and the engine's budget, the
            // engine's own suggested declaration (no pin here was built outside the
            // engine), that declaration conforming over the range this count drives,
            // and a take the counting replay did not rule out.
            (
                WaitingFor::LoopShortcut {
                    proposer,
                    schema,
                    certificate,
                    declaration,
                    period,
                    counted_take,
                    ..
                },
                GameAction::DeclareShortcut {
                    count: count @ IterationCount::Fixed(repetitions),
                    template,
                },
            ) if *proposer == self.semantic_owner => {
                self.issued(action) || {
                    let suggestion = schema.suggestion(declaration.as_ref());
                    let capacity = schema
                        .deliverable_capacity
                        .min(crate::game::engine::MAX_SHORTCUT_CYCLES);
                    matches!(schema.iteration_count, IterationCount::Fixed(_))
                        && (1..=capacity).contains(repetitions)
                        && counted_take.refusal(*repetitions).is_none()
                        && template.as_ref() == suggestion
                        && match suggestion {
                            Some(suggested) => declaration_conforms(
                                schema,
                                suggested,
                                crate::game::engine::shortcut_validated_range(
                                    count,
                                    Some(suggested),
                                ),
                                AimContext {
                                    proposer: *proposer,
                                    per_cycle: certificate.per_cycle.as_ref(),
                                    published: declaration.as_ref(),
                                },
                                period.recorded_answers(),
                                state,
                            ),
                            // A declaration with no pins is complete only where the
                            // offer exposes none or carries the period its take replays.
                            None => schema.points.is_empty() || !period.is_empty(),
                        }
                }
            }
            // CR 201.4: the open card-name prompt's domain is every name in the
            // Oracle card reference. The candidate sample offers a few names the
            // search can afford to score; this arm admits the rest under the one
            // membership test the resolution seam itself applies. A closed,
            // Oracle-listed domain (Garth One-Eye) keeps to its issued list.
            (
                WaitingFor::NamedChoice {
                    player,
                    choice_type: ChoiceType::CardName { options, .. },
                    ..
                },
                GameAction::ChooseOption { choice },
            ) if *player == self.semantic_owner && options.is_empty() => {
                self.issued(action) || crate::game::filter::is_oracle_card_name(state, choice)
            }
            _ => self.issued(action),
        }
    }

    /// Whether the candidate sample itself holds `action`.
    fn issued(&self, action: &GameAction) -> bool {
        self.candidates
            .iter()
            .any(|candidate| candidate_action_matches(&candidate.action, action))
    }
}

pub(crate) fn target_selection_requires_reducer_validation(state: &GameState) -> bool {
    // CR 601.2c + CR 601.2e-h + CR 602.2b: selecting a target can complete
    // target declaration and immediately check legality and pay the proposed
    // spell or activation cost. A later optional slot can become auto-skippable
    // only after this target is chosen, so the reducer is the sole authority for
    // whether a particular candidate completes the transition.
    matches!(&state.waiting_for, WaitingFor::TargetSelection { .. })
}

/// Whether a decision needs the reducer to validate an in-progress cast.
///
/// CR 601.2b-c: a kicker declaration precedes target selection and may replace
/// the spell's target requirements. The capability contract must therefore
/// simulate each such payment decision before issuing it; otherwise an AI can
/// decline the only target-enabling kicker and receive a targetless cast.
/// CR 601.2h: an unfinished mana payment cannot be finalized, so its pass
/// candidate must likewise be simulated before it enters the contract.
/// CR 732.2b: a shortcut responder may shorten only at a place the reducer admits.
fn decision_contract_requires_reducer_validation(state: &GameState) -> bool {
    target_selection_requires_reducer_validation(state)
        || matches!(
            &state.waiting_for,
            WaitingFor::ManaPayment { .. }
                | WaitingFor::RespondToShortcut { .. }
                | WaitingFor::RespondToPrecastCopyShortcut { .. }
        )
        || matches!(
            &state.waiting_for,
            WaitingFor::OptionalCostChoice {
                pending_cast,
                ..
            } if pending_cast.deferred_target_selection
        )
}

fn candidate_action_matches(issued: &GameAction, submitted: &GameAction) -> bool {
    match (issued, submitted) {
        (
            GameAction::SelectCards { cards: issued },
            GameAction::SelectCards { cards: submitted },
        ) => same_unordered_objects(issued, submitted),
        (
            GameAction::ChooseKeptCreatures { kept: issued },
            GameAction::ChooseKeptCreatures { kept: submitted },
        )
        | (
            GameAction::ChooseKeptPermanents { kept: issued },
            GameAction::ChooseKeptPermanents { kept: submitted },
        ) => same_unordered_objects(issued, submitted),
        (
            GameAction::DeclareAttackers {
                attacks: issued,
                bands: issued_bands,
            },
            GameAction::DeclareAttackers {
                attacks: submitted,
                bands: submitted_bands,
            },
        ) => same_unordered(issued, submitted) && issued_bands == submitted_bands,
        (
            GameAction::DeclareBlockers {
                assignments: issued,
            },
            GameAction::DeclareBlockers {
                assignments: submitted,
            },
        ) => same_unordered(issued, submitted),
        _ => issued == submitted,
    }
}

fn same_unordered_objects(
    issued: &[crate::types::identifiers::ObjectId],
    submitted: &[crate::types::identifiers::ObjectId],
) -> bool {
    same_unordered(issued, submitted)
}

fn same_unordered<T: Clone + Ord>(issued: &[T], submitted: &[T]) -> bool {
    let mut issued = issued.to_vec();
    let mut submitted = submitted.to_vec();
    issued.sort_unstable();
    submitted.sort_unstable();
    issued == submitted
}

pub fn build_decision_context(state: &GameState) -> AiDecisionContext {
    // The tactical layer must receive the same finite, engine-issued domain as
    // the action boundary. Returning a reconstructed action here is how a
    // policy could select arguments outside the prompt's bounds.
    let semantic_owner = state
        .waiting_for
        .acting_player()
        .or_else(|| state.waiting_for.acting_players().first().copied());
    let candidates = semantic_owner.map_or_else(Vec::new, |owner| {
        build_decision_context_for_semantic_owner(state, owner).candidates
    });
    AiDecisionContext {
        waiting_for: state.waiting_for.clone(),
        candidates,
    }
}

/// Build the AI view for one named semantic decision owner. Callers that
/// already know which pending player they are selecting for (simultaneous
/// mulligans and controlled turns) must use this rather than accepting the
/// generic context's first pending owner.
pub fn build_decision_context_for_semantic_owner(
    state: &GameState,
    semantic_owner: PlayerId,
) -> AiDecisionContext {
    AiDecisionContext {
        waiting_for: state.waiting_for.clone(),
        candidates: AiDecisionContract::issue(state, semantic_owner).candidates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::zones::create_object;
    use crate::types::{
        ability::{Effect, ResolvedAbility},
        actions::GameAction,
        card_type::CoreType,
        format::FormatConfig,
        game_state::{StackEntry, StackEntryKind, StackResolutionBudget, StackResolutionPolicy},
        identifiers::{CardId, ObjectId},
        player::PlayerId,
        zones::Zone,
        Phase,
    };

    /// Issue #4878: the decision context is consumed directly by phase-ai, so
    /// it must canonicalize candidate enumeration order before trajectories
    /// score tied actions. The hand deliberately enumerates the two land
    /// actions in descending object-id order; removing the context sort makes
    /// this assertion fail while tests for other candidate consumers still pass.
    #[test]
    fn build_decision_context_canonicalizes_candidate_action_order() {
        let player = PlayerId(0);
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::PreCombatMain;
        state.active_player = player;
        state.priority_player = player;
        state.waiting_for = WaitingFor::Priority { player };

        let first_land = create_object(
            &mut state,
            CardId(1),
            player,
            "First Land".to_string(),
            Zone::Hand,
        );
        let second_land = create_object(
            &mut state,
            CardId(2),
            player,
            "Second Land".to_string(),
            Zone::Hand,
        );
        for object_id in [first_land, second_land] {
            state
                .objects
                .get_mut(&object_id)
                .expect("created land must exist")
                .card_types
                .core_types
                .push(CoreType::Land);
        }
        state.players[0].hand = [second_land, first_land].into_iter().collect();

        let context = build_decision_context(&state);
        let land_actions: Vec<_> = context
            .candidates
            .iter()
            .filter_map(|candidate| match &candidate.action {
                GameAction::PlayLand { object_id, .. } => Some(*object_id),
                _ => None,
            })
            .collect();

        assert_eq!(land_actions, vec![first_land, second_land]);
    }

    #[test]
    fn decision_contract_requires_an_exact_issued_action() {
        let player = PlayerId(0);
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::PreCombatMain;
        state.active_player = player;
        state.priority_player = player;
        state.waiting_for = WaitingFor::Priority { player };
        let land = create_object(
            &mut state,
            CardId(1),
            player,
            "Bounded Land".to_string(),
            Zone::Hand,
        );
        state
            .objects
            .get_mut(&land)
            .expect("created land must exist")
            .card_types
            .core_types
            .push(CoreType::Land);
        state.players[0].hand.push_back(land);

        let contract = AiDecisionContract::issue(&state, player);
        let issued = GameAction::PlayLand {
            object_id: land,
            card_id: CardId(1),
        };
        assert!(contract.permits(&state, player, &issued));
        assert!(!contract.permits(
            &state,
            player,
            &GameAction::PlayLand {
                object_id: ObjectId(999),
                card_id: CardId(1),
            },
        ));
    }

    /// CR 805.5a: on a shared team turn parked on the representative, the
    /// decision contract covers a non-representative teammate, so the AI
    /// driver may act for them. Before the team-aware owner check, `permits`
    /// required the semantic owner to be the single holder named by
    /// `acting_players`, every AI ally action was rejected, and the driver
    /// stopped with `ApplyFailed` — allies never acted.
    #[test]
    fn teammate_action_passes_decision_contract_on_shared_team_turn() {
        let rep = PlayerId(0);
        // 2HG teams are adjacent seat pairs: P1 is P0's teammate, while P2
        // heads the opposing team.
        let ally = PlayerId(1);
        let mut state = GameState::new(FormatConfig::two_headed_giant(), 4, 42);
        state.phase = Phase::PreCombatMain;
        state.active_player = rep;
        state.priority_player = rep;
        state.waiting_for = WaitingFor::Priority { player: rep };
        let land = create_object(
            &mut state,
            CardId(1),
            ally,
            "Ally Land".to_string(),
            Zone::Hand,
        );
        state
            .objects
            .get_mut(&land)
            .expect("created land must exist")
            .card_types
            .core_types
            .push(CoreType::Land);
        state.players[1].hand.push_back(land);

        let contract = AiDecisionContract::issue(&state, ally);
        let issued = GameAction::PlayLand {
            object_id: land,
            card_id: CardId(1),
        };
        assert!(
            contract.contains_action(&state, &issued),
            "the ally's land must be enumerated on the shared turn"
        );
        assert!(
            contract.permits(&state, ally, &issued),
            "a teammate owns the shared-turn decision, not just the holder"
        );
    }

    #[test]
    fn decision_contract_accepts_an_issued_card_selection_in_any_order() {
        let player = PlayerId(0);
        let mut state = GameState::new_two_player(42);
        let first = create_object(
            &mut state,
            CardId(1),
            player,
            "First".to_string(),
            Zone::Hand,
        );
        let second = create_object(
            &mut state,
            CardId(2),
            player,
            "Second".to_string(),
            Zone::Hand,
        );
        state.waiting_for = WaitingFor::OpeningHandBottomCards {
            pending: vec![crate::types::game_state::MulliganBottomEntry { player, count: 2 }],
            reason: crate::types::game_state::OpeningHandBottomReason::TinyLeadersMultiCommander,
        };

        let contract = AiDecisionContract::issue(&state, player);
        assert!(contract.permits(
            &state,
            player,
            &GameAction::SelectCards {
                cards: vec![second, first],
            },
        ));
    }

    fn priority_state(player: PlayerId) -> GameState {
        let mut state = GameState::new_two_player(42);
        state.phase = Phase::PreCombatMain;
        state.active_player = player;
        state.priority_player = player;
        state.waiting_for = WaitingFor::Priority { player };
        state
    }

    fn no_op_stack_entry(id: u64, controller: PlayerId) -> StackEntry {
        let object_id = ObjectId(id);
        StackEntry {
            id: object_id,
            source_id: object_id,
            controller,
            kind: StackEntryKind::ActivatedAbility {
                source_id: object_id,
                ability: Box::new(ResolvedAbility::new(
                    Effect::NoOp,
                    vec![],
                    object_id,
                    controller,
                )),
            },
        }
    }

    #[test]
    fn stack_pass_proposal_uses_the_verified_recheck_seam() {
        let player = PlayerId(0);
        let mut state = priority_state(player);
        // P0's own entry: P1 has no standing pass over it
        // (`priority::standing_priority_pass`), so the session is retained.
        state
            .stack
            .push_back(no_op_stack_entry(70_101, PlayerId(0)));
        let contract = AiDecisionContract::issue(&state, player);

        assert!(matches!(
            apply_ai_action_proposal(&mut state, &contract, player, GameAction::PassPriority),
            AiProposalApplication::AppliedStackPass { .. }
        ));
        assert_eq!(
            state
                .stack_resolution_session
                .as_ref()
                .map(|session| session.policy),
            Some(StackResolutionPolicy::RecheckNoMeaningfulPriorityAction),
        );
    }

    #[test]
    fn stale_stack_pass_proposal_is_not_a_rejected_ai_decision() {
        let player = PlayerId(0);
        let mut state = priority_state(player);
        state
            .stack
            .push_back(no_op_stack_entry(70_102, PlayerId(1)));
        let contract = AiDecisionContract::issue(&state, player);
        state.state_revision = state.state_revision.wrapping_add(1);

        assert!(matches!(
            apply_ai_action_proposal(&mut state, &contract, player, GameAction::PassPriority),
            AiProposalApplication::Stale
        ));
        assert!(state.stack_resolution_session.is_none());
    }

    #[test]
    fn ai_pass_uses_the_ordinary_boundary_during_committed_stack_resolution() {
        let ai_player = PlayerId(1);
        let mut state = priority_state(ai_player);
        state
            .stack
            .push_back(no_op_stack_entry(70_103, PlayerId(0)));
        let baseline = state
            .auto_pass
            .iter()
            .map(|(&player, &mode)| (player, mode))
            .collect();
        crate::game::engine::install_stack_resolution_session(
            &mut state,
            [PlayerId(0)].into_iter().collect(),
            StackResolutionBudget::Unlimited,
            StackResolutionPolicy::Committed,
            baseline,
        );
        let contract = AiDecisionContract::issue(&state, ai_player);

        assert!(crate::game::engine::verified_ai_stack_pass_player(
            &state,
            &GameAction::PassPriority,
        )
        .is_none());
        assert!(matches!(
            apply_ai_action_proposal(&mut state, &contract, ai_player, GameAction::PassPriority),
            AiProposalApplication::AppliedAction { .. }
        ));
    }
}
