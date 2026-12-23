//! Reducer-backed safety witness for AI payment continuations.
//!
//! The engine is the sole authority for mana spending restrictions, payment
//! ordering, and the nested mana-ability state machine. This module therefore
//! accepts an AI edge only after bounded reducer simulation reaches the
//! matching root's real stack finalization. Ordering and pruning
//! (`PaymentPruning`) only choose which branches the search spends its bound
//! on; they never certify a payment.

use std::collections::{BTreeSet, VecDeque};

use crate::ai_support::candidate_actions;
use crate::ai_support::candidates::suspend_payment_candidates_are_exhaustive;
use crate::game::casting::{pending_suspend, suspend_cost_destination};
use crate::game::engine::{apply_as_current_for_simulation, apply_interaction_for_simulation};
use crate::game::game_object::GameObject;
use crate::game::mana_payment::ShardRequirement;
use crate::types::ability::{
    filter_grammar_any, player_filter_grammar_any, quantity_expr_grammar_any,
    quantity_ref_grammar_any, AbilityCost, AbilityDefinition, AbilityKind, ActivationRestriction,
    ContinuousModification, DelayedTriggerCondition, Duration, Effect, FilterGrammarNode,
    FilterProp, ManaProduction, QuantityExpr, QuantityRef, SacrificeCost, StaticDefinition,
    TargetFilter,
};
use crate::types::actions::GameAction;
use crate::types::card_type::CoreType;
use crate::types::counter::CounterType;
use crate::types::events::GameEvent;
use crate::types::game_state::{
    AssistState, CastOfferKind, CastingVariant, CollectEvidenceResume, CostResume,
    DeferredLifeCostResume, GameState, ManaAbilityCostCursor, ManaAbilityResume, ManaChoice,
    ManaChoiceContext, NamedChoiceSource, PendingCast, PendingCastOwner, PendingCostMoveCompletion,
    PendingCostMoveResume, PendingManaAbility, StackEntryKind, TransientContinuousEffect,
    WaitingFor,
};
use crate::types::identifiers::{CardId, ObjectId, ObjectIncarnationRef};
use crate::types::mana::{ManaCost, ManaCostShard, ManaSourceOutput, ManaSourcePenalty, ManaType};
use crate::types::player::PlayerId;
use crate::types::statics::{
    BlockExceptionKind, CostPaymentProhibition, HandSizeModification, RequiredDefender, StaticMode,
};
use crate::types::zones::Zone;

/// Maximum non-cancellation roots the bounded batch can safely enumerate.
pub const PAYMENT_CONTINUATION_MAX_ROOTS: usize = 64;
/// Maximum reducer applications made while witnessing one payment decision.
///
/// Root actions and their continuation search share this bound, so inspecting
/// many engine-issued options cannot multiply the work of the payment oracle.
/// Each decision uses a smaller root-proportional slice, with this value as its
/// ceiling; a full 64-root wave still leaves one continuation application per
/// root after its first reducer application.
pub const PAYMENT_CONTINUATION_MAX_REDUCER_ATTEMPTS: usize = PAYMENT_CONTINUATION_MAX_ROOTS * 4;
const PAYMENT_CONTINUATION_MIN_REDUCER_ATTEMPTS: usize = 16;

/// Mode-free identity of the announced spell or activated ability being paid.
///
/// CR 601.2f–i / CR 602.2b: the total cost is locked, paid, and then finalized
/// as the specific announced spell or activated ability. `ConvokeMode` is an
/// immediate-carrier grammar guard, not root identity: several later carriers
/// do not preserve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaymentContinuationRoot {
    Spell {
        object_id: ObjectId,
        card_id: CardId,
        payer: PlayerId,
    },
    Activation {
        source_id: ObjectId,
        ability_index: usize,
        payer: PlayerId,
    },
}

/// A payment state classification for AI consumers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaymentContinuationState {
    /// This is not one of the spell/activation mana-payment carriers owned by
    /// this oracle. Existing one-step AI behavior remains authoritative.
    NotAffiliated,
    /// The state is a supported carrier for this exact payment root.
    Affiliated(PaymentContinuationRoot),
    /// The state advertises an in-flight payment root, but its typed authority
    /// cannot prove the root safely. Consumers must fail closed, never fall
    /// through to an unrelated first-legal policy.
    UnsupportedAffiliated(PaymentContinuationUnsupported),
}

/// Why an affiliated-looking carrier cannot be witnessed safely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentContinuationUnsupported {
    MissingPendingCast,
    MissingOuterPayer,
    PayerMismatch,
    RootMismatch,
    UnsupportedDeferredManaRoot,
    MissingSpellPlaceholder,
}

/// An accepted edge together with its already-applied immediate successor.
///
/// Reusing this state prevents AI callers from applying the selected reducer
/// edge a second time after the oracle already proved its completion witness.
#[derive(Debug, Clone)]
pub struct AcceptedPaymentSuccessor {
    pub action: GameAction,
    pub state: GameState,
    pub step: PaymentContinuationStep,
    /// The accepted edge's own reducer step, for consumers that read the step
    /// rather than only its successor.
    pub trace: WitnessedStepTrace,
}

/// What one reducer step left besides its successor state: the events it
/// returned, and the deferred-trigger queue's length before it ran. The
/// payment-surplus certificate's CR 603.2 trigger check reads both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WitnessedStepTrace {
    pub events: Vec<GameEvent>,
    pub deferred_triggers_before: usize,
}

/// What the accepted edge's own reducer step did to the payment root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentContinuationStep {
    /// CR 601.2h–i / CR 602.2b: this step paid the total cost and finalized
    /// the announced root.
    Finalizes,
    /// The same root is still being paid after this step; a later action
    /// finalizes it.
    Continues,
}

/// The completedness of one decision-wide payment proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentContinuationBatchStatus {
    NotAffiliated,
    UnsupportedAffiliated(PaymentContinuationUnsupported),
    /// Every supplied root was considered within the shared bound. An empty
    /// certificate vector is the only proof that no supplied payment finishes.
    Complete,
    /// The search stopped before it could make a no-payment claim. Consumers
    /// must not use partial certificates as evidence that payment is available.
    Indeterminate(PaymentContinuationIndeterminate),
}

/// Why a batch payment witness could not prove a complete answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentContinuationIndeterminate {
    OverRootCapacity,
    AttemptBudgetExhausted,
    MissingFinalizationBaseline,
    PartialDirectPaymentSearch,
    /// An offer search stopped at its first completion; the other roots were
    /// not judged.
    StoppedAtFirstCompletion,
    /// An offer search met a branch it may not certify or expand: one that
    /// left the supported payment carriers, lost the root without finalizing
    /// it, wasn't information-safe, or had an incomplete candidate domain.
    UnexploredBranch,
}

/// Index-aligned result for exactly the input action slice.
#[derive(Debug, Clone)]
pub struct PaymentContinuationBatch {
    pub status: PaymentContinuationBatchStatus,
    pub successors: Vec<Option<AcceptedPaymentSuccessor>>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PaymentContinuationWitnessCounters {
    pub root_applies: usize,
    pub continuation_applies: usize,
    pub total_attempts: usize,
}

/// Classify the current payment carrier without guessing cross-carrier state.
pub fn classify_payment_continuation(state: &GameState) -> PaymentContinuationState {
    if let Some(deferred) = state.pending_deferred_life_cost_resume.as_ref() {
        return classify_deferred_life_root(state, deferred);
    }

    match &state.waiting_for {
        // CR 601.2g–h: during the ordinary mana-payment window, the visible
        // payer and live pending cast jointly identify the payment root.
        WaitingFor::ManaPayment { player, .. } | WaitingFor::ManaSourceSelection { player, .. } => {
            classify_global_root(state, *player)
        }
        // CR 601.2f–h: submitting Phyrexian choices remains part of the same
        // cost payment. The prompt's object must agree with the announced root.
        WaitingFor::PhyrexianPayment {
            player,
            spell_object,
            ..
        } => match root_from_global(state, *player) {
            Ok(root) if root.object_id() == *spell_object => {
                PaymentContinuationState::Affiliated(root)
            }
            Ok(_) => PaymentContinuationState::UnsupportedAffiliated(
                PaymentContinuationUnsupported::RootMismatch,
            ),
            Err(reason) => PaymentContinuationState::UnsupportedAffiliated(reason),
        },
        // CR 605.3b + CR 608.2d: the mana recipient decision still belongs
        // to the inline activation and retains its enclosing payment root.
        WaitingFor::NamedChoice {
            source:
                Some(NamedChoiceSource {
                    pending_mana_ability: Some(mana_ability),
                    ..
                }),
            ..
        }
        | WaitingFor::PayCost {
            resume: CostResume::ManaAbility { mana_ability },
            ..
        }
        | WaitingFor::PayManaAbilityMana {
            pending_mana_ability: mana_ability,
            ..
        }
        | WaitingFor::ManaAbilityManaPayment {
            pending_mana_ability: mana_ability,
            ..
        }
        | WaitingFor::PayAmountChoice {
            pending_mana_ability: Some(mana_ability),
            ..
        }
        | WaitingFor::RevealChoice {
            pending_mana_ability: Some(mana_ability),
            ..
        } => classify_pending_mana_ability(state, mana_ability),
        WaitingFor::ChooseManaColor {
            context: ManaChoiceContext::ManaAbility(mana_ability),
            ..
        } => classify_pending_mana_ability(state, mana_ability),
        WaitingFor::CollectEvidenceChoice { resume, .. } => match resume.as_ref() {
            CollectEvidenceResume::ManaAbility {
                pending_mana_ability,
            } => classify_pending_mana_ability(state, pending_mana_ability),
            CollectEvidenceResume::Casting { .. }
            | CollectEvidenceResume::Effect { .. }
            | CollectEvidenceResume::Resolution { .. } => PaymentContinuationState::NotAffiliated,
        },
        _ => classify_parked_cost_move_root(state),
    }
}

/// Return an already-applied successor only when a bounded reducer search can
/// finish the same announced root.
///
/// CR 601.2h / CR 602.2b: partial payment cannot certify success. The witness
/// rejects cancellation and requires the actual spell/ability finalization
/// delta after the original root has disappeared from every typed authority.
pub fn witness_payment_continuation(
    state: &GameState,
    action: &GameAction,
) -> Option<AcceptedPaymentSuccessor> {
    let batch = witness_payment_continuations(state, std::slice::from_ref(action));
    batch.successors.into_iter().next().flatten()
}

/// CR 601.2h–i / CR 602.2b: apply `action` once to a copy of `state` and return
/// the successor when that single reducer step finalizes the affiliated root
/// in progress — the same finalization predicate the witness's root step uses,
/// without its continuation search. `None` when `state` is not an affiliated
/// payment, the action is rejected, or the root is not finalized by this step.
pub fn finalizes_in_one_step(state: &GameState, action: &GameAction) -> Option<GameState> {
    let PaymentContinuationState::Affiliated(root) = classify_payment_continuation(state) else {
        return None;
    };
    let baseline = WitnessBaseline::capture(state, &root)?;
    let mut successor = state.clone();
    let result = apply_as_current_for_simulation(&mut successor, action.clone()).ok()?;
    (!root_present(&successor, &root)
        && finalized_root_matches(&successor, &root, &baseline, &result.events))
    .then_some(successor)
}

/// Witness all raw actions for one exact payment decision with a shared bounded
/// reducer search. The output has one entry for every input position; callers
/// must retain that position rather than re-associating equivalent actions.
pub fn witness_payment_continuations(
    state: &GameState,
    actions: &[GameAction],
) -> PaymentContinuationBatch {
    witness_payment_continuations_inner(state, actions, SearchPolicy::EveryRoot, None).0
}

#[cfg(feature = "test-support")]
pub fn witness_payment_continuations_with_counters(
    state: &GameState,
    actions: &[GameAction],
    counters: &mut PaymentContinuationWitnessCounters,
) -> PaymentContinuationBatch {
    witness_payment_continuations_inner(state, actions, SearchPolicy::EveryRoot, Some(counters)).0
}

/// What one payment search is asked to establish, and what it may spend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchPolicy {
    /// An AI payment decision: a certificate or a refusal for every root,
    /// within a slice proportional to the roots inspected and capped by
    /// [`PAYMENT_CONTINUATION_MAX_REDUCER_ATTEMPTS`].
    EveryRoot,
    /// An offer: is there any completion? Exactly `attempts` reducer
    /// applications; stops at the first finalization and expands children
    /// depth-first. A branch that leaves the supported carriers, or isn't
    /// information-safe relative to `origin`, is never certified and makes a
    /// no-completion claim impossible.
    AnyRoot { attempts: usize, origin: RngMark },
}

/// The game generator's position when an offer witness starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RngMark {
    word_pos: u128,
    outcome_draws: u64,
}

impl RngMark {
    fn of(state: &GameState) -> Self {
        Self {
            word_pos: state.rng.get_word_pos(),
            outcome_draws: state.rng.outcome_draws(),
        }
    }
}

/// CR 601.2h + CR 400.2: an offer certifies only what the caster could know.
/// A step is information-safe when it neither draws from the game's random
/// generator (random costs, shuffles, coin flips, die rolls) nor moves or
/// shows a card from a hidden zone.
fn step_is_information_safe(
    origin: RngMark,
    state: &GameState,
    events: &[GameEvent],
    known_hand: Option<(&GameState, PlayerId)>,
) -> bool {
    RngMark::of(state) == origin
        && !events.iter().any(|event| {
            if let GameEvent::CardsRevealed {
                player,
                occurrences,
                card_ids,
                ..
            } = event
            {
                // CR 400.2 + CR 701.20a: exact occurrences already known to the payer.
                return !known_hand.is_some_and(|(before, payer)| {
                    *player == payer
                        && !occurrences.is_empty()
                        && occurrences.len() == card_ids.len()
                        && occurrences.iter().zip(card_ids).all(|(source, id)| {
                            source.object_id == *id
                                && crate::game::casting::suspend_source_is_live(
                                    before, payer, *source,
                                )
                        })
                });
            }
            matches!(
                event,
                GameEvent::ZoneChanged {
                    from: Some(Zone::Library),
                    ..
                } | GameEvent::CardDrawn { .. }
                    | GameEvent::CardsDrawn { .. }
                    | GameEvent::Milled { .. }
                    | GameEvent::HiddenSearchViewed { .. }
                    | GameEvent::Clash { .. }
                    | GameEvent::DieRolled { .. }
                    | GameEvent::CoinFlipped { .. }
                    | GameEvent::PlanarDieRolled { .. }
            )
        })
}

/// Ceiling on reducer applications spent certifying one targeted cast offer.
/// The announcement, the target steps and the payment search share it.
pub const TARGETED_CAST_OFFER_MAX_REDUCER_ATTEMPTS: usize = 64;

/// What [`witness_targeted_cast_offer`] established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetedCastVerdict {
    /// A reducer path from the announcement finalized the spell (CR 601.2i).
    Completed,
    /// No completion among the engine-issued candidates within the bound, and
    /// every branch stayed on a supported, information-safe carrier. Not a
    /// proof that none exists: some candidate domains are truncated.
    NotFound,
    /// No claim: the bound ran out, or a branch reached a carrier this witness
    /// doesn't drive or a step that isn't information-safe.
    Indeterminate,
}

/// A verdict and the reducer applications it cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetedCastWitness {
    pub verdict: TargetedCastVerdict,
    pub reducer_attempts: usize,
}

/// CR 601.2a-i: certify that the targeted Auto cast `action` announces (a
/// `CastSpell`, or a face or casting-variant election re-entering its
/// announcement) can be carried to completion, by driving the real reducer on
/// scratch copies of `state`: announce it as `actor` for `semantic_owner` (the
/// decision slot the offer names), choose targets with the engine's own target
/// candidates, then search the payment step with the bounded
/// payment-continuation witness. Only a real finalization of the same announced
/// spell is `Completed`.
pub fn witness_targeted_cast_offer(
    state: &GameState,
    actor: PlayerId,
    semantic_owner: PlayerId,
    action: &GameAction,
    max_attempts: usize,
) -> TargetedCastWitness {
    let mut attempts = 0;
    let verdict = targeted_cast_verdict(
        state,
        actor,
        semantic_owner,
        action,
        max_attempts,
        &mut attempts,
    );
    TargetedCastWitness {
        verdict,
        reducer_attempts: attempts,
    }
}

/// CR 601.2a + CR 709.3 + CR 712.11b + CR 715.3 + CR 720.3: the spell whose
/// announcement a `CastSpell`, or a face or casting-variant election, starts or
/// resumes. A `CastSpell` names it; an election names the object of the prompt
/// it answers and re-enters that object's announcement. A keyword
/// alternative-cost election (`ChooseAlternativeCast`) is not read: its prompt
/// opens only when the printed cost passes the Auto payer's preview, and every
/// keyword but Surge checks its alternative with that preview (each printed
/// surge cost is within its card's printed cost), so the witness is never
/// consulted for it.
fn announced_spell_id(state: &GameState, action: &GameAction) -> Option<ObjectId> {
    match action {
        GameAction::CastSpell { object_id, .. } => Some(*object_id),
        GameAction::ChooseModalFace { .. } => match &state.waiting_for {
            WaitingFor::ModalFaceChoice { object_id, .. } => Some(*object_id),
            _ => None,
        },
        GameAction::ChooseAdventureFace { .. } => match &state.waiting_for {
            WaitingFor::CastOffer {
                kind: CastOfferKind::Adventure { object_id, .. },
                ..
            } => Some(*object_id),
            _ => None,
        },
        GameAction::ChooseCastingVariant { .. } => match &state.waiting_for {
            WaitingFor::CastingVariantChoice { object_id, .. } => Some(*object_id),
            _ => None,
        },
        // Every other action is not read, including some that announce a
        // spell (`ChooseAlternativeCast`, `CastSpellForFree`, ...); the doc
        // comment above sets this reader's scope.
        GameAction::PassPriority
        | GameAction::ChooseMeldPair { .. }
        | GameAction::ChooseEntryAttackTarget { .. }
        | GameAction::PlayLand { .. }
        | GameAction::Foretell { .. }
        | GameAction::ActivateAbility { .. }
        | GameAction::DeclareAttackers { .. }
        | GameAction::DeclareBlockers { .. }
        | GameAction::ChooseUntap { .. }
        | GameAction::ChooseExert { .. }
        | GameAction::ChooseEnlist { .. }
        | GameAction::ChooseClashOpponent { .. }
        | GameAction::ChooseZoneOpponentChooser { .. }
        | GameAction::ChoosePileOpponent { .. }
        | GameAction::ChooseAnnouncingOpponent { .. }
        | GameAction::ChooseGiftRecipient { .. }
        | GameAction::ChooseAssistPlayer { .. }
        | GameAction::CommitAssistPayment { .. }
        | GameAction::MulliganDecision { .. }
        | GameAction::ReorderHand { .. }
        | GameAction::TapLandForMana { .. }
        | GameAction::ActivateManaSource { .. }
        | GameAction::BackToManaPayment
        | GameAction::UntapLandForMana { .. }
        | GameAction::SpendPoolMana { .. }
        | GameAction::UnspendPoolMana { .. }
        | GameAction::ArrangeLibraryTop { .. }
        | GameAction::SelectCards { .. }
        | GameAction::ChooseRemoveCounterCostDistribution { .. }
        | GameAction::SelectCoinFlips { .. }
        | GameAction::SelectDieRolls { .. }
        | GameAction::ChooseOutsideGameCards { .. }
        | GameAction::SelectTargets { .. }
        | GameAction::ChooseTarget { .. }
        | GameAction::ChooseReplacement { .. }
        | GameAction::ChooseReplacementAndRemember { .. }
        | GameAction::SetReplacementAutoChoice { .. }
        | GameAction::ChooseEntryController { .. }
        | GameAction::OrderTriggers { .. }
        | GameAction::OrderCostReductions { .. }
        | GameAction::CancelCast
        | GameAction::Equip { .. }
        | GameAction::CrewVehicle { .. }
        | GameAction::ActivateStation { .. }
        | GameAction::SaddleMount { .. }
        | GameAction::Transform { .. }
        | GameAction::PlayFaceDown { .. }
        | GameAction::TurnFaceUp { .. }
        | GameAction::SubmitSideboard { .. }
        | GameAction::ChoosePlayDraw { .. }
        | GameAction::ChooseStartingPlayer { .. }
        | GameAction::ChooseDrawStepPlayer { .. }
        | GameAction::ChooseOption { .. }
        | GameAction::SubmitVoteCandidate { .. }
        | GameAction::SubmitSpellbookDraft { .. }
        | GameAction::SubmitPilePartition { .. }
        | GameAction::ChoosePile { .. }
        | GameAction::ChooseBranch { .. }
        | GameAction::SubmitLifeRedistribution { .. }
        | GameAction::ChooseDamageSource { .. }
        | GameAction::SelectModes { .. }
        | GameAction::DecideOptionalCost { .. }
        | GameAction::ChooseAlternativeCast { .. }
        | GameAction::KeepAllCopyTargets
        | GameAction::ChoosePermanentTypeSlot { .. }
        | GameAction::ActivateNinjutsu { .. }
        | GameAction::CastSpellAsSneak { .. }
        | GameAction::CastSpellAsWebSlinging { .. }
        | GameAction::CastSpellForFree { .. }
        | GameAction::CastSpellAsMiracle { .. }
        | GameAction::CastSpellAsMadness { .. }
        | GameAction::DecideOptionalEffect { .. }
        | GameAction::ChooseResolutionOptionalPaymentBranch { .. }
        | GameAction::RespondToSpliceOffer { .. }
        | GameAction::DecideOptionalEffectAndRemember { .. }
        | GameAction::PayUnlessCost { .. }
        | GameAction::ChooseUnlessCostBranch { .. }
        | GameAction::ChooseActivationCostBranch { .. }
        | GameAction::PayCombatTax { .. }
        | GameAction::ChooseRingBearer { .. }
        | GameAction::ChoosePair { .. }
        | GameAction::ChooseDungeon { .. }
        | GameAction::ChooseDungeonRoom { .. }
        | GameAction::UnlockRoomDoor { .. }
        | GameAction::RollPlanarDie
        | GameAction::ChooseRoomDoor { .. }
        | GameAction::TapForConvoke { .. }
        | GameAction::HarmonizeTap { .. }
        | GameAction::ChooseSecretAgendaNames { .. }
        | GameAction::DeclareCompanion { .. }
        | GameAction::CompanionToHand
        | GameAction::DiscoverChoice { .. }
        | GameAction::GraveyardPaidCastChoice { .. }
        | GameAction::CascadeChoice { .. }
        | GameAction::RippleChoice { .. }
        | GameAction::FreeCastWindowChoice { .. }
        | GameAction::ChooseTopOrBottom { .. }
        | GameAction::ChooseMutateMergeSide { .. }
        | GameAction::CipherEncode { .. }
        | GameAction::ChooseLegend { .. }
        | GameAction::ChooseBattleProtector { .. }
        | GameAction::SetAutoPass { .. }
        | GameAction::CancelAutoPass
        | GameAction::SetPhaseStops { .. }
        | GameAction::SetPriorityPassingMode { .. }
        | GameAction::SetPriorityYield { .. }
        | GameAction::SetMayTriggerAutoChoice { .. }
        | GameAction::UnAction { .. }
        | GameAction::SetTriggerOrderTemplate { .. }
        | GameAction::AssignCombatDamage { .. }
        | GameAction::AssignBlockerDamage { .. }
        | GameAction::DistributeAmong { .. }
        | GameAction::ChooseCounterMoveDistribution { .. }
        | GameAction::ChooseCountersToRemove { .. }
        | GameAction::SubmitPayAmount { .. }
        | GameAction::RetargetSpell { .. }
        | GameAction::LearnDecision { .. }
        | GameAction::SelectCategoryPermanents { .. }
        | GameAction::ChooseKeptCreatures { .. }
        | GameAction::ChooseKeptPermanents { .. }
        | GameAction::ChooseX { .. }
        | GameAction::SubmitPhyrexianChoices { .. }
        | GameAction::ChooseManaColor { .. }
        | GameAction::PayManaAbilityMana { .. }
        | GameAction::CastPreparedCopy { .. }
        | GameAction::ChooseSpecializeColor { .. }
        | GameAction::CastParadigmCopy { .. }
        | GameAction::PassParadigmOffer
        | GameAction::Debug(..)
        | GameAction::GrantDebugPermission { .. }
        | GameAction::RevokeDebugPermission { .. }
        | GameAction::Concede { .. }
        | GameAction::DeclareShortcut { .. }
        | GameAction::RespondToShortcut { .. }
        | GameAction::DeclineShortcut
        | GameAction::PrecastCopyShortcut { .. }
        | GameAction::EndContinuousEffect { .. }
        | GameAction::BeginResolveAll { .. }
        | GameAction::RespondResolveAllConsent { .. }
        | GameAction::RevokeResolveAllConsent { .. } => None,
    }
}

fn targeted_cast_verdict(
    state: &GameState,
    actor: PlayerId,
    semantic_owner: PlayerId,
    action: &GameAction,
    max_attempts: usize,
    attempts: &mut usize,
) -> TargetedCastVerdict {
    let Some(object_id) = announced_spell_id(state, action) else {
        return TargetedCastVerdict::Indeterminate;
    };
    if max_attempts == 0 {
        return TargetedCastVerdict::Indeterminate;
    }
    let origin = RngMark::of(state);
    *attempts += 1;
    let mut current = state.clone();
    let Ok(announced) =
        apply_interaction_for_simulation(&mut current, actor, semantic_owner, action.clone())
    else {
        return TargetedCastVerdict::Indeterminate;
    };
    let WaitingFor::TargetSelection { pending_cast, .. } = &current.waiting_for else {
        return TargetedCastVerdict::Indeterminate;
    };
    if pending_cast.activation_ability_index.is_some() || pending_cast.object_id != object_id {
        return TargetedCastVerdict::Indeterminate;
    }
    let root = root_from_pending_cast(pending_cast, pending_cast.ability.controller);
    if !step_is_information_safe(origin, &current, &announced.events, None) {
        return TargetedCastVerdict::Indeterminate;
    }
    let Some(baseline) = WitnessBaseline::capture(&current, &root) else {
        return TargetedCastVerdict::Indeterminate;
    };

    // CR 601.2c: targets are announced before the total cost is paid. The
    // offer consults this witness only when the mana obligation doesn't depend
    // on them (CR 601.2f), so the first reducer-accepted target per slot is
    // taken; a payment that depends on the chosen target may go unwitnessed,
    // never wrongly witnessed.
    let mut events = Vec::new();
    while matches!(
        &current.waiting_for,
        WaitingFor::TargetSelection { pending_cast, .. } if pending_matches_root(pending_cast, &root)
    ) {
        let mut advanced = false;
        for action in candidate_actions(&current)
            .into_iter()
            .map(|candidate| candidate.action)
            .filter(|action| !matches!(action, GameAction::CancelCast))
        {
            if *attempts == max_attempts {
                return TargetedCastVerdict::Indeterminate;
            }
            *attempts += 1;
            let mut next = current.clone();
            if let Ok(result) = apply_as_current_for_simulation(&mut next, action) {
                if !step_is_information_safe(origin, &next, &result.events, None) {
                    return TargetedCastVerdict::Indeterminate;
                }
                events.extend(result.events);
                current = next;
                advanced = true;
                break;
            }
        }
        if !advanced {
            return TargetedCastVerdict::NotFound;
        }
    }

    if !root_present(&current, &root) {
        return if finalized_root_matches(&current, &root, &baseline, &events) {
            TargetedCastVerdict::Completed
        } else {
            TargetedCastVerdict::Indeterminate
        };
    }
    if !matches!(
        classify_payment_continuation(&current),
        PaymentContinuationState::Affiliated(ref current_root) if *current_root == root
    ) {
        return TargetedCastVerdict::Indeterminate;
    }
    payment_offer_verdict(&current, origin, max_attempts, attempts)
}

impl TargetedCastVerdict {
    pub(crate) fn for_suspend(state: &GameState) -> Self {
        if finalizes_in_one_step(state, &GameAction::PassPriority).is_some() {
            return Self::Completed;
        }
        const BUDGET: usize = TARGETED_CAST_OFFER_MAX_REDUCER_ATTEMPTS;
        payment_offer_verdict(state, RngMark::of(state), BUDGET, &mut 1)
    }
}

fn payment_offer_verdict(
    current: &GameState,
    origin: RngMark,
    max_attempts: usize,
    attempts: &mut usize,
) -> TargetedCastVerdict {
    let actions: Vec<_> = candidate_actions(current)
        .into_iter()
        .map(|candidate| candidate.action)
        .collect();
    let (batch, used) = witness_payment_continuations_inner(
        current,
        &actions,
        SearchPolicy::AnyRoot {
            attempts: max_attempts - *attempts,
            origin,
        },
        None,
    );
    *attempts += used;
    if batch.successors.iter().any(Option::is_some) {
        return TargetedCastVerdict::Completed;
    }
    match batch.status {
        PaymentContinuationBatchStatus::Complete => TargetedCastVerdict::NotFound,
        PaymentContinuationBatchStatus::Indeterminate(_)
        | PaymentContinuationBatchStatus::NotAffiliated
        | PaymentContinuationBatchStatus::UnsupportedAffiliated(_) => {
            TargetedCastVerdict::Indeterminate
        }
    }
}

/// Returns the batch and the reducer applications it spent.
fn witness_payment_continuations_inner(
    state: &GameState,
    actions: &[GameAction],
    policy: SearchPolicy,
    #[allow(unused_mut, unused_variables)] mut counters: Option<
        &mut PaymentContinuationWitnessCounters,
    >,
) -> (PaymentContinuationBatch, usize) {
    let empty = || vec![None; actions.len()];
    let root = match classify_payment_continuation(state) {
        PaymentContinuationState::NotAffiliated => {
            return (
                PaymentContinuationBatch {
                    status: PaymentContinuationBatchStatus::NotAffiliated,
                    successors: empty(),
                },
                0,
            );
        }
        PaymentContinuationState::UnsupportedAffiliated(reason) => {
            return (
                PaymentContinuationBatch {
                    status: PaymentContinuationBatchStatus::UnsupportedAffiliated(reason),
                    successors: empty(),
                },
                0,
            );
        }
        PaymentContinuationState::Affiliated(root) => root,
    };
    let noncancel_roots = actions
        .iter()
        .filter(|action| !matches!(action, GameAction::CancelCast))
        .count();
    if noncancel_roots > PAYMENT_CONTINUATION_MAX_ROOTS {
        return (
            PaymentContinuationBatch {
                status: PaymentContinuationBatchStatus::Indeterminate(
                    PaymentContinuationIndeterminate::OverRootCapacity,
                ),
                successors: empty(),
            },
            0,
        );
    }
    let Some(baseline) = WitnessBaseline::capture(state, &root) else {
        return (
            PaymentContinuationBatch {
                status: PaymentContinuationBatchStatus::Indeterminate(
                    PaymentContinuationIndeterminate::MissingFinalizationBaseline,
                ),
                successors: empty(),
            },
            0,
        );
    };

    let mut order: Vec<_> = actions
        .iter()
        .enumerate()
        .filter(|(_, action)| !matches!(action, GameAction::CancelCast))
        .collect();
    order.sort_by(|(left_index, left), (right_index, right)| {
        payment_action_priority(left)
            .cmp(&payment_action_priority(right))
            .then_with(|| left.cmp_stable(right))
            .then_with(|| left_index.cmp(right_index))
    });
    let direct_root_count = order
        .iter()
        .take_while(|(_, action)| payment_action_priority(action) == 0)
        .count();
    let partial_direct_payment_search = direct_root_count > 0;
    if partial_direct_payment_search {
        order.truncate(direct_root_count);
    }
    let attempt_budget = match policy {
        SearchPolicy::EveryRoot => (if partial_direct_payment_search {
            direct_root_count * 4
        } else {
            noncancel_roots * 4
        })
        .clamp(
            PAYMENT_CONTINUATION_MIN_REDUCER_ATTEMPTS,
            PAYMENT_CONTINUATION_MAX_REDUCER_ATTEMPTS,
        ),
        SearchPolicy::AnyRoot { attempts, .. } => attempts,
    };
    let suspend_offer = matches!(policy, SearchPolicy::AnyRoot { .. })
        && matches!(baseline.completion, CompletionBaseline::Suspend { .. });
    // `AnyRoot` only: a branch this search may not certify or fully expand.
    let mut unexplored = suspend_offer && {
        // The witness doesn't offer undo. The player can undo a tap made before
        // the search began and choose a different source action from there.
        let can_undo_initial_tap = state
            .waiting_for
            .acting_player()
            .and_then(|payer| state.lands_tapped_for_mana.get(&payer))
            .is_some_and(|taps| !taps.is_empty());
        can_undo_initial_tap || !suspend_payment_candidates_are_exhaustive(state, actions)
    };
    let information_unsafe =
        |before: &GameState, successor: &GameState, step_events: &[GameEvent]| match policy {
            SearchPolicy::EveryRoot => false,
            SearchPolicy::AnyRoot { origin, .. } => {
                let known_hand = match baseline.completion {
                    CompletionBaseline::Suspend { payer, .. } => Some((before, payer)),
                    CompletionBaseline::Spell { .. } | CompletionBaseline::Activation => None,
                };
                !step_is_information_safe(origin, successor, step_events, known_hand)
            }
        };

    let pruning = PaymentPruning::capture(state, &root);
    // An AI decision defers the lane of a root whose source can never help pay
    // (a dead source): once another lane is certified, replaying that lane's
    // path from the deferred root's own successor certifies it in a few
    // reducer steps, and only a failed replay searches its lane.
    let defer_roots = matches!(policy, SearchPolicy::EveryRoot)
        && !partial_direct_payment_search
        && pruning.is_some()
        && matches!(state.waiting_for, WaitingFor::ManaPayment { .. });

    let mut attempts = 0;
    let mut successors = empty();
    let mut queue = VecDeque::new();
    let mut deferred: Vec<WitnessNode> = Vec::new();
    let mut visited = VisitedPureStates::default();
    // Each certified lane's whole path, its root action first.
    let mut certified_paths: Vec<Vec<GameAction>> = Vec::new();
    for (index, action) in order {
        if attempts == attempt_budget {
            return (
                indeterminate_batch(
                    PaymentContinuationIndeterminate::AttemptBudgetExhausted,
                    empty(),
                    attempts,
                    counters,
                ),
                attempts,
            );
        }
        attempts += 1;
        #[cfg(feature = "test-support")]
        if let Some(counters) = &mut counters {
            counters.root_applies += 1;
        }
        let mut successor = state.clone();
        let Ok(result) = apply_as_current_for_simulation(&mut successor, action.clone()) else {
            continue;
        };
        if information_unsafe(state, &successor, &result.events) {
            unexplored = true;
            continue;
        }
        if !root_present(&successor, &root) {
            if finalized_root_matches(&successor, &root, &baseline, &result.events) {
                certified_paths.push(vec![action.clone()]);
                successors[index] = Some(AcceptedPaymentSuccessor {
                    action: action.clone(),
                    state: successor,
                    step: PaymentContinuationStep::Finalizes,
                    trace: WitnessedStepTrace {
                        events: result.events,
                        deferred_triggers_before: state.deferred_triggers.len(),
                    },
                });
                if let SearchPolicy::AnyRoot { .. } = policy {
                    return (
                        indeterminate_batch(
                            PaymentContinuationIndeterminate::StoppedAtFirstCompletion,
                            successors,
                            attempts,
                            counters,
                        ),
                        attempts,
                    );
                }
            } else {
                unexplored = true;
            }
            continue;
        }
        if matches!(
            classify_payment_continuation(&successor),
            PaymentContinuationState::Affiliated(ref current_root) if current_root == &root
        ) {
            let steps = pruning
                .as_ref()
                .and_then(|pruning| pruning.root_steps(state, action));
            let node = WitnessNode {
                root_index: index,
                root_action: action.clone(),
                root_successor: successor.clone(),
                root_events: result.events.clone(),
                state: successor,
                events: result.events,
                remaining_actions: None,
                path: Vec::new(),
                steps,
            };
            visited.first_visit(&node);
            match pruning.as_ref().filter(|_| defer_roots) {
                Some(pruning) if pruning.source_is_dead(state, action) => deferred.push(node),
                _ => queue.push_back(node),
            }
        } else {
            unexplored = true;
        }
    }

    loop {
        while let Some(mut node) = queue.pop_front() {
            // An AI decision needs one certificate per root: a certified lane's
            // other branches can add nothing.
            if matches!(policy, SearchPolicy::EveryRoot) && successors[node.root_index].is_some() {
                continue;
            }
            let Some(next_action) =
                node.next_action(suspend_offer.then_some(&mut unexplored), pruning.as_ref())
            else {
                continue;
            };
            if attempts == attempt_budget {
                return (
                    indeterminate_batch(
                        PaymentContinuationIndeterminate::AttemptBudgetExhausted,
                        successors,
                        attempts,
                        counters,
                    ),
                    attempts,
                );
            }
            attempts += 1;
            #[cfg(feature = "test-support")]
            if let Some(counters) = &mut counters {
                counters.continuation_applies += 1;
            }
            let mut next_state = node.state.clone();
            let result = apply_as_current_for_simulation(&mut next_state, next_action.clone());

            // One continuation action per dequeue gives every root (and every
            // forked descendant) a turn before a high-branching lane can spend a
            // second reducer attempt.
            if node.has_remaining_actions() {
                queue.push_back(node.clone());
            }

            let Ok(result) = result else {
                continue;
            };
            if information_unsafe(&node.state, &next_state, &result.events) {
                unexplored = true;
                continue;
            }
            let mut events = node.events.clone();
            events.extend(result.events);
            if !root_present(&next_state, &root) {
                if finalized_root_matches(&next_state, &root, &baseline, &events) {
                    let mut path = vec![node.root_action.clone()];
                    path.extend(node.path.iter().cloned());
                    path.push(next_action);
                    certified_paths.push(path);
                    successors[node.root_index] = Some(AcceptedPaymentSuccessor {
                        action: node.root_action,
                        state: node.root_successor,
                        step: PaymentContinuationStep::Continues,
                        trace: WitnessedStepTrace {
                            events: node.root_events,
                            deferred_triggers_before: state.deferred_triggers.len(),
                        },
                    });
                    if let SearchPolicy::AnyRoot { .. } = policy {
                        return (
                            indeterminate_batch(
                                PaymentContinuationIndeterminate::StoppedAtFirstCompletion,
                                successors,
                                attempts,
                                counters,
                            ),
                            attempts,
                        );
                    }
                    if partial_direct_payment_search {
                        #[cfg(feature = "test-support")]
                        if let Some(counters) = &mut counters {
                            counters.total_attempts = attempts;
                        }
                        return (
                            PaymentContinuationBatch {
                                status: PaymentContinuationBatchStatus::Indeterminate(
                                    PaymentContinuationIndeterminate::PartialDirectPaymentSearch,
                                ),
                                successors,
                            },
                            attempts,
                        );
                    }
                } else {
                    unexplored = true;
                }
                continue;
            }
            if matches!(
                classify_payment_continuation(&next_state),
                PaymentContinuationState::Affiliated(ref current_root) if current_root == &root
            ) {
                let steps = pruning
                    .as_ref()
                    .and_then(|pruning| pruning.child_steps(&node, &next_action));
                let mut path = node.path.clone();
                path.push(next_action);
                let child = WitnessNode {
                    root_index: node.root_index,
                    root_action: node.root_action,
                    root_successor: node.root_successor,
                    root_events: node.root_events,
                    state: next_state,
                    events,
                    remaining_actions: None,
                    path,
                    steps,
                };
                if !visited.first_visit(&child) {
                    continue;
                }
                if partial_direct_payment_search || matches!(policy, SearchPolicy::AnyRoot { .. }) {
                    queue.push_front(child);
                } else {
                    queue.push_back(child);
                }
            } else {
                unexplored = true;
            }
        }

        if deferred.is_empty() {
            break;
        }
        // Certify each deferred root by replaying the shortest certified path
        // from its own successor; a root the replay doesn't finish is searched.
        let shortest = certified_paths
            .iter()
            .min_by_key(|path| path.len())
            .cloned();
        for node in std::mem::take(&mut deferred) {
            let Some(path) = &shortest else {
                queue.push_back(node);
                continue;
            };
            let mut current = node.state.clone();
            let mut events = node.events.clone();
            let mut certified = false;
            for action in path {
                if attempts == attempt_budget {
                    return (
                        indeterminate_batch(
                            PaymentContinuationIndeterminate::AttemptBudgetExhausted,
                            successors,
                            attempts,
                            counters,
                        ),
                        attempts,
                    );
                }
                attempts += 1;
                #[cfg(feature = "test-support")]
                if let Some(counters) = &mut counters {
                    counters.continuation_applies += 1;
                }
                let Ok(result) = apply_as_current_for_simulation(&mut current, action.clone())
                else {
                    break;
                };
                events.extend(result.events);
                if !root_present(&current, &root) {
                    certified = finalized_root_matches(&current, &root, &baseline, &events);
                    break;
                }
                if !matches!(
                    classify_payment_continuation(&current),
                    PaymentContinuationState::Affiliated(ref current_root) if current_root == &root
                ) {
                    break;
                }
            }
            if certified {
                successors[node.root_index] = Some(AcceptedPaymentSuccessor {
                    action: node.root_action,
                    state: node.root_successor,
                    step: PaymentContinuationStep::Continues,
                    trace: WitnessedStepTrace {
                        events: node.root_events,
                        deferred_triggers_before: state.deferred_triggers.len(),
                    },
                });
            } else {
                queue.push_back(node);
            }
        }
    }

    #[cfg(feature = "test-support")]
    if let Some(counters) = &mut counters {
        counters.total_attempts = attempts;
    }
    let status = if partial_direct_payment_search {
        PaymentContinuationBatchStatus::Indeterminate(
            PaymentContinuationIndeterminate::PartialDirectPaymentSearch,
        )
    } else if unexplored && matches!(policy, SearchPolicy::AnyRoot { .. }) {
        PaymentContinuationBatchStatus::Indeterminate(
            PaymentContinuationIndeterminate::UnexploredBranch,
        )
    } else {
        PaymentContinuationBatchStatus::Complete
    };
    (PaymentContinuationBatch { status, successors }, attempts)
}

fn indeterminate_batch(
    reason: PaymentContinuationIndeterminate,
    successors: Vec<Option<AcceptedPaymentSuccessor>>,
    _attempts: usize,
    #[allow(unused_mut, unused_variables)] mut counters: Option<
        &mut PaymentContinuationWitnessCounters,
    >,
) -> PaymentContinuationBatch {
    #[cfg(feature = "test-support")]
    if let Some(counters) = &mut counters {
        counters.total_attempts = _attempts;
    }
    PaymentContinuationBatch {
        status: PaymentContinuationBatchStatus::Indeterminate(reason),
        successors,
    }
}

#[derive(Debug, Clone)]
struct WitnessNode {
    root_index: usize,
    root_action: GameAction,
    root_successor: GameState,
    /// The root step's own events (`events` accumulates the whole path).
    root_events: Vec<GameEvent>,
    state: GameState,
    events: Vec<GameEvent>,
    remaining_actions: Option<(Vec<GameAction>, usize)>,
    /// The continuation actions applied after the root action.
    path: Vec<GameAction>,
    /// When every step from the decision is pure ([`PaymentPruning`]), those
    /// steps, each activation followed by its color choice; `None` once a step
    /// isn't.
    steps: Option<Vec<Vec<GameAction>>>,
}

fn payment_action_priority(action: &GameAction) -> u8 {
    match action {
        // Convoke, Improvise, and Delve all use this engine action. It changes
        // only the announced cost and cannot create a stack object, so explore
        // it before mana-source activations that may open a priority window.
        GameAction::TapForConvoke { .. } => 0,
        _ => 1,
    }
}

impl WitnessNode {
    fn next_action(
        &mut self,
        unexplored: Option<&mut bool>,
        pruning: Option<&PaymentPruning>,
    ) -> Option<GameAction> {
        if self.remaining_actions.is_none() {
            // The reducer below remains the legality authority. Reusing the
            // raw engine candidate domain avoids first simulating every broad
            // priority candidate in `legal_actions`, only to simulate it again
            // for the payment-finalization proof.
            let mut actions: Vec<_> = candidate_actions(&self.state)
                .into_iter()
                .map(|candidate| candidate.action)
                .collect();
            if let Some(unexplored) = unexplored {
                *unexplored |= !suspend_payment_candidates_are_exhaustive(&self.state, &actions);
            }
            if let Some(pruning) = pruning.filter(|_| self.steps.is_some()) {
                actions = pruning.prune_children(&self.state, actions);
            }
            let order = ChildOrder::of(&self.state);
            actions.sort_by(|left, right| {
                payment_action_priority(left)
                    .cmp(&payment_action_priority(right))
                    .then_with(|| order.rank(left).cmp(&order.rank(right)))
                    .then_with(|| left.cmp_stable(right))
            });
            self.remaining_actions = Some((actions, 0));
        }
        let (actions, next_index) = self.remaining_actions.as_mut().unwrap();
        while *next_index < actions.len() {
            let action = actions[*next_index].clone();
            *next_index += 1;
            if !matches!(action, GameAction::CancelCast) {
                return Some(action);
            }
        }
        None
    }

    fn has_remaining_actions(&self) -> bool {
        self.remaining_actions
            .as_ref()
            .is_some_and(|(actions, next_index)| {
                actions[*next_index..]
                    .iter()
                    .any(|action| !matches!(action, GameAction::CancelCast))
            })
    }
}

#[derive(Debug, Clone)]
struct WitnessBaseline {
    pre_stack_ids: BTreeSet<ObjectId>,
    completion: CompletionBaseline,
}

#[derive(Debug, Clone)]
enum CompletionBaseline {
    Spell {
        entry_id: ObjectId,
        object_id: ObjectId,
        card_id: CardId,
        controller: PlayerId,
    },
    Activation,
    Suspend {
        source: ObjectIncarnationRef,
        payer: PlayerId,
    },
}

impl WitnessBaseline {
    fn capture(state: &GameState, root: &PaymentContinuationRoot) -> Option<Self> {
        let pre_stack_ids = state.stack.iter().map(|entry| entry.id).collect();
        let completion = match root {
            PaymentContinuationRoot::Spell {
                object_id,
                card_id,
                payer,
            } => {
                let entry = state.stack.iter().find(|entry| entry.id == *object_id)?;
                let StackEntryKind::Spell {
                    card_id: entry_card_id,
                    ability: None,
                    actual_mana_spent: 0,
                    ..
                } = &entry.kind
                else {
                    return None;
                };
                if *entry_card_id != *card_id
                    || entry.controller != *payer
                    || state.stack_paid_facts.contains_key(object_id)
                {
                    return None;
                }
                CompletionBaseline::Spell {
                    entry_id: entry.id,
                    object_id: *object_id,
                    card_id: *card_id,
                    controller: *payer,
                }
            }
            PaymentContinuationRoot::Activation { payer, .. } => state
                .pending_cast
                .as_deref()
                .or_else(|| state.pending_cast_at(PendingCastOwner::CostMove))
                .filter(|pending| pending_matches_root(pending, root))
                .and_then(|pending| pending_suspend(pending, *payer))
                .map_or(CompletionBaseline::Activation, |source| {
                    CompletionBaseline::Suspend {
                        source,
                        payer: *payer,
                    }
                }),
        };
        Some(Self {
            pre_stack_ids,
            completion,
        })
    }
}

fn finalized_root_matches(
    state: &GameState,
    root: &PaymentContinuationRoot,
    baseline: &WitnessBaseline,
    events: &[GameEvent],
) -> bool {
    // CR 104.1: a step that ends the game finalizes nothing an offer can stand
    // on, whether or not the departure moved the root's object (in a two-player
    // game it stays on the stack, CR 800.1), so such a branch makes no claim.
    if state.game_end.is_some() {
        return false;
    }
    match (&baseline.completion, root) {
        (CompletionBaseline::Suspend { source, payer }, PaymentContinuationRoot::Activation { .. }) => {
            match suspend_cost_destination(state, *source) {
                Some(Zone::Exile) => events.iter().any(|event| matches!(event,
                    GameEvent::CounterAdded { object_id, counter_type: CounterType::Time, actor, .. }
                        if *object_id == source.object_id && actor == payer
                )),
                Some(_) => true,
                None => false,
            }
        }
        (
            CompletionBaseline::Spell {
                entry_id,
                object_id,
                card_id,
                controller,
            },
            PaymentContinuationRoot::Spell { .. },
        ) => {
            let Some(entry) = state.stack.iter().find(|entry| entry.id == *entry_id) else {
                return false;
            };
            let StackEntryKind::Spell {
                card_id: entry_card_id,
                actual_mana_spent: entry_spent,
                ..
            } = &entry.kind
            else {
                return false;
            };
            let Some(paid) = state.stack_paid_facts.get(object_id) else {
                return false;
            };
            *entry_card_id == *card_id
                && entry.controller == *controller
                && *entry_spent == paid.actual_mana_spent
                && events.iter().any(|event| {
                    matches!(
                        event,
                        GameEvent::SpellCast {
                            card_id: event_card_id,
                            controller: event_controller,
                            object_id: event_object_id,
                            ..
                        } if *event_card_id == *card_id
                            && *event_controller == *controller
                            && *event_object_id == *object_id
                    )
                })
        }
        (
            CompletionBaseline::Activation,
            PaymentContinuationRoot::Activation {
                source_id,
                ability_index,
                payer,
            },
        ) => {
            state.stack.iter().any(|entry| {
                !baseline.pre_stack_ids.contains(&entry.id)
                    && entry.source_id == *source_id
                    && entry.controller == *payer
                    && matches!(
                        &entry.kind,
                        StackEntryKind::ActivatedAbility {
                            source_id: entry_source_id,
                            ability,
                        } if *entry_source_id == *source_id
                            && ability.ability_index == Some(*ability_index)
                    )
            }) && events.iter().any(|event| {
                matches!(
                    event,
                    GameEvent::AbilityActivated {
                        player_id,
                        source_id: event_source_id,
                        kind,
                        ..
                    } if *player_id == *payer
                        && *event_source_id == *source_id
                        // CR 605.3b: a mana activation of the same source is not
                        // the paid activation landing on the stack.
                        && *kind != crate::types::events::ActivatedAbilityKind::Mana
                )
            })
        }
        _ => false,
    }
}

fn classify_global_root(state: &GameState, payer: PlayerId) -> PaymentContinuationState {
    match root_from_global(state, payer) {
        Ok(root) => PaymentContinuationState::Affiliated(root),
        Err(reason) => PaymentContinuationState::UnsupportedAffiliated(reason),
    }
}

fn classify_pending_mana_ability(
    state: &GameState,
    pending: &PendingManaAbility,
) -> PaymentContinuationState {
    match root_from_pending_mana_ability(state, pending) {
        Ok(Some(root)) => PaymentContinuationState::Affiliated(root),
        Ok(None) => PaymentContinuationState::NotAffiliated,
        Err(reason) => PaymentContinuationState::UnsupportedAffiliated(reason),
    }
}

fn classify_parked_cost_move_root(state: &GameState) -> PaymentContinuationState {
    let Some(resume) = state.pending_cost_move_resume.as_ref() else {
        return PaymentContinuationState::NotAffiliated;
    };
    match resume {
        PendingCostMoveResume::ManaAbilityPayment { pending, cursor } => {
            match root_from_pending_mana_and_cursor(state, pending, cursor) {
                Ok(Some(root)) => PaymentContinuationState::Affiliated(root),
                Ok(None) => PaymentContinuationState::NotAffiliated,
                Err(reason) => PaymentContinuationState::UnsupportedAffiliated(reason),
            }
        }
        PendingCostMoveResume::CollectEvidencePayment { resume, .. } => match resume.as_ref() {
            CollectEvidenceResume::ManaAbility {
                pending_mana_ability,
            } => classify_pending_mana_ability(state, pending_mana_ability),
            CollectEvidenceResume::Casting { .. } | CollectEvidenceResume::Effect { .. } | CollectEvidenceResume::Resolution { .. } => {
                PaymentContinuationState::NotAffiliated
            }
        },
        PendingCostMoveResume::Cast {
            player, pending: Some(pending), completion: PendingCostMoveCompletion::FinishPending,
            destination: Zone::Exile, chosen, ..
        } if chosen.as_slice() == [pending.object_id] && pending_suspend(pending, *player).is_some() =>
            PaymentContinuationState::Affiliated(root_from_pending_cast(pending, *player)),
        // CR 601.2h: a Delve commit parked mid-exile still owns the cast's payment root.
        PendingCostMoveResume::Cast {
            pending: Some(pending),
            player,
            completion: PendingCostMoveCompletion::FinalizeDelvedCast { .. },
            ..
        } => PaymentContinuationState::Affiliated(root_from_pending_cast(pending, *player)),
        // CR 602.2b: The parked mill leg retains the announced activation's
        // serialized payment root until the replacement choice completes.
        PendingCostMoveResume::ActivationMillPayment { player, pending } => {
            PaymentContinuationState::Affiliated(root_from_pending_cast(pending, *player))
        }
        // CR 602.2b + CR 616.1: a counter-cost removal paused on a replacement
        // choice retains its attached cast or activation's payment root.
        PendingCostMoveResume::CounterCostRemovalPayment {
            player,
            pending: Some(pending),
            ..
        } => PaymentContinuationState::Affiliated(root_from_pending_cast(pending, *player)),
        // These are distinct cost/resolution continuations. They intentionally
        // retain their existing policies rather than being misidentified from a
        // coincidental PendingCast elsewhere in state.
        PendingCostMoveResume::SacrificeForCost { pending: Some(pending), player, .. } => {
            PaymentContinuationState::Affiliated(root_from_pending_cast(pending, *player))
        }
        PendingCostMoveResume::Cast { .. }
        | PendingCostMoveResume::SacrificeForCost { pending: None, .. }
        | PendingCostMoveResume::CounterCostRemovalPayment { pending: None, .. }
        | PendingCostMoveResume::WardSacrificePayment { .. }
        | PendingCostMoveResume::ReplacementMayCost { .. }
        | PendingCostMoveResume::ReplacementMayCostInnerChoice { .. }
        | PendingCostMoveResume::Foretell { .. }
        | PendingCostMoveResume::UnlessBouncePayment { .. }
        | PendingCostMoveResume::CounterAdditionUnlessPayment { .. }
        // CR 701.9b: a parked random unless-discard holds no pending cast and
        // no mana-ability cursor — the game picks the cards with no player
        // input — so like its counter-addition sibling it affiliates with no
        // payment-continuation root.
        | PendingCostMoveResume::ChosenDiscardUnlessPayment(..)
        | PendingCostMoveResume::RandomDiscardUnlessPayment(..)
        | PendingCostMoveResume::PlayerScopeUnlessSettlement(..)
        | PendingCostMoveResume::LoyaltyActivation { .. }
        | PendingCostMoveResume::TurnFaceUpCostMove { .. } => {
            PaymentContinuationState::NotAffiliated
        }
    }
}

/// Classify a parked `DeferredLifeCostResume` root.
///
/// A `Cast` root may be parked on a prompt answered by a non-payer (the
/// recipient of a life-gain cost, CR 616.1). It is still `Affiliated` with the
/// payer's root: the witness applies the non-payer's candidates as the current
/// actor and accepts those that finalize the root. Unlike `ManaRoot`, no
/// `PayerMismatch` is raised, because the non-payer's decision is part of
/// completing the payer's cost. Pinned by `invigorate_alternative_cost::v9c_*`.
fn classify_deferred_life_root(
    state: &GameState,
    deferred: &DeferredLifeCostResume,
) -> PaymentContinuationState {
    match deferred {
        DeferredLifeCostResume::Cast {
            player,
            pending: Some(pending),
            ..
        } => PaymentContinuationState::Affiliated(root_from_pending_cast(pending, *player)),
        DeferredLifeCostResume::Cast { pending: None, .. } => {
            PaymentContinuationState::UnsupportedAffiliated(
                PaymentContinuationUnsupported::MissingPendingCast,
            )
        }
        DeferredLifeCostResume::ManaRoot { player, resume, .. } => match resume.as_ref() {
            ManaAbilityResume::ManaPayment {
                outer_player: Some(outer_player),
                ..
            } if outer_player == player => classify_global_root(state, *player),
            ManaAbilityResume::ManaPayment { .. } => {
                PaymentContinuationState::UnsupportedAffiliated(
                    PaymentContinuationUnsupported::PayerMismatch,
                )
            }
            ManaAbilityResume::ManaSourceSelection {
                player: selection_player,
                ..
            } if selection_player == player => classify_global_root(state, *player),
            ManaAbilityResume::ManaSourceSelection { .. } => {
                PaymentContinuationState::UnsupportedAffiliated(
                    PaymentContinuationUnsupported::PayerMismatch,
                )
            }
            ManaAbilityResume::ManaAbilityManaPayment {
                pending_mana_ability,
            } => classify_pending_mana_ability(state, pending_mana_ability),
            ManaAbilityResume::PhyrexianCastPayment { .. }
            | ManaAbilityResume::FinalizePendingManaPayment { .. } => {
                PaymentContinuationState::UnsupportedAffiliated(
                    PaymentContinuationUnsupported::UnsupportedDeferredManaRoot,
                )
            }
            ManaAbilityResume::Priority
            | ManaAbilityResume::CompanionToHand { .. }
            | ManaAbilityResume::PlanarDieRoll { .. }
            | ManaAbilityResume::EndContinuousEffect { .. }
            | ManaAbilityResume::RoomUnlock { .. }
            | ManaAbilityResume::Foretell { .. }
            | ManaAbilityResume::TurnFaceUp { .. }
            | ManaAbilityResume::UnlessPayment { .. }
            | ManaAbilityResume::OptionalEffectPayment { .. }
            | ManaAbilityResume::CombatTaxPayment { .. }
            | ManaAbilityResume::EffectPayCost { .. } => PaymentContinuationState::NotAffiliated,
        },
        DeferredLifeCostResume::PayAmount { .. } | DeferredLifeCostResume::TurnFaceUp { .. } => {
            PaymentContinuationState::NotAffiliated
        }
    }
}

fn root_from_global(
    state: &GameState,
    payer: PlayerId,
) -> Result<PaymentContinuationRoot, PaymentContinuationUnsupported> {
    state
        .pending_cast
        .as_deref()
        .map(|pending| root_from_pending_cast(pending, payer))
        .ok_or(PaymentContinuationUnsupported::MissingPendingCast)
}

fn root_from_pending_cast(pending: &PendingCast, payer: PlayerId) -> PaymentContinuationRoot {
    match pending.activation_ability_index {
        Some(ability_index) => PaymentContinuationRoot::Activation {
            source_id: pending.object_id,
            ability_index,
            payer,
        },
        None => PaymentContinuationRoot::Spell {
            object_id: pending.object_id,
            card_id: pending.card_id,
            payer,
        },
    }
}

fn root_from_pending_mana_ability(
    state: &GameState,
    pending: &PendingManaAbility,
) -> Result<Option<PaymentContinuationRoot>, PaymentContinuationUnsupported> {
    let mut root = None;
    record_root_from_resume(state, &pending.resume, &mut root)?;
    if let Some(resume) = pending.cost_move_resume.as_ref() {
        record_root_from_resume(state, resume, &mut root)?;
    }
    Ok(root)
}

fn root_from_pending_mana_and_cursor(
    state: &GameState,
    pending: &PendingManaAbility,
    cursor: &ManaAbilityCostCursor,
) -> Result<Option<PaymentContinuationRoot>, PaymentContinuationUnsupported> {
    let mut root = root_from_pending_mana_ability(state, pending)?;
    record_root_from_cursor(state, cursor, &mut root)?;
    Ok(root)
}

fn record_root_from_cursor(
    state: &GameState,
    cursor: &ManaAbilityCostCursor,
    root: &mut Option<PaymentContinuationRoot>,
) -> Result<(), PaymentContinuationUnsupported> {
    let Some(parent) = cursor.parent.as_deref() else {
        return Ok(());
    };
    let parent_root = root_from_pending_mana_ability(state, &parent.pending)?;
    merge_root(root, parent_root)?;
    record_root_from_cursor(state, &parent.cursor, root)
}

fn record_root_from_resume(
    state: &GameState,
    resume: &ManaAbilityResume,
    root: &mut Option<PaymentContinuationRoot>,
) -> Result<(), PaymentContinuationUnsupported> {
    let next = match resume {
        ManaAbilityResume::ManaPayment {
            outer_player: Some(payer),
            ..
        } => Some(root_from_global(state, *payer)?),
        ManaAbilityResume::ManaPayment {
            outer_player: None, ..
        } => return Err(PaymentContinuationUnsupported::MissingOuterPayer),
        ManaAbilityResume::ManaSourceSelection { player, .. } => {
            Some(root_from_global(state, *player)?)
        }
        ManaAbilityResume::PhyrexianCastPayment { caster, .. } => {
            Some(root_from_global(state, *caster)?)
        }
        ManaAbilityResume::FinalizePendingManaPayment { player } => {
            Some(root_from_global(state, *player)?)
        }
        // The outer mana ability's own root, if it pays a cast.
        ManaAbilityResume::ManaAbilityManaPayment {
            pending_mana_ability,
        } => root_from_pending_mana_ability(state, pending_mana_ability)?,
        // Special actions and effect payments are not a CAST's payment root:
        // they carry their own typed continuation and never resume into a
        // pending cast (CR 116.1 — a special action does not use the stack).
        ManaAbilityResume::Priority
        | ManaAbilityResume::CompanionToHand { .. }
        | ManaAbilityResume::PlanarDieRoll { .. }
        | ManaAbilityResume::EndContinuousEffect { .. }
        | ManaAbilityResume::RoomUnlock { .. }
        | ManaAbilityResume::Foretell { .. }
        | ManaAbilityResume::TurnFaceUp { .. }
        | ManaAbilityResume::UnlessPayment { .. }
        | ManaAbilityResume::OptionalEffectPayment { .. }
        | ManaAbilityResume::CombatTaxPayment { .. }
        | ManaAbilityResume::EffectPayCost { .. } => None,
    };
    merge_root(root, next)
}

fn merge_root(
    existing: &mut Option<PaymentContinuationRoot>,
    next: Option<PaymentContinuationRoot>,
) -> Result<(), PaymentContinuationUnsupported> {
    let Some(next) = next else {
        return Ok(());
    };
    if let Some(existing) = existing {
        if *existing != next {
            return Err(PaymentContinuationUnsupported::RootMismatch);
        }
    } else {
        *existing = Some(next);
    }
    Ok(())
}

fn root_present(state: &GameState, root: &PaymentContinuationRoot) -> bool {
    state
        .pending_cast
        .as_deref()
        .is_some_and(|pending| pending_matches_root(pending, root))
        || state
            .waiting_for
            .pending_cast_ref()
            .is_some_and(|pending| pending_matches_root(pending, root))
        || waiting_for_contains_root(&state.waiting_for, root)
        || pending_cost_move_contains_root(state.pending_cost_move_resume.as_ref(), root)
        || deferred_life_contains_root(state.pending_deferred_life_cost_resume.as_ref(), root)
}

fn waiting_for_contains_root(waiting_for: &WaitingFor, root: &PaymentContinuationRoot) -> bool {
    match waiting_for {
        WaitingFor::NamedChoice {
            source:
                Some(NamedChoiceSource {
                    pending_mana_ability: Some(mana_ability),
                    ..
                }),
            ..
        }
        | WaitingFor::PayCost {
            resume: CostResume::ManaAbility { mana_ability },
            ..
        }
        | WaitingFor::PayManaAbilityMana {
            pending_mana_ability: mana_ability,
            ..
        }
        | WaitingFor::ManaAbilityManaPayment {
            pending_mana_ability: mana_ability,
            ..
        }
        | WaitingFor::PayAmountChoice {
            pending_mana_ability: Some(mana_ability),
            ..
        }
        | WaitingFor::RevealChoice {
            pending_mana_ability: Some(mana_ability),
            ..
        } => pending_mana_contains_root(mana_ability, root),
        WaitingFor::ChooseManaColor {
            context: ManaChoiceContext::ManaAbility(mana_ability),
            ..
        } => pending_mana_contains_root(mana_ability, root),
        WaitingFor::CollectEvidenceChoice { resume, .. } => match resume.as_ref() {
            CollectEvidenceResume::Casting { pending_cast, .. } => {
                pending_matches_root(pending_cast, root)
            }
            CollectEvidenceResume::ManaAbility {
                pending_mana_ability,
            } => pending_mana_contains_root(pending_mana_ability, root),
            CollectEvidenceResume::Effect { .. } | CollectEvidenceResume::Resolution { .. } => {
                false
            }
        },
        _ => false,
    }
}

fn pending_cost_move_contains_root(
    resume: Option<&PendingCostMoveResume>,
    root: &PaymentContinuationRoot,
) -> bool {
    match resume {
        Some(PendingCostMoveResume::Cast {
            pending: Some(pending),
            ..
        }) => pending_matches_root(pending, root),
        Some(PendingCostMoveResume::SacrificeForCost { pending: Some(pending), .. }) => {
            pending_matches_root(pending, root)
        }
        Some(PendingCostMoveResume::ManaAbilityPayment { pending, cursor }) => {
            pending_mana_contains_root(pending, root) || cursor_contains_root(cursor, root)
        }
        Some(PendingCostMoveResume::ActivationMillPayment { pending, .. }) => {
            pending_matches_root(pending, root)
        }
        Some(PendingCostMoveResume::CounterCostRemovalPayment {
            pending: Some(pending),
            ..
        }) => pending_matches_root(pending, root),
        Some(PendingCostMoveResume::CollectEvidencePayment { resume, .. }) => match resume.as_ref()
        {
            CollectEvidenceResume::Casting { pending_cast, .. } => {
                pending_matches_root(pending_cast, root)
            }
            CollectEvidenceResume::ManaAbility {
                pending_mana_ability,
            } => pending_mana_contains_root(pending_mana_ability, root),
            CollectEvidenceResume::Effect { .. } | CollectEvidenceResume::Resolution { .. } => false,
        },
        Some(PendingCostMoveResume::Cast { pending: None, .. })
        | Some(PendingCostMoveResume::SacrificeForCost { pending: None, .. })
        | Some(PendingCostMoveResume::CounterCostRemovalPayment { pending: None, .. })
        | Some(PendingCostMoveResume::WardSacrificePayment { .. })
        | Some(PendingCostMoveResume::ReplacementMayCost { .. })
        | Some(PendingCostMoveResume::ReplacementMayCostInnerChoice { .. })
        | Some(PendingCostMoveResume::Foretell { .. })
        | Some(PendingCostMoveResume::UnlessBouncePayment { .. })
        | Some(PendingCostMoveResume::CounterAdditionUnlessPayment { .. })
        // CR 701.9b: holds no pending cast, so it can contain no root.
        | Some(PendingCostMoveResume::ChosenDiscardUnlessPayment(..))
        | Some(PendingCostMoveResume::RandomDiscardUnlessPayment(..))
        | Some(PendingCostMoveResume::PlayerScopeUnlessSettlement(..))
        | Some(PendingCostMoveResume::LoyaltyActivation { .. })
        | Some(PendingCostMoveResume::TurnFaceUpCostMove { .. })
        | None => false,
    }
}

fn deferred_life_contains_root(
    deferred: Option<&DeferredLifeCostResume>,
    root: &PaymentContinuationRoot,
) -> bool {
    matches!(
        deferred,
        Some(DeferredLifeCostResume::Cast {
            pending: Some(pending),
            ..
        }) if pending_matches_root(pending, root)
    )
}

fn pending_mana_contains_root(
    pending: &PendingManaAbility,
    root: &PaymentContinuationRoot,
) -> bool {
    mana_resume_matches_root(&pending.resume, root)
        || pending
            .cost_move_resume
            .as_ref()
            .is_some_and(|resume| mana_resume_matches_root(resume, root))
}

fn cursor_contains_root(cursor: &ManaAbilityCostCursor, root: &PaymentContinuationRoot) -> bool {
    cursor.parent.as_deref().is_some_and(|parent| {
        pending_mana_contains_root(&parent.pending, root)
            || cursor_contains_root(&parent.cursor, root)
    })
}

fn mana_resume_matches_root(resume: &ManaAbilityResume, root: &PaymentContinuationRoot) -> bool {
    match (resume, root) {
        (
            ManaAbilityResume::ManaPayment {
                outer_player: Some(player),
                ..
            },
            PaymentContinuationRoot::Spell { payer, .. }
            | PaymentContinuationRoot::Activation { payer, .. },
        ) => player == payer,
        (
            ManaAbilityResume::PhyrexianCastPayment { caster, .. },
            PaymentContinuationRoot::Spell { payer, .. }
            | PaymentContinuationRoot::Activation { payer, .. },
        ) => caster == payer,
        (
            ManaAbilityResume::FinalizePendingManaPayment { player },
            PaymentContinuationRoot::Spell { payer, .. }
            | PaymentContinuationRoot::Activation { payer, .. },
        ) => player == payer,
        (
            ManaAbilityResume::ManaAbilityManaPayment {
                pending_mana_ability,
            },
            root,
        ) => pending_mana_contains_root(pending_mana_ability, root),
        _ => false,
    }
}

fn pending_matches_root(pending: &PendingCast, root: &PaymentContinuationRoot) -> bool {
    match root {
        PaymentContinuationRoot::Spell {
            object_id, card_id, ..
        } => {
            pending.activation_ability_index.is_none()
                && pending.object_id == *object_id
                && pending.card_id == *card_id
        }
        PaymentContinuationRoot::Activation {
            source_id,
            ability_index,
            ..
        } => {
            pending.object_id == *source_id
                && pending.activation_ability_index == Some(*ability_index)
        }
    }
}

/// What a payment search may assume about the mana its steps add, read once
/// from the decision's state. [`PaymentPruning::capture`] checks every
/// assumption the pruning rests on; any doubt leaves the search exhaustive.
///
/// A step is *pure* when it activates a mana ability whose only cost is `{T}`,
/// whose only effect adds a fixed amount of mana that reads nothing outside
/// its source, that has no condition or activation restriction, and that
/// nothing watches (or its color choice that finishes such an activation). A
/// pure step only taps its own source and adds to its controller's mana pool:
/// no object changes zones and no count another source reads changes, so pure
/// steps commute, and one whose mana can pay nothing still owed can be dropped
/// from any path that finalizes the payment: the path without it finalizes
/// too.
#[derive(Debug, Clone)]
struct PaymentPruning {
    payer: PlayerId,
    /// CR 107.4a + CR 107.4e: the mana types that can pay a symbol of the
    /// locked spell cost or a mana symbol in the cost of one of the payer's
    /// mana abilities. Neither holds a generic symbol, or there would be no
    /// pruning: any mana pays generic mana (CR 107.4b).
    useful: Vec<ManaType>,
    /// The mana the locked cost takes, when each of its symbols takes exactly
    /// one mana and nothing but mana pays any of them.
    owed: Option<u32>,
}

impl PaymentPruning {
    /// The pruning assumptions for the spell payment at `state`, or `None` when
    /// one fails:
    /// - the decision is the ordinary mana window of a spell's cast, paid by
    ///   its caster alone, with no tap-payment mode (Convoke, Improvise,
    ///   Delve: CR 702.51a, CR 702.126a, CR 702.66a) and no permission to
    ///   spend mana as though it were another type (CR 609.4b);
    /// - the locked cost has no generic part and no symbol other than colored,
    ///   colorless, hybrid, and Phyrexian ones (CR 107.4);
    /// - no replacement effect modifies mana production (CR 106.12b +
    ///   CR 614.1a), and no trigger watches tapping or mana (CR 106.12a +
    ///   CR 605.1b + CR 701.26a), on the battlefield, in the command zone, or
    ///   as a delayed trigger;
    /// - nothing reads unspent mana (CR 106.4); no static ability of any mode
    ///   and no continuous effect has a condition, reads whether a permanent
    ///   is tapped in any filter or value it carries, or ends on a tap or mana
    ///   event (CR 110.5a + CR 611.2a + CR 611.2b + CR 611.3a), so tapping a
    ///   source and adding mana change no characteristic, ability, or
    ///   permission;
    /// - each of the payer's mana abilities adds a fixed amount of mana and
    ///   nothing else, with no condition and no restriction a pure step can
    ///   change (CR 602.5), and pays only with `{T}`, sacrificing its own
    ///   source, discards, life, and mana that has no generic part, so tapping
    ///   a source or adding mana changes no other activation's cost, amount,
    ///   or legality.
    fn capture(state: &GameState, root: &PaymentContinuationRoot) -> Option<Self> {
        let PaymentContinuationRoot::Spell {
            object_id, payer, ..
        } = root
        else {
            return None;
        };
        if state.pending_deferred_life_cost_resume.is_some()
            || state.pending_cost_move_resume.is_some()
            || !pruning_window(state, *payer)
        {
            return None;
        }
        let pending = state.pending_cast.as_deref()?;
        if pending.object_id != *object_id
            || pending.activation_ability_index.is_some()
            || !matches!(
                pending.assist_state,
                AssistState::NotOffered | AssistState::Offered
            )
            || crate::game::casting::spell_has_delve_payment_for(
                state,
                *payer,
                pending.object_id,
                pending.casting_variant == CastingVariant::Fuse,
            )
            || crate::game::casting::pending_cast_has_mana_spend_permission(state, *payer)
        {
            return None;
        }
        let ManaCost::Cost { shards, generic: 0 } = &pending.cost else {
            return None;
        };
        let mut useful = Vec::new();
        for shard in shards {
            add_shard_mana_types(*shard, &mut useful)?;
        }
        if mana_observed_or_replaced(state)
            || crate::game::mana_payment::has_unspent_mana_continuous_effects(state)
            || continuous_effects_read_tap_state(state)
        {
            return None;
        }
        for &id in &state.battlefield {
            let Some(object) = state.objects.get(&id) else {
                continue;
            };
            if object.controller != *payer {
                continue;
            }
            for ability in object.abilities.iter().filter(|ability| {
                ability.kind == AbilityKind::Activated
                    && crate::types::ability::is_mana_ability(ability)
            }) {
                if !mana_ability_ignores_pure_steps(ability) {
                    return None;
                }
                if let Some(cost) = &ability.cost {
                    add_activation_cost_mana_types(cost, &mut useful)?;
                }
            }
        }
        let owed = (shards.iter().all(|shard| {
            !crate::game::mana_payment::is_native_phyrexian_shard(*shard)
                && !matches!(
                    crate::game::mana_payment::shard_to_mana_type(*shard),
                    ShardRequirement::HybridPhyrexian(..)
                )
        }) && crate::game::static_abilities::player_life_payment_colors(state, *payer)
            .is_empty())
        .then_some(shards.len() as u32);
        Some(Self {
            payer: *payer,
            useful,
            owed,
        })
    }

    fn useful(&self, types: &[ManaType]) -> bool {
        types
            .iter()
            .any(|mana_type| self.useful.contains(mana_type))
    }

    /// The children of a node on a pure path, less those that cannot help:
    /// none at all when even every useful mana the payer could still make
    /// falls short of the cost (CR 601.2h: partial payments are not allowed);
    /// otherwise every pure step whose mana can pay nothing still owed, every
    /// color choice of such mana (CR 106.1b + CR 107.4a).
    fn prune_children(&self, state: &GameState, actions: Vec<GameAction>) -> Vec<GameAction> {
        if !pruning_window(state, self.payer) {
            return actions;
        }
        if matches!(state.waiting_for, WaitingFor::ManaPayment { .. })
            && self
                .owed
                .zip(self.useful_supply(state))
                .is_some_and(|(owed, supply)| supply < owed)
        {
            return Vec::new();
        }
        actions
            .into_iter()
            .filter(|action| match action {
                GameAction::ChooseManaColor { choice, .. } => {
                    self.useful(&mana_choice_types(choice))
                }
                _ => pure_step_mana_types(state, self.payer, action)
                    .is_none_or(|types| self.useful(&types)),
            })
            .collect()
    }

    /// An upper bound on the useful mana the payer can have: the useful mana
    /// in their pool, and for each of their untapped sources the most its
    /// `{T}` abilities could add (CR 118.3: they share the one tap), counting
    /// only abilities that can add a useful type. `None` when a mana ability
    /// costs anything but `{T}` (it may be activated again, or its sacrifice
    /// may trigger more mana) or adds an amount that isn't fixed.
    fn useful_supply(&self, state: &GameState) -> Option<u32> {
        let player = state.players.iter().find(|seat| seat.id == self.payer)?;
        let mut supply = player
            .mana_pool
            .count_where(|unit| self.useful.contains(&unit.color)) as u32;
        for &id in &state.battlefield {
            let Some(object) = state.objects.get(&id) else {
                continue;
            };
            if object.controller != self.payer {
                continue;
            }
            // CR 305.6: a land of a basic land type has its intrinsic ability.
            let mut most_from_tap = u32::from(
                object.card_types.core_types.contains(&CoreType::Land)
                    && object.card_types.subtypes.iter().any(|subtype| {
                        crate::game::mana_payment::land_subtype_to_mana_type(subtype)
                            .is_some_and(|mana_type| self.useful.contains(&mana_type))
                    }),
            );
            for ability in object.abilities.iter().filter(|ability| {
                ability.kind == AbilityKind::Activated
                    && crate::types::ability::is_mana_ability(ability)
            }) {
                let Effect::Mana { produced, .. } = &*ability.effect else {
                    return None;
                };
                if !matches!(ability.cost, Some(AbilityCost::Tap))
                    || ability.sub_ability.is_some()
                    || ability.else_ability.is_some()
                {
                    return None;
                }
                let count = fixed_mana_count(produced)?;
                let types = crate::game::mana_sources::mana_options_from_production(
                    state, self.payer, id, produced,
                );
                if !self.useful(&types) {
                    continue;
                }
                most_from_tap = most_from_tap.max(count);
            }
            if !object.tapped {
                supply += most_from_tap;
            }
        }
        Some(supply)
    }

    /// Whether every mana ability of `action`'s source is pure and adds no
    /// useful mana, so the source can never help pay: tapping it changes
    /// nothing the payment depends on.
    fn source_is_dead(&self, state: &GameState, action: &GameAction) -> bool {
        let source = match action {
            GameAction::TapLandForMana { selection } => selection.source.object_id,
            GameAction::ActivateAbility { source_id, .. } => *source_id,
            _ => return false,
        };
        let Some(object) = state.objects.get(&source) else {
            return false;
        };
        if pure_step_mana_types(state, self.payer, action).is_none() {
            return false;
        }
        let intrinsic: Vec<ManaType> = if object.card_types.core_types.contains(&CoreType::Land) {
            object
                .card_types
                .subtypes
                .iter()
                .filter_map(|subtype| crate::game::mana_payment::land_subtype_to_mana_type(subtype))
                .collect()
        } else {
            Vec::new()
        };
        !self.useful(&intrinsic)
            && object
                .abilities
                .iter()
                .filter(|ability| {
                    ability.kind == AbilityKind::Activated
                        && crate::types::ability::is_mana_ability(ability)
                })
                .all(|ability| {
                    pure_mana_ability(object, ability)
                        && match &*ability.effect {
                            Effect::Mana { produced, .. } => !self.useful(
                                &crate::game::mana_sources::mana_options_from_production(
                                    state, self.payer, source, produced,
                                ),
                            ),
                            _ => false,
                        }
                })
    }
}

/// The payment windows pruning reads: the spell's own mana window, and a color
/// choice of a mana ability activated in it.
fn pruning_window(state: &GameState, payer: PlayerId) -> bool {
    match &state.waiting_for {
        WaitingFor::ManaPayment {
            player,
            convoke_mode: None,
        } => *player == payer,
        WaitingFor::ChooseManaColor {
            player,
            context: ManaChoiceContext::ManaAbility(pending),
            ..
        } => {
            *player == payer
                && pending.player == payer
                && matches!(
                    pending.resume,
                    ManaAbilityResume::ManaPayment {
                        convoke_mode: None,
                        ..
                    }
                )
        }
        _ => false,
    }
}

/// CR 106.12a + CR 106.12b + CR 605.1b + CR 614.1a: whether anything can
/// change what activating a mana ability does: a replacement effect that may
/// modify mana production (wherever the engine's own lookup finds one), or a
/// trigger that watches tapping or mana, on a permanent, in the command zone,
/// or as a delayed trigger.
fn mana_observed_or_replaced(state: &GameState) -> bool {
    let watches = |trigger: &crate::types::ability::TriggerDefinition| {
        crate::game::mana_sources::trigger_mode_observes_mana_activation(&trigger.mode)
    };
    state
        .battlefield
        .iter()
        .chain(state.command_zone.iter())
        .filter_map(|id| state.objects.get(id))
        .any(|object| {
            object
                .trigger_definitions
                .iter_all()
                .any(|entry| watches(entry.definition()))
        })
        || crate::game::replacement::produced_mana_may_be_replaced(state)
        || state
            .delayed_triggers
            .iter()
            .any(|delayed| match &delayed.condition {
                DelayedTriggerCondition::WheneverEvent { trigger, .. } => watches(trigger),
                DelayedTriggerCondition::WhenNextEvent {
                    trigger,
                    or_trigger,
                    ..
                } => watches(trigger) || or_trigger.as_deref().is_some_and(watches),
                _ => false,
            })
}

/// CR 110.5a + CR 611.2b + CR 611.3a: whether a continuous effect or a static
/// ability could change as a permanent becomes tapped: one with a condition
/// (conditions aren't inspected, so any one counts), an effect lasting until a
/// tap or mana event, or one with a filter or value that reads tapped status
/// in its affected objects, its mode, or its modifications.
fn continuous_effects_read_tap_state(state: &GameState) -> bool {
    // CR 113.6 + CR 604.1: every static ability that functions where its
    // object is, of any mode.
    state.objects.values().any(|object| {
        object.static_definitions.iter_all().any(|definition| {
            crate::game::functioning_abilities::static_functions_in_zone(object, definition)
                && static_definition_reads_tap_state(definition)
        })
    }) || state
        .transient_continuous_effects
        .iter()
        .any(transient_effect_reads_tap_state)
}

fn reads_tapped_status(node: FilterGrammarNode<'_>) -> bool {
    matches!(
        node,
        FilterGrammarNode::Prop(FilterProp::Tapped | FilterProp::Untapped)
    )
}

fn filter_reads_tap_state(filter: &TargetFilter) -> bool {
    filter_grammar_any(filter, &reads_tapped_status)
}

fn quantity_reads_tap_state(value: &QuantityExpr) -> bool {
    quantity_expr_grammar_any(value, &reads_tapped_status)
}

fn transient_effect_reads_tap_state(effect: &TransientContinuousEffect) -> bool {
    let TransientContinuousEffect {
        duration,
        affected,
        modifications,
        // Read with the duration through the gate conditions below.
        condition: _,
        // Identities, bindings, timestamps, and labels.
        id: _,
        source_id: _,
        controller: _,
        timestamp: _,
        affected_recipient: _,
        duration_subject: _,
        duration_event_source: _,
        end_permission: _,
        granting_object: _,
        source_name: _,
        bound_actor: _,
    } = effect;
    // CR 611.2a: an effect lasting until a tap or mana event ends as a pure
    // step happens.
    let ends_on_tap_or_mana = match duration {
        Duration::UntilEvent { event } => {
            crate::game::mana_sources::trigger_mode_observes_mana_activation(&event.mode)
        }
        // A gate condition, read through `transient_gate_conditions`.
        Duration::ForAsLongAs { condition: _ } => false,
        Duration::UntilEndOfTurn
        | Duration::UntilEndOfCombat
        | Duration::UntilNextTurnOf { player: _ }
        | Duration::UntilEndOfNextTurnOf { player: _ }
        | Duration::UntilEndOfGrantedTurn { turn: _ }
        | Duration::UntilHostLeavesPlay
        | Duration::WhileHostOnBattlefield
        | Duration::WhileControllingHost
        | Duration::UntilNextStepOf { step: _, player: _ }
        | Duration::UntilSourceExilesAnotherCard
        | Duration::UntilOpponentBecomesMonarch
        | Duration::Permanent => false,
    };
    // CR 611.2b + CR 611.3a: a "for as long as" duration and a retained
    // static condition both gate the effect.
    ends_on_tap_or_mana
        || crate::game::layers::transient_gate_conditions(effect)
            .next()
            .is_some()
        || filter_reads_tap_state(affected)
        || modifications.iter().any(modification_reads_tap_state)
}

fn static_definition_reads_tap_state(definition: &StaticDefinition) -> bool {
    let StaticDefinition {
        mode,
        affected,
        modifications,
        condition,
        per_player_condition,
        // CR 508.1c: where a creature may attack, never read in a payment, and
        // no variant holds a filter.
        attack_defended: _,
        // Players named by controller, zones, flags, labels, and identities.
        bypass_beneficiary: _,
        bound_actor: _,
        affected_zone: _,
        effect_zone: _,
        active_zones: _,
        characteristic_defining: _,
        description: _,
        source_controller: _,
        source_object: _,
        protection_does_not_remove: _,
        room_door: _,
        granting_object: _,
        origin: _,
    } = definition;
    condition.is_some()
        || per_player_condition.is_some()
        || affected.as_ref().is_some_and(filter_reads_tap_state)
        || static_mode_reads_tap_state(mode)
        || modifications.iter().any(modification_reads_tap_state)
}

/// Whether a static ability's mode carries a filter or value that reads
/// tapped status. Costs to cast a spell are read nowhere in this payment: the
/// spell's own total cost is locked in (CR 601.2f), and any other spell isn't
/// being cast. A keyword's own payload is read only where that keyword works
/// (CR 702.1), never by a mana ability or a payment. A permanent's entering
/// modifications are read only as it enters.
fn static_mode_reads_tap_state(mode: &StaticMode) -> bool {
    let optional =
        |filter: &Option<TargetFilter>| filter.as_ref().is_some_and(filter_reads_tap_state);
    let count = |count: &Option<QuantityRef>| {
        count
            .as_ref()
            .is_some_and(|count| quantity_ref_grammar_any(count, &reads_tapped_status))
    };
    match mode {
        StaticMode::CantBeActivated {
            who: _,
            source_filter: filter,
            exemption: _,
            kind: _,
        }
        | StaticMode::CantSacrifice { who: _, filter }
        | StaticMode::CantPayCost {
            who: _,
            cost: CostPaymentProhibition::Sacrifice { filter },
        }
        | StaticMode::CantBeBlockedExceptBy {
            kind: BlockExceptionKind::Quality(filter),
        }
        | StaticMode::CantBeBlockedBy { filter }
        | StaticMode::AttachmentRestriction { filter }
        | StaticMode::BlockRestriction { filter }
        | StaticMode::MaxUntapPerType { filter, max: _ } => filter_reads_tap_state(filter),
        StaticMode::MustBeBlocked { by: filter }
        | StaticMode::MustBeBlockedByAll { blockers: filter }
        | StaticMode::PerTurnCastLimit {
            who: _,
            max: _,
            spell_filter: filter,
        }
        | StaticMode::ImposeAdditionalCost {
            cost: _,
            spell_filter: filter,
            action: _,
        } => optional(filter),
        StaticMode::SuppressTriggers {
            source_filter,
            trigger_source_filter,
            events: _,
        } => filter_reads_tap_state(source_filter) || optional(trigger_source_filter),
        StaticMode::SpendManaAsAnyColor {
            spell_filter,
            activation_source_filter,
            concession: _,
        } => optional(spell_filter) || optional(activation_source_filter),
        StaticMode::ModifyCost {
            mode: _,
            amount: _,
            spell_filter,
            dynamic_count,
            reach: _,
        } => optional(spell_filter) || count(dynamic_count),
        StaticMode::ReduceAbilityCost {
            mode: _,
            keyword: _,
            amount: _,
            minimum_mana: _,
            dynamic_count,
            exemption: _,
            activator,
            targets,
            frequency: _,
        } => {
            count(dynamic_count)
                || optional(targets)
                || activator
                    .as_ref()
                    .is_some_and(|player| player_filter_grammar_any(player, &reads_tapped_status))
        }
        StaticMode::MaximumHandSize {
            modification: HandSizeModification::EqualTo(value),
        } => quantity_reads_tap_state(value),
        StaticMode::MustAttackDefender {
            defender: RequiredDefender::Matching { filter },
        } => player_filter_grammar_any(filter, &reads_tapped_status),
        StaticMode::CantBeBlockedExceptBy {
            kind: BlockExceptionKind::MinBlockers { min: _ },
        }
        | StaticMode::CantPayCost {
            who: _,
            cost: CostPaymentProhibition::PayLife,
        }
        | StaticMode::MaximumHandSize {
            modification: HandSizeModification::SetTo(_) | HandSizeModification::AdjustedBy(_),
        }
        | StaticMode::MustAttackDefender {
            defender:
                RequiredDefender::Fixed { player: _ } | RequiredDefender::Permanent { permanent: _ },
        } => false,
        StaticMode::CastWithAlternativeCost {
            cost: _,
            timing_permission: _,
            frequency: _,
        }
        | StaticMode::AlternativeKeywordCost {
            keyword: _,
            cost: _,
            frequency: _,
        }
        | StaticMode::GraveyardCastPermission {
            frequency: _,
            play_mode: _,
            graveyard_destination_replacement: _,
            extra_cost: _,
            enters_with_counter: _,
            enter_tapped: _,
            required_cast_keyword: _,
            pool: _,
            cast_limit: _,
            mana_spend_permission: _,
            enters_modifications: _,
        }
        | StaticMode::TopOfLibraryCastPermission {
            library: _,
            mana_spend_permission: _,
            play_mode: _,
            frequency: _,
            alt_cost: _,
            enters_modifications: _,
        }
        | StaticMode::ExileCastPermission {
            frequency: _,
            play_mode: _,
            cost: _,
            pool: _,
            timing: _,
            mana_spend_permission: _,
            grants_flash: _,
            extra_cost: _,
            enters_with_counter: _,
            grantee: _,
        }
        | StaticMode::CastFromHandFree {
            frequency: _,
            origin: _,
        }
        | StaticMode::DefilerCostReduction {
            color: _,
            life_cost: _,
            mana_reduction: _,
            reach: _,
        }
        | StaticMode::CastWithKeyword { keyword: _ }
        | StaticMode::CantHaveKeyword { keyword: _ } => false,
        // Players, timings, counts, steps, labels, and fixed objects.
        StaticMode::MaxAttackersEachCombat {
            max: _,
            defender: _,
        }
        | StaticMode::MaxBlockersEachCombat { max: _ }
        | StaticMode::CantBeTargeted { who: _ }
        | StaticMode::CantBeCast { who: _ }
        | StaticMode::CantSearchLibrary {
            cause: _,
            subject: _,
        }
        | StaticMode::RestrictLibrarySearchToTop { who: _, count: _ }
        | StaticMode::ControlPlayersDuringOwnLibrarySearch { who: _ }
        | StaticMode::CantCauseSacrificeOrExile { cause: _ }
        | StaticMode::CantCauseForcedAction {
            cause: _,
            actions: _,
        }
        | StaticMode::ReduceActionCost {
            action: _,
            mode: _,
            amount: _,
        }
        | StaticMode::ModifyActivationLimit {
            keyword: _,
            new_limit: _,
        }
        | StaticMode::ActivateAsInstant {
            cost_category: _,
            keyword: _,
        }
        | StaticMode::PlayerProtection(_)
        | StaticMode::MustBlockAttacker { attacker: _ }
        | StaticMode::CantDraw { who: _ }
        | StaticMode::DrawFromBottom { who: _ }
        | StaticMode::DoubleTriggers { cause: _ }
        | StaticMode::ExtraBlockers { count: _ }
        | StaticMode::RevealTopOfLibrary { all_players: _ }
        | StaticMode::RevealHand { who: _ }
        | StaticMode::CountersPersistAcrossZones { excluded_zones: _ }
        | StaticMode::CantCastFrom { who: _ }
        | StaticMode::CantCastDuring { who: _, when: _ }
        | StaticMode::CantActivateDuring {
            who: _,
            when: _,
            exemption: _,
        }
        | StaticMode::PerTurnDrawLimit { who: _, max: _ }
        | StaticMode::CantBeBlockedByMoreThan { max: _ }
        | StaticMode::CombatAlone {
            action: _,
            requirement: _,
        }
        | StaticMode::CrewContribution {
            kind: _,
            actions: _,
        }
        | StaticMode::MayLookAtTopOfLibrary { library: _ }
        | StaticMode::AdditionalLandDrop { count: _ }
        | StaticMode::SkipStep { step: _ }
        | StaticMode::PayLifeAsColoredMana { color: _ }
        | StaticMode::StepEndUnspentMana {
            filter: _,
            action: _,
        }
        | StaticMode::IgnoreLandwalkForBlocking { qualifier: _ }
        | StaticMode::EntersWithAdditionalCounters {
            counter_type: _,
            count: _,
        }
        | StaticMode::CountersCantBeRemoved { counter_type: _ }
        | StaticMode::CountsAsNamed { name: _ }
        | StaticMode::Other(_)
        | StaticMode::Continuous
        | StaticMode::DamageNotRemovedDuringCleanup
        | StaticMode::LethalDamageDeterminedByPower
        | StaticMode::CantAttack
        | StaticMode::CantBlock
        | StaticMode::CantAttackOrBlock
        | StaticMode::AttackOnlyNeighbor
        | StaticMode::CantBecomeSuspected
        | StaticMode::CantBeAttacked
        | StaticMode::CastWithFlash
        | StaticMode::GrantsExtraVote
        | StaticMode::GrantsExtraVillainousChoice
        | StaticMode::CantGainLife
        | StaticMode::CantLoseLife
        | StaticMode::MustAttack
        | StaticMode::MustBlock
        | StaticMode::IgnoreHexproof
        | StaticMode::TopOfLibraryHasPlot
        | StaticMode::TopOfLibraryPlotPermission
        | StaticMode::LinkedCollectionCounterPlayPermission
        | StaticMode::CantBeCountered
        | StaticMode::CantBeCopied
        | StaticMode::CantEnterBattlefieldFrom
        | StaticMode::CantBeBlocked
        | StaticMode::CantBeBlockedUnlessAllBlock
        | StaticMode::Protection
        | StaticMode::Indestructible
        | StaticMode::CantBeDestroyed
        | StaticMode::CantBeRegenerated
        | StaticMode::CantSetSchemeInMotion
        | StaticMode::FlashBack
        | StaticMode::Shroud
        | StaticMode::Hexproof
        | StaticMode::Vigilance
        | StaticMode::Menace
        | StaticMode::Reach
        | StaticMode::Flying
        | StaticMode::Trample
        | StaticMode::Deathtouch
        | StaticMode::Lifelink
        | StaticMode::CantTap
        | StaticMode::CantUntap
        | StaticMode::Goaded
        | StaticMode::MustAttackAwayFromSource
        | StaticMode::CantCrew
        | StaticMode::CantPhaseIn
        | StaticMode::MayLookAtFaceDown
        | StaticMode::CantBeTurnedFaceUp
        | StaticMode::MayChooseNotToUntap
        | StaticMode::EmblemStatic
        | StaticMode::NoMaximumHandSize
        | StaticMode::MayPlayAdditionalLand
        | StaticMode::CantWinTheGame
        | StaticMode::CantLoseTheGame
        | StaticMode::LegendRuleDoesntApply
        | StaticMode::SpeedCanIncreaseBeyondFour
        | StaticMode::UnspentManaLossCausesLifeLoss
        | StaticMode::WinFirstCoinFlipSetEachTurn
        | StaticMode::CanAttackWithDefender
        | StaticMode::CanActivateAbilitiesAsThoughHaste
        | StaticMode::CanBlockShadow
        | StaticMode::AssignNoCombatDamage
        | StaticMode::UntapsDuringEachOtherPlayersUntapStep
        | StaticMode::DrawsDuringEachOtherPlayersDrawStep => false,
    }
}

/// Whether a continuous modification carries a filter, value, condition, or
/// granted static that reads tapped status. An ability, trigger, or
/// replacement it grants, or copies (CR 707.2), sits on the object it modifies
/// and is read there like a printed one; a keyword's own payload works only
/// where that keyword does (CR 702.1).
fn modification_reads_tap_state(modification: &ContinuousModification) -> bool {
    match modification {
        ContinuousModification::GrantAllActivatedAbilitiesOf {
            source,
            cap,
            kind: _,
        } => {
            filter_reads_tap_state(source)
                || cap
                    .as_ref()
                    .is_some_and(|cap| !restriction_ignores_pure_steps(cap))
        }
        ContinuousModification::GrantAllTriggeredAbilitiesOf { source } => {
            filter_reads_tap_state(source)
        }
        ContinuousModification::AddStaticMode { mode } => static_mode_reads_tap_state(mode),
        ContinuousModification::GrantStaticAbility { definition } => {
            static_definition_reads_tap_state(definition)
        }
        ContinuousModification::SetDynamicPower { value }
        | ContinuousModification::SetDynamicToughness { value }
        | ContinuousModification::SetPowerDynamic { value }
        | ContinuousModification::SetToughnessDynamic { value }
        | ContinuousModification::AddDynamicPower { value }
        | ContinuousModification::AddDynamicToughness { value }
        | ContinuousModification::AddDynamicKeyword { kind: _, value }
        | ContinuousModification::AddCounterOnEnter {
            counter_type: _,
            count: value,
            if_type: _,
        } => quantity_reads_tap_state(value),
        ContinuousModification::CopyValues {
            values: _,
            display: _,
        }
        | ContinuousModification::GrantAbility { definition: _ }
        | ContinuousModification::GrantTrigger { trigger: _ }
        | ContinuousModification::GrantReplacement { replacement: _ }
        | ContinuousModification::AddKeyword { keyword: _ }
        | ContinuousModification::RemoveKeyword { keyword: _ }
        | ContinuousModification::AddKeywordWithDerivedCost {
            kind: _,
            derivation: _,
        } => false,
        // Fixed values, names, types, colors, and indexes.
        ContinuousModification::CopyChosen
        | ContinuousModification::SetName { name: _ }
        | ContinuousModification::SetTextName { name: _ }
        | ContinuousModification::SubstituteTextWord { substitution: _ }
        | ContinuousModification::AddPower { value: _ }
        | ContinuousModification::AddToughness { value: _ }
        | ContinuousModification::SetPower { value: _ }
        | ContinuousModification::SetToughness { value: _ }
        | ContinuousModification::RemoveAllAbilities
        | ContinuousModification::AddType { core_type: _ }
        | ContinuousModification::RemoveType { core_type: _ }
        | ContinuousModification::AddSubtype { subtype: _ }
        | ContinuousModification::RemoveSubtype { subtype: _ }
        | ContinuousModification::SetCardTypes { core_types: _ }
        | ContinuousModification::RemoveAllSubtypes { set: _ }
        | ContinuousModification::AddAllCreatureTypes
        | ContinuousModification::AddAllBasicLandTypes
        | ContinuousModification::AddAllLandTypes
        | ContinuousModification::AddAllNonbasicLandTypes
        | ContinuousModification::AddChosenSubtype { kind: _ }
        | ContinuousModification::AddChosenColor { mode: _ }
        | ContinuousModification::RemoveChosenKeyword
        | ContinuousModification::AddChosenKeyword
        | ContinuousModification::SetColor { colors: _ }
        | ContinuousModification::AddColor { color: _ }
        | ContinuousModification::SwitchPowerToughness
        | ContinuousModification::AssignDamageFromToughness
        | ContinuousModification::AssignDamageAsThoughUnblocked
        | ContinuousModification::AssignNoCombatDamage
        | ContinuousModification::ChangeController
        | ContinuousModification::ChangeControllerToDesignation { designation: _ }
        | ContinuousModification::SetBasicLandType { land_type: _ }
        | ContinuousModification::SetChosenBasicLandType
        | ContinuousModification::SetChosenName
        | ContinuousModification::RetainPrintedTriggerFromSource {
            source_trigger_index: _,
        }
        | ContinuousModification::RetainPrintedAbilityFromSource {
            source_ability_index: _,
        }
        | ContinuousModification::RetainAllOtherAbilitiesFromSource
        | ContinuousModification::AddSupertype { supertype: _ }
        | ContinuousModification::RemoveSupertype { supertype: _ }
        | ContinuousModification::SetStartingLoyalty { value: _ }
        | ContinuousModification::RemoveManaCost => false,
    }
}

/// CR 106.4 + CR 602.5: whether what a mana ability adds, and whether it can
/// be activated, read nothing a pure step changes (a permanent's tapped status
/// and a mana pool): a fixed amount of mana and no other effect, no condition,
/// and only restrictions on timing or on its own source and activations.
fn mana_ability_ignores_pure_steps(ability: &AbilityDefinition) -> bool {
    matches!(&*ability.effect, Effect::Mana { produced, .. } if production_ignores_pure_steps(produced))
        && ability.sub_ability.is_none()
        && ability.else_ability.is_none()
        && ability.condition.is_none()
        && ability
            .activation_restrictions
            .iter()
            .all(restriction_ignores_pure_steps)
}

/// Whether `produced` adds a fixed amount of mana whose types read nothing a
/// pure step changes. The permanents a production reads (CR 106.7: the mana
/// they could produce, or their colors) count only through their
/// characteristics unless its filter reads tapped status.
fn production_ignores_pure_steps(produced: &ManaProduction) -> bool {
    let fixed = |count: &QuantityExpr| matches!(count, QuantityExpr::Fixed { .. });
    let untimed = |filter: &TargetFilter| {
        !filter_grammar_any(filter, &|node| {
            matches!(
                node,
                FilterGrammarNode::Prop(FilterProp::Tapped | FilterProp::Untapped)
            )
        })
    };
    match produced {
        ManaProduction::Fixed { .. }
        | ManaProduction::Mixed { .. }
        | ManaProduction::ChoiceAmongCombinations { .. }
        | ManaProduction::ChoiceAmongExiledColors { .. } => true,
        ManaProduction::Colorless { count }
        | ManaProduction::AnyOneColor { count, .. }
        | ManaProduction::AnyCombination { count, .. }
        | ManaProduction::ChosenColor { count, .. }
        | ManaProduction::NotedType { count }
        | ManaProduction::AnyCombinationOfObjectColors { count, .. }
        | ManaProduction::AnyInCommandersColorIdentity { count, .. } => fixed(count),
        ManaProduction::AnyProduceableBy {
            count, land_filter, ..
        } => fixed(count) && untimed(land_filter),
        ManaProduction::AnyOneColorAmongPermanents { count, filter, .. } => {
            fixed(count) && untimed(filter)
        }
        ManaProduction::DistinctColorsAmongPermanents { .. }
        | ManaProduction::TriggerEventManaType => false,
    }
}

/// CR 602.5: whether an activation restriction holds or fails regardless of
/// pure steps, which change only a tapped status and a mana pool.
fn restriction_ignores_pure_steps(restriction: &ActivationRestriction) -> bool {
    match restriction {
        ActivationRestriction::AsSorcery
        | ActivationRestriction::AsInstant
        | ActivationRestriction::DuringYourTurn
        | ActivationRestriction::DuringYourUpkeep
        | ActivationRestriction::DuringCombat
        | ActivationRestriction::BeforeAttackersDeclared
        | ActivationRestriction::BeforeCombatDamage
        | ActivationRestriction::MatchesCardCastTiming
        | ActivationRestriction::OnlyOnceEachTurn
        | ActivationRestriction::OnlyOnce
        | ActivationRestriction::MaxTimesEachTurn { .. }
        | ActivationRestriction::IsSolved
        | ActivationRestriction::SourceIsHarnessed
        | ActivationRestriction::ClassLevelIs { .. }
        | ActivationRestriction::LevelCounterRange { .. }
        | ActivationRestriction::CounterThreshold { .. } => true,
        ActivationRestriction::RequiresCondition { .. } => false,
    }
}

/// CR 107.4a + CR 107.4e + CR 107.4f + CR 107.4h: add the mana types that can
/// pay `shard` with mana, or `None` for a symbol whose payment isn't one mana
/// of a listed type (generic halves, snow, `{X}`, and the like).
fn add_shard_mana_types(shard: ManaCostShard, useful: &mut Vec<ManaType>) -> Option<()> {
    let types: &[ManaType] = match crate::game::mana_payment::shard_to_mana_type(shard) {
        ShardRequirement::Single(mana_type) | ShardRequirement::Phyrexian(mana_type) => {
            &[mana_type]
        }
        ShardRequirement::Hybrid(first, second)
        | ShardRequirement::HybridPhyrexian(first, second) => &[first, second],
        ShardRequirement::ColorlessHybrid(color) => &[ManaType::Colorless, color],
        ShardRequirement::TwoGenericHybrid(_)
        | ShardRequirement::TwoGenericHybridPhyrexian(_)
        | ShardRequirement::Snow
        | ShardRequirement::TwoOrMoreColorSource
        | ShardRequirement::X => return None,
    };
    for mana_type in types {
        if !useful.contains(mana_type) {
            useful.push(*mana_type);
        }
    }
    Some(())
}

/// Add the mana types that can pay the mana in a mana ability's `cost`, or
/// `None` when that cost can take mana of any type (a generic part) or can
/// use another permanent's state (tapping or untapping another permanent, or
/// sacrificing one that isn't the source).
fn add_activation_cost_mana_types(cost: &AbilityCost, useful: &mut Vec<ManaType>) -> Option<()> {
    match cost {
        AbilityCost::Composite { costs } => {
            for cost in costs {
                add_activation_cost_mana_types(cost, useful)?;
            }
            Some(())
        }
        AbilityCost::Mana {
            cost: ManaCost::Cost { shards, generic: 0 },
        } => {
            for shard in shards {
                add_shard_mana_types(*shard, useful)?;
            }
            Some(())
        }
        AbilityCost::Mana {
            cost: ManaCost::NoCost,
        }
        | AbilityCost::Tap
        | AbilityCost::Discard { .. }
        | AbilityCost::PayLife { .. }
        | AbilityCost::Sacrifice(SacrificeCost {
            target: TargetFilter::SelfRef,
            ..
        }) => Some(()),
        _ => None,
    }
}

/// CR 605.1a + CR 602.1b: a mana ability of `object` whose only cost is `{T}`,
/// whose only effect adds a fixed amount of mana read from nothing outside
/// `object`, with no condition or activation restriction, and that harms no
/// one. A sacrifice is never pure: the object leaving the battlefield can
/// change what another source adds (a count of creatures or of the graveyard)
/// and can trigger abilities. A color "chosen" for the mana is read from
/// `object` only when `object` holds its own choice; otherwise the engine reads
/// the game's last named choice.
fn pure_mana_ability(object: &GameObject, ability: &AbilityDefinition) -> bool {
    ability.kind == AbilityKind::Activated
        && crate::types::ability::is_mana_ability(ability)
        && matches!(&*ability.effect, Effect::Mana { produced, .. }
            if fixed_mana_count(produced).is_some()
                && (!matches!(produced, ManaProduction::ChosenColor { .. })
                    || object.chosen_color().is_some()))
        && ability.sub_ability.is_none()
        && ability.else_ability.is_none()
        && ability.condition.is_none()
        && ability.activation_restrictions.is_empty()
        && matches!(ability.cost, Some(AbilityCost::Tap))
        && crate::game::mana_sources::mana_ability_penalty(ability) == ManaSourcePenalty::None
}

/// The mana types a pure step can add, or `None` when `action` isn't a pure
/// step: a `{T}` mana ability of a permanent `payer` controls, adding a fixed
/// amount of mana and nothing else. CR 305.6: a land's intrinsic ability is
/// pure.
fn pure_step_mana_types(
    state: &GameState,
    payer: PlayerId,
    action: &GameAction,
) -> Option<Vec<ManaType>> {
    let (source, ability_index) = match action {
        GameAction::TapLandForMana { selection } => {
            if !selection.taps_for_mana.is_empty() {
                return None;
            }
            (selection.source.object_id, selection.ability_index)
        }
        GameAction::ActivateAbility {
            source_id,
            ability_index,
            ..
        } => (*source_id, Some(*ability_index)),
        _ => return None,
    };
    let object = state.objects.get(&source)?;
    if object.zone != Zone::Battlefield || object.controller != payer {
        return None;
    }
    let Some(index) = ability_index else {
        return match action {
            GameAction::TapLandForMana { selection } => Some(
                selection
                    .atomic_combination
                    .clone()
                    .unwrap_or_else(|| vec![selection.mana_type]),
            ),
            _ => None,
        };
    };
    let ability = object.abilities.get(index)?;
    if !pure_mana_ability(object, ability) {
        return None;
    }
    let Effect::Mana { produced, .. } = &*ability.effect else {
        return None;
    };
    Some(match action {
        GameAction::TapLandForMana { selection }
            if matches!(selection.output, ManaSourceOutput::Concrete(_)) =>
        {
            selection
                .atomic_combination
                .clone()
                .unwrap_or_else(|| vec![selection.mana_type])
        }
        _ => {
            crate::game::mana_sources::mana_options_from_production(state, payer, source, produced)
        }
    })
}

fn mana_choice_types(choice: &ManaChoice) -> Vec<ManaType> {
    match choice {
        ManaChoice::SingleColor(mana_type) => vec![*mana_type],
        ManaChoice::Combination(types) => types.clone(),
    }
}

/// The amount of mana `produced` adds, when it is fixed.
fn fixed_mana_count(produced: &ManaProduction) -> Option<u32> {
    let fixed = |count: &QuantityExpr| match count {
        QuantityExpr::Fixed { value } => u32::try_from(*value).ok(),
        _ => None,
    };
    match produced {
        ManaProduction::Fixed { colors, .. } => Some(colors.len() as u32),
        ManaProduction::Mixed {
            colorless_count,
            colors,
        } => Some(colorless_count + colors.len() as u32),
        ManaProduction::Colorless { count }
        | ManaProduction::AnyOneColor { count, .. }
        | ManaProduction::AnyCombination { count, .. }
        | ManaProduction::ChosenColor { count, .. } => fixed(count),
        _ => None,
    }
}

/// The rank of a child in the order a node tries them: the pass first, then a
/// color choice of mana still owed. CR 601.2h: the pass is the payment, and
/// finalizing it activates the payer's free sources itself, so the pool alone
/// can't say whether it pays; trying it first certifies a node as soon as its
/// floating mana plus those sources cover the cost.
#[derive(Debug, Clone)]
struct ChildOrder {
    owed_types: Vec<ManaType>,
}

impl ChildOrder {
    fn of(state: &GameState) -> Self {
        let mut owed_types = Vec::new();
        // Only a color choice reads what is owed.
        let WaitingFor::ChooseManaColor { player, .. } = &state.waiting_for else {
            return Self { owed_types };
        };
        let remaining = crate::game::casting::pending_cast_remaining_mana_cost(state, *player);
        if let Some(ManaCost::Cost { shards, .. }) = remaining {
            for shard in &shards {
                // Ordering only: a symbol paid otherwise adds no type.
                let _ = add_shard_mana_types(*shard, &mut owed_types);
            }
        }
        Self { owed_types }
    }

    fn rank(&self, action: &GameAction) -> u8 {
        match action {
            GameAction::PassPriority => 0,
            GameAction::ChooseManaColor { choice, .. }
                if mana_choice_types(choice)
                    .iter()
                    .any(|mana_type| self.owed_types.contains(mana_type)) =>
            {
                1
            }
            _ => 2,
        }
    }
}

impl PaymentPruning {
    /// The steps of a lane whose root is `action`, taken at the decision
    /// `state`: a pure step at the spell's mana window, or the color choice
    /// finishing a pure activation.
    fn root_steps(&self, state: &GameState, action: &GameAction) -> Option<Vec<Vec<GameAction>>> {
        if !pruning_window(state, self.payer) {
            return None;
        }
        match &state.waiting_for {
            WaitingFor::ManaPayment { .. } => {
                pure_step_mana_types(state, self.payer, action)?;
                Some(vec![vec![action.clone()]])
            }
            WaitingFor::ChooseManaColor {
                context: ManaChoiceContext::ManaAbility(pending),
                ..
            } => {
                let source = state.objects.get(&pending.source_id)?;
                let ability = source.abilities.get(pending.ability_index?)?;
                pure_mana_ability(source, ability).then(|| vec![vec![action.clone()]])
            }
            _ => None,
        }
    }

    /// `node`'s steps followed by `action`, when the path stays pure.
    fn child_steps(&self, node: &WitnessNode, action: &GameAction) -> Option<Vec<Vec<GameAction>>> {
        let mut steps = node.steps.clone()?;
        match action {
            GameAction::ChooseManaColor { .. } => steps.last_mut()?.push(action.clone()),
            _ => {
                pure_step_mana_types(&node.state, self.payer, action)?;
                steps.push(vec![action.clone()]);
            }
        }
        Some(steps)
    }
}

/// The pure-step sets each lane has reached at the spell's mana window. Pure
/// steps commute, so two nodes of one lane with the same set hold the same
/// position, and the second has nothing new to explore.
#[derive(Debug, Default)]
struct VisitedPureStates(Vec<(usize, Vec<Vec<GameAction>>)>);

impl VisitedPureStates {
    /// `false` when `node`'s lane already reached its pure-step set.
    fn first_visit(&mut self, node: &WitnessNode) -> bool {
        let Some(steps) = node.steps.as_ref() else {
            return true;
        };
        if !matches!(node.state.waiting_for, WaitingFor::ManaPayment { .. }) {
            return true;
        }
        let mut key = steps.clone();
        key.sort_by(|left, right| {
            left.iter()
                .zip(right)
                .map(|(left, right)| left.cmp_stable(right))
                .find(|ordering| ordering.is_ne())
                .unwrap_or_else(|| left.len().cmp(&right.len()))
        });
        if self
            .0
            .iter()
            .any(|(lane, seen)| *lane == node.root_index && *seen == key)
        {
            return false;
        }
        self.0.push((node.root_index, key));
        true
    }
}

impl PaymentContinuationRoot {
    fn object_id(&self) -> ObjectId {
        match self {
            PaymentContinuationRoot::Spell { object_id, .. } => *object_id,
            PaymentContinuationRoot::Activation { source_id, .. } => *source_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ability::{Effect, ResolvedAbility};
    use crate::types::game_state::PendingSacrificeCostCompletion;
    use crate::types::resolution::OptionalEffectFrame;

    /// CR 601.2h + CR 400.2: an offer step is information-safe only while it
    /// neither draws from the game's generator nor moves or shows a hidden
    /// card. Production payment paths reach both: Vexing Puzzlebox's mana
    /// ability rolls a d20, and a mana ability may reveal the top card of a
    /// library (CR 701.20b: revealing moves nothing, so CR 605.1a keeps it a
    /// mana ability). This pins the predicate itself; the integration tests
    /// drive both through the offer.
    #[test]
    fn offer_steps_touching_hidden_information_are_unsafe() {
        use crate::types::game_state::RandomDraw;
        let mut state = GameState::new_two_player(1);
        let origin = RngMark::of(&state);
        assert!(step_is_information_safe(origin, &state, &[], None));
        assert!(step_is_information_safe(
            origin,
            &state,
            &[GameEvent::DamageCleared {
                object_id: ObjectId(1),
            }],
            None,
        ));
        assert!(!step_is_information_safe(
            origin,
            &state,
            &[GameEvent::Milled {
                player_id: PlayerId(0),
                object_id: ObjectId(1),
                to: Zone::Graveyard,
            }],
            None,
        ));
        assert!(!step_is_information_safe(
            origin,
            &state,
            &[GameEvent::CardsRevealed {
                player: PlayerId(0),
                card_ids: vec![ObjectId(1)],
                card_names: vec!["Hidden".to_string()],
                occurrences: Vec::new(),
            }],
            None,
        ));
        let _ = rand::RngCore::next_u32(state.rng.draw(RandomDraw::Placement));
        assert!(
            !step_is_information_safe(origin, &state, &[], None),
            "a shuffle or random order moved the generator"
        );
    }

    #[test]
    fn suspend_offer_information_safety_requires_the_exact_known_hand_occurrence() {
        let mut state = GameState::new_two_player(1);
        let payer = PlayerId(0);
        let card = crate::game::zones::create_object(
            &mut state,
            CardId(1),
            payer,
            "Sol Talisman".to_string(),
            Zone::Hand,
        );
        let exact = ObjectIncarnationRef {
            object_id: card,
            incarnation: state.objects[&card].incarnation,
        };
        let reveal = |occurrences| {
            [GameEvent::CardsRevealed {
                player: payer,
                card_ids: vec![card],
                card_names: vec!["Sol Talisman".to_string()],
                occurrences,
            }]
        };
        let origin = RngMark::of(&state);
        let known_hand = Some((&state, payer));
        assert!(step_is_information_safe(
            origin,
            &state,
            &reveal(vec![exact]),
            known_hand,
        ));
        let stale = ObjectIncarnationRef {
            incarnation: exact.incarnation + 1,
            ..exact
        };
        assert!(!step_is_information_safe(
            origin,
            &state,
            &reveal(vec![stale]),
            known_hand,
        ));
        assert!(!step_is_information_safe(
            origin,
            &state,
            &reveal(Vec::new()),
            known_hand,
        ));
    }

    #[test]
    fn direct_mana_payment_without_a_live_root_fails_closed() {
        let mut state = GameState::new_two_player(1);
        state.waiting_for = WaitingFor::ManaPayment {
            player: PlayerId(0),
            convoke_mode: None,
        };

        assert_eq!(
            classify_payment_continuation(&state),
            PaymentContinuationState::UnsupportedAffiliated(
                PaymentContinuationUnsupported::MissingPendingCast
            )
        );
    }

    #[test]
    fn unsupported_payment_batch_does_not_apply_actions() {
        let mut state = GameState::new_two_player(1);
        state.waiting_for = WaitingFor::ManaPayment {
            player: PlayerId(0),
            convoke_mode: None,
        };

        let batch = witness_payment_continuations(&state, &[GameAction::CancelCast]);
        assert!(matches!(
            batch.status,
            PaymentContinuationBatchStatus::UnsupportedAffiliated(
                PaymentContinuationUnsupported::MissingPendingCast
            )
        ));
        assert!(batch.successors.iter().all(Option::is_none));
    }

    #[test]
    fn resolution_optional_sacrifice_cursor_is_not_a_cast_root() {
        let mut state = GameState::new_two_player(1);
        state.pending_cost_move_resume = Some(PendingCostMoveResume::SacrificeForCost {
            player: PlayerId(0),
            pending: None,
            chosen: Vec::new(),
            paused_at_index: 0,
            completion: PendingSacrificeCostCompletion::ResolutionOptionalPayment {
                frame: Box::new(OptionalEffectFrame {
                    parked_poll: None,
                    ability: Box::new(ResolvedAbility::new(
                        Effect::NoOp,
                        vec![],
                        ObjectId(7),
                        PlayerId(0),
                    )),
                    trigger_event: None,
                    trigger_events: Vec::new(),
                    trigger_match_count: None,
                    damage_total: None,
                    return_result_occurrence: None,
                    replacement_action: None,
                    prompt_owner: crate::types::OptionalEffectPromptOwner::Frame,
                }),
                selected: Vec::new(),
            },
            deferred_cost_events: Vec::new(),
            departure_record_indices: Vec::new(),
        });

        assert_eq!(
            classify_payment_continuation(&state),
            PaymentContinuationState::NotAffiliated
        );
    }

    mod pruning {
        use super::*;
        use crate::game::scenario::{GameScenario, P0};
        use crate::types::mana::ManaColor;

        const TREASURE: &str = "{T}, Sacrifice this artifact: Add one mana of any color.";

        /// The live mana window of a manually paid spell costing `shards`,
        /// with `board` built first. Returns the state and the board's ids.
        fn payment_state(
            shards: Vec<ManaCostShard>,
            board: impl FnOnce(&mut GameScenario) -> Vec<ObjectId>,
        ) -> (GameState, Vec<ObjectId>) {
            let mut scenario = GameScenario::new();
            scenario.at_phase(crate::types::phase::Phase::PreCombatMain);
            let spell = scenario
                .add_spell_to_hand_from_oracle(P0, "Witness Spell", true, "Draw a card.")
                .with_mana_cost(ManaCost::Cost { shards, generic: 0 })
                .id();
            let ids = board(&mut scenario);
            let mut runner = scenario.build();
            let card_id = runner.state().objects[&spell].card_id;
            runner
                .act(GameAction::CastSpell {
                    object_id: spell,
                    card_id,
                    targets: Vec::new(),
                    payment_mode: crate::types::game_state::CastPaymentMode::Manual,
                })
                .expect("the manual cast reaches its mana window");
            assert!(matches!(
                runner.state().waiting_for,
                WaitingFor::ManaPayment { .. }
            ));
            (runner.state().clone(), ids)
        }

        fn capture(state: &GameState) -> Option<PaymentPruning> {
            let PaymentContinuationState::Affiliated(root) = classify_payment_continuation(state)
            else {
                panic!("the mana window is an affiliated payment");
            };
            PaymentPruning::capture(state, &root)
        }

        fn candidates(state: &GameState) -> Vec<GameAction> {
            candidate_actions(state)
                .into_iter()
                .map(|candidate| candidate.action)
                .collect()
        }

        fn source(action: &GameAction) -> Option<ObjectId> {
            match action {
                GameAction::TapLandForMana { selection } => Some(selection.source.object_id),
                GameAction::ActivateAbility { source_id, .. } => Some(*source_id),
                _ => None,
            }
        }

        fn three_mountains_two_treasures_and_a_dual(scenario: &mut GameScenario) -> Vec<ObjectId> {
            let mut ids: Vec<ObjectId> = (0..3)
                .map(|_| scenario.add_basic_land(P0, ManaColor::Red))
                .collect();
            ids.extend((0..2).map(|_| {
                scenario
                    .add_artifact_from_oracle(P0, "Treasure", TREASURE)
                    .id()
            }));
            ids.push(
                scenario
                    .add_land(P0, "Badlands")
                    .with_subtypes(vec!["Swamp", "Mountain"])
                    .from_oracle_text("({T}: Add {B} or {R}.)")
                    .id(),
            );
            ids
        }

        /// CR 107.4a: only red pays `{R}{R}`, so the dual's black row goes and
        /// every Mountain, Treasure, and red row stays.
        #[test]
        fn children_drop_useless_rows() {
            let (state, ids) = payment_state(
                vec![ManaCostShard::Red, ManaCostShard::Red],
                three_mountains_two_treasures_and_a_dual,
            );
            let pruning = capture(&state).expect("a plain board can be pruned");
            let kept = pruning.prune_children(&state, candidates(&state));
            let mountains = kept
                .iter()
                .filter(|action| source(action).is_some_and(|id| ids[..3].contains(&id)))
                .count();
            let treasures = kept
                .iter()
                .filter(|action| source(action).is_some_and(|id| ids[3..5].contains(&id)))
                .count();
            assert_eq!(mountains, 3);
            assert_eq!(treasures, 2);
            assert!(kept.iter().any(|action| matches!(
                action,
                GameAction::TapLandForMana { selection }
                    if selection.source.object_id == ids[5] && selection.mana_type == ManaType::Red
            )));
            assert!(!kept.iter().any(|action| matches!(
                action,
                GameAction::TapLandForMana { selection } if selection.mana_type == ManaType::Black
            )));
            assert!(kept.contains(&GameAction::PassPriority));
            assert!(kept.contains(&GameAction::CancelCast));
        }

        /// CR 107.4a: with `{B}` owed, black is the Treasure's first color and
        /// the colors that pay nothing are dropped.
        #[test]
        fn a_color_choice_tries_owed_colors_first_and_drops_useless_ones() {
            let (mut state, ids) = payment_state(
                vec![ManaCostShard::Black],
                three_mountains_two_treasures_and_a_dual,
            );
            let pruning = capture(&state).expect("a plain board can be pruned");
            let treasure = GameAction::ActivateAbility {
                source_id: ids[3],
                ability_index: 0,
                payment_mode: crate::types::game_state::CastPaymentMode::Auto,
            };
            apply_as_current_for_simulation(&mut state, treasure)
                .expect("the Treasure's mana ability is activatable while paying");
            assert!(matches!(
                state.waiting_for,
                WaitingFor::ChooseManaColor { .. }
            ));
            let mut colors = candidates(&state);
            let order = ChildOrder::of(&state);
            colors.sort_by(|left, right| {
                order
                    .rank(left)
                    .cmp(&order.rank(right))
                    .then_with(|| left.cmp_stable(right))
            });
            assert!(matches!(
                colors.first(),
                Some(GameAction::ChooseManaColor {
                    choice: ManaChoice::SingleColor(ManaType::Black),
                    ..
                })
            ));
            assert_eq!(
                pruning.prune_children(&state, colors),
                vec![GameAction::ChooseManaColor {
                    choice: ManaChoice::SingleColor(ManaType::Black),
                    count: 1,
                }]
            );
        }

        /// CR 601.2h: the pass comes first whether or not the pool alone pays,
        /// since finalizing it taps the payer's free sources.
        #[test]
        fn the_pass_comes_first_whether_or_not_the_pool_pays() {
            let (state, _) = payment_state(
                vec![ManaCostShard::Red],
                three_mountains_two_treasures_and_a_dual,
            );
            let order = ChildOrder::of(&state);
            assert_eq!(order.rank(&GameAction::PassPriority), 0);
            let tap = candidates(&state)
                .into_iter()
                .find(|action| matches!(
                    action,
                    GameAction::TapLandForMana { selection } if selection.mana_type == ManaType::Red
                ))
                .expect("a red row is offered");
            assert!(order.rank(&tap) > 0, "a tap follows the pass");
            let mut paid = state.clone();
            apply_as_current_for_simulation(&mut paid, tap).expect("the tap is legal");
            assert_eq!(ChildOrder::of(&paid).rank(&GameAction::PassPriority), 0);
        }

        /// CR 601.2h: three red sources can't pay `{R}{R}{R}{R}`, so a node of
        /// that payment has no child worth a reducer step.
        #[test]
        fn a_payment_short_of_useful_mana_has_no_children() {
            let (state, _) = payment_state(vec![ManaCostShard::Red; 4], |scenario| {
                (0..3)
                    .map(|_| scenario.add_basic_land(P0, ManaColor::Red))
                    .collect()
            });
            let pruning = capture(&state).expect("a plain board can be pruned");
            assert_eq!(pruning.useful_supply(&state), Some(3));
            assert!(pruning
                .prune_children(&state, candidates(&state))
                .is_empty());
        }

        #[test]
        fn permuted_pure_steps_are_one_visit() {
            let mut state = GameState::new_two_player(1);
            state.waiting_for = WaitingFor::ManaPayment {
                player: PlayerId(0),
                convoke_mode: None,
            };
            let tap = |id: u64| GameAction::ActivateAbility {
                source_id: ObjectId(id),
                ability_index: 0,
                payment_mode: crate::types::game_state::CastPaymentMode::Auto,
            };
            let node = |root_index: usize, steps: Vec<Vec<GameAction>>| WitnessNode {
                root_index,
                root_action: GameAction::PassPriority,
                root_successor: state.clone(),
                root_events: Vec::new(),
                state: state.clone(),
                events: Vec::new(),
                remaining_actions: None,
                path: Vec::new(),
                steps: Some(steps),
            };
            let mut visited = VisitedPureStates::default();
            assert!(visited.first_visit(&node(0, vec![vec![tap(1)], vec![tap(2)]])));
            assert!(!visited.first_visit(&node(0, vec![vec![tap(2)], vec![tap(1)]])));
            assert!(
                visited.first_visit(&node(1, vec![vec![tap(2)], vec![tap(1)]])),
                "each lane keeps its own visits"
            );
            assert!(visited.first_visit(&node(0, vec![vec![tap(1)]])));
        }

        /// CR 106.12a + CR 701.26a: a land that damages its controller when it
        /// becomes tapped makes a tap more than its mana.
        #[test]
        fn a_tap_trigger_turns_pruning_off() {
            let (state, _) = payment_state(vec![ManaCostShard::Red], |scenario| {
                vec![scenario
                    .add_land_from_oracle(
                        P0,
                        "City of Brass",
                        "Whenever City of Brass becomes tapped, it deals 1 damage to you.\n{T}: Add one mana of any color.",
                    )
                    .id()]
            });
            assert!(capture(&state).is_none());
        }

        /// CR 106.12b + CR 614.1a: a replacement that changes mana production.
        #[test]
        fn a_mana_production_replacement_turns_pruning_off() {
            let (state, _) = payment_state(vec![ManaCostShard::Red], |scenario| {
                vec![scenario
                    .add_enchantment_from_oracle(
                        P0,
                        "Mana Reflection",
                        "If you tap a permanent for mana, it produces twice as much of that mana instead.",
                    )
                    .id()]
            });
            assert!(capture(&state).is_none());
        }

        /// CR 609.4b: with mana spendable as though any color, any mana pays.
        #[test]
        fn a_spend_permission_turns_pruning_off() {
            let (state, _) = payment_state(vec![ManaCostShard::Red], |scenario| {
                vec![scenario
                    .add_enchantment_from_oracle(
                        P0,
                        "Spend Permission",
                        "You may spend mana as though it were mana of any color.",
                    )
                    .id()]
            });
            assert!(capture(&state).is_none());
        }

        /// CR 107.4b: a mana ability that costs generic mana can use any mana.
        #[test]
        fn a_generic_activation_cost_turns_pruning_off() {
            let (state, _) = payment_state(vec![ManaCostShard::Red], |scenario| {
                vec![scenario
                    .add_artifact_from_oracle(P0, "Signet", "{1}, {T}: Add {W}{U}.")
                    .id()]
            });
            assert!(capture(&state).is_none());
        }

        /// CR 107.4e: a filter land's hybrid activation cost makes both of its
        /// halves useful, so a source of either is kept.
        #[test]
        fn a_hybrid_activation_cost_keeps_both_halves_useful() {
            let (state, _) = payment_state(vec![ManaCostShard::Red], |scenario| {
                vec![scenario
                    .add_land_from_oracle(
                        P0,
                        "Filter Land",
                        "{T}: Add {C}.\n{W/U}, {T}: Add {W}{W}, {W}{U}, or {U}{U}.",
                    )
                    .id()]
            });
            let pruning = capture(&state).expect("a hybrid activation cost keeps pruning on");
            for mana_type in [ManaType::Red, ManaType::White, ManaType::Blue] {
                assert!(pruning.useful.contains(&mana_type), "{mana_type:?}");
            }
            assert!(!pruning.useful.contains(&ManaType::Green));
        }

        fn activation(state: &GameState, source_id: ObjectId) -> GameAction {
            candidates(state)
                .into_iter()
                .find(|action| source(action) == Some(source_id))
                .expect("the source's mana ability is offered")
        }

        const BLOOD_PET: &str = "Sacrifice this creature: Add {B}.";
        const DEATHBLOOM_RITUALIST: &str = "{T}: Add X mana of any one color, where X is the number of creature cards in your graveyard.";
        const MAYHEM_DEVIL: &str =
            "Whenever a player sacrifices a permanent, this creature deals 1 damage to any target.";
        const CIRCLE_OF_DREAMS_DRUID: &str = "{T}: Add {G} for each creature you control.";

        /// With `{G}{G}` owed and a creature card in the graveyard, sacrificing
        /// the `{B}` source raises what the graveyard-counting source adds to
        /// `{G}{G}`, so that board isn't pruned at all. Where pruning is on, a
        /// sacrifice is still never a pure step, with or without a sacrifice
        /// trigger on the board, so its `{B}` is never pruned.
        #[test]
        fn a_self_sacrifice_is_never_a_pure_step() {
            let (state, ids) = payment_state(vec![ManaCostShard::Green; 2], |scenario| {
                scenario.add_creature_to_graveyard(P0, "Grizzly Bears", 2, 2);
                vec![
                    scenario
                        .add_creature_from_oracle(P0, "Blood Pet", 1, 1, BLOOD_PET)
                        .id(),
                    scenario
                        .add_creature_from_oracle(
                            P0,
                            "Deathbloom Ritualist",
                            3,
                            3,
                            DEATHBLOOM_RITUALIST,
                        )
                        .id(),
                ]
            });
            assert!(capture(&state).is_none());
            assert_eq!(
                pure_step_mana_types(&state, P0, &activation(&state, ids[0])),
                None
            );
            for devil in [false, true] {
                let (state, ids) = payment_state(vec![ManaCostShard::Green; 2], |scenario| {
                    if devil {
                        scenario.add_creature_from_oracle(P0, "Mayhem Devil", 3, 3, MAYHEM_DEVIL);
                    }
                    vec![
                        scenario
                            .add_creature_from_oracle(P0, "Blood Pet", 1, 1, BLOOD_PET)
                            .id(),
                        scenario.add_basic_land(P0, ManaColor::Green),
                    ]
                });
                let pruning = capture(&state).expect("nothing watches mana here");
                let sacrifice = activation(&state, ids[0]);
                assert_eq!(pure_step_mana_types(&state, P0, &sacrifice), None);
                assert!(
                    pruning
                        .prune_children(&state, candidates(&state))
                        .contains(&sacrifice),
                    "devil {devil}: the sacrifice stays a child"
                );
                assert!(!pruning.source_is_dead(&state, &sacrifice));
            }
        }

        /// A source that adds one mana per creature adds more before a
        /// creature is sacrificed than after, so tapping it is not a pure
        /// step, and the board isn't pruned at all.
        #[test]
        fn a_source_that_counts_the_board_is_not_a_pure_step() {
            let (state, ids) = payment_state(vec![ManaCostShard::Green; 2], |scenario| {
                vec![
                    scenario
                        .add_creature_from_oracle(
                            P0,
                            "Circle of Dreams Druid",
                            1,
                            1,
                            CIRCLE_OF_DREAMS_DRUID,
                        )
                        .id(),
                    scenario
                        .add_creature_from_oracle(P0, "Blood Pet", 1, 1, BLOOD_PET)
                        .id(),
                ]
            });
            let druid = activation(&state, ids[0]);
            assert_eq!(pure_step_mana_types(&state, P0, &druid), None);
            assert!(capture(&state).is_none());
        }

        /// CR 106.12b + CR 614.1a: a floating replacement that makes a land's
        /// mana black, with `{B}` owed, is found by the engine's own lookup, so
        /// there is no pruning and the Forest isn't dropped as useless.
        #[test]
        fn a_floating_mana_replacement_turns_pruning_off() {
            let (mut state, ids) = payment_state(vec![ManaCostShard::Black], |scenario| {
                vec![scenario.add_basic_land(P0, ManaColor::Green)]
            });
            let pruning = capture(&state).expect("a plain board can be pruned");
            assert!(
                pruning.source_is_dead(&state, &activation(&state, ids[0])),
                "reach: without the replacement the Forest can't pay {{B}}"
            );
            state.pending_damage_replacements.push(
                crate::types::ability::ReplacementDefinition::new(
                    crate::types::ReplacementEvent::ProduceMana,
                )
                .mana_modification(
                    crate::types::ability::ManaModification::ReplaceWith {
                        mana_type: ManaType::Black,
                    },
                ),
            );
            assert!(capture(&state).is_none());
        }
        /// Whether `state`'s witness, finishing its search, would call
        /// `action` unpayable: the batch is complete and `action` uncertified.
        fn completes_without(state: &GameState, action: &GameAction) -> bool {
            let actions = candidates(state);
            let index = actions
                .iter()
                .position(|candidate| candidate == action)
                .expect("the action is offered");
            let batch = witness_payment_continuations(state, &actions);
            batch.status == PaymentContinuationBatchStatus::Complete
                && batch.successors[index].is_none()
        }

        /// Whether `state`'s witness certifies `action`.
        fn certifies(state: &GameState, action: &GameAction) -> bool {
            let actions = candidates(state);
            let index = actions
                .iter()
                .position(|candidate| candidate == action)
                .expect("the action is offered");
            witness_payment_continuations(state, &actions).successors[index].is_some()
        }

        /// Off-color lands that pay nothing. They raise the witness's bound,
        /// so a search that wrongly drops a source finishes and reports the
        /// payment as impossible instead of running out.
        const DEAD_LANDS: usize = 4;

        const OMNATH: &str = "You don't lose unspent green mana as steps and phases end.\nOmnath gets +1/+1 for each unspent green mana you have.";
        const ALENA: &str = "First strike\n{T}: Add an amount of {R} equal to the greatest power among creatures you control that entered this turn.";

        /// CR 106.4: with `{R}{R}{R}` owed, the second Forest's `{G}` pays
        /// nothing itself, but floating it makes the creature that entered
        /// this turn 3/3, so the source reading its power adds `{R}{R}{R}`.
        /// Unspent mana is read and a source adds a varying amount, so the
        /// board isn't pruned: the first Forest is never called unpayable, and
        /// once it is tapped the second Forest's root is certified.
        #[test]
        fn mana_that_raises_another_sources_amount_turns_pruning_off() {
            let (state, ids) = payment_state(vec![ManaCostShard::Red; 3], |scenario| {
                scenario
                    .add_creature_from_oracle(P0, "Omnath, Locus of Mana", 1, 1, OMNATH)
                    .with_summoning_sickness();
                scenario.add_creature_from_oracle(P0, "Alena, Kessig Trapper", 4, 3, ALENA);
                for _ in 0..DEAD_LANDS {
                    scenario.add_basic_land(P0, ManaColor::White);
                }
                vec![
                    scenario.add_basic_land(P0, ManaColor::Green),
                    scenario.add_basic_land(P0, ManaColor::Green),
                ]
            });
            assert!(crate::game::mana_payment::has_unspent_mana_continuous_effects(&state));
            assert!(capture(&state).is_none());
            assert!(
                !completes_without(&state, &activation(&state, ids[0])),
                "the first Forest is never called unpayable"
            );
            let first_forest = activation(&state, ids[0]);
            let mut state = state;
            apply_as_current_for_simulation(&mut state, first_forest)
                .expect("the first Forest taps");
            assert!(capture(&state).is_none());
            assert!(
                certifies(&state, &activation(&state, ids[1])),
                "the second Forest's {{G}} is part of a payment"
            );
        }

        const ELF: &str = "{T}: Add {G}.";

        /// CR 110.5a + CR 611.3a: an effect reading whether creatures are
        /// tapped could change as a source taps, so it turns pruning off.
        #[test]
        fn an_effect_reading_tapped_status_turns_pruning_off() {
            for anthem in [false, true] {
                let (state, _) = payment_state(vec![ManaCostShard::Green], |scenario| {
                    if anthem {
                        scenario.add_enchantment_from_oracle(
                            P0,
                            "Untapped Anthem",
                            "Untapped creatures you control get +1/+1.",
                        );
                    }
                    vec![scenario.add_creature_from_oracle(P0, "Elf", 1, 1, ELF).id()]
                });
                let reads_untapped = state.objects.values().any(|object| {
                    object.static_definitions.iter_all().any(|definition| {
                        definition.affected.as_ref().is_some_and(|filter| {
                            filter_grammar_any(filter, &|node| {
                                matches!(node, FilterGrammarNode::Prop(FilterProp::Untapped))
                            })
                        })
                    })
                });
                assert_eq!(
                    reads_untapped, anthem,
                    "reach: the anthem reads untapped status"
                );
                assert_eq!(capture(&state).is_none(), anthem, "anthem {anthem}");
            }
        }

        fn creatures_with(props: Vec<FilterProp>) -> TargetFilter {
            TargetFilter::Typed(crate::types::ability::TypedFilter::creature().properties(props))
        }

        /// Whether a `{G}` payment with one `{G}` creature is still pruned once
        /// `definition` is a static ability of that creature.
        fn pruned_with_static(definition: StaticDefinition) -> bool {
            let (mut state, ids) = payment_state(vec![ManaCostShard::Green], |scenario| {
                vec![scenario.add_creature_from_oracle(P0, "Elf", 1, 1, ELF).id()]
            });
            assert!(
                capture(&state).is_some(),
                "reach: the plain board is pruned"
            );
            state
                .objects
                .get_mut(&ids[0])
                .expect("the creature is on the battlefield")
                .static_definitions
                .push(definition);
            capture(&state).is_some()
        }

        /// CR 611.2a + CR 611.2b: a transient effect lasting for as long as a
        /// permanent is tapped, or until a permanent becomes tapped, can change
        /// as a source taps, so it turns pruning off; one lasting until end of
        /// turn doesn't.
        #[test]
        fn a_transient_effect_gated_on_tapping_turns_pruning_off() {
            let gated = [
                Duration::ForAsLongAs {
                    condition: crate::types::ability::StaticCondition::SourceIsTapped,
                },
                Duration::UntilEvent {
                    event: Box::new(crate::types::ability::TriggerDefinition::new(
                        crate::types::triggers::TriggerMode::Taps,
                    )),
                },
            ];
            for (duration, pruned) in gated
                .into_iter()
                .map(|duration| (duration, false))
                .chain([(Duration::UntilEndOfTurn, true)])
            {
                let (mut state, ids) = payment_state(vec![ManaCostShard::Green], |scenario| {
                    vec![scenario.add_creature_from_oracle(P0, "Elf", 1, 1, ELF).id()]
                });
                assert!(
                    capture(&state).is_some(),
                    "reach: the plain board is pruned"
                );
                state
                    .transient_continuous_effects
                    .push_back(TransientContinuousEffect {
                        id: 1,
                        source_id: ids[0],
                        controller: P0,
                        timestamp: 1,
                        duration: duration.clone(),
                        affected: TargetFilter::SelfRef,
                        affected_recipient: None,
                        modifications: vec![ContinuousModification::AddPower { value: 1 }],
                        condition: None,
                        duration_subject: None,
                        duration_event_source: None,
                        end_permission: None,
                        granting_object: None,
                        source_name: String::new(),
                        bound_actor: None,
                    });
                assert_eq!(capture(&state).is_some(), pruned, "{duration:?}");
            }
        }

        /// CR 613.1f: an object with every activated or triggered ability of
        /// the tapped creatures gains or loses abilities as a source taps, so
        /// the grant turns pruning off; a grant from every creature doesn't.
        #[test]
        fn granting_the_abilities_of_tapped_creatures_turns_pruning_off() {
            for (props, pruned) in [(vec![FilterProp::Tapped], false), (Vec::new(), true)] {
                let grants = [
                    ContinuousModification::GrantAllActivatedAbilitiesOf {
                        source: creatures_with(props.clone()),
                        cap: None,
                        kind: None,
                    },
                    ContinuousModification::GrantAllTriggeredAbilitiesOf {
                        source: creatures_with(props.clone()),
                    },
                ];
                for grant in grants {
                    let definition = StaticDefinition::continuous()
                        .affected(TargetFilter::SelfRef)
                        .modifications(vec![grant.clone()]);
                    assert_eq!(pruned_with_static(definition), pruned, "{grant:?}");
                }
            }
        }

        /// CR 602.5: a ban on activating the abilities of untapped creatures
        /// stops applying to a source as it taps, so it turns pruning off; a ban
        /// that doesn't read tapped status doesn't.
        #[test]
        fn an_activation_ban_reading_tapped_status_turns_pruning_off() {
            for (props, pruned) in [(vec![FilterProp::Untapped], false), (Vec::new(), true)] {
                let ban = StaticDefinition::new(StaticMode::CantBeActivated {
                    who: crate::types::statics::ProhibitionScope::Opponents,
                    source_filter: creatures_with(props),
                    exemption: crate::types::statics::ActivationExemption::None,
                    kind: None,
                });
                assert_eq!(pruned_with_static(ban), pruned);
            }
        }

        /// CR 601.2h + CR 118.3: one of two otherwise identical `{G}` creatures
        /// is chosen for an "untapped creature" sacrifice taken after the mana
        /// is paid. Tapping it would make that sacrifice illegal, so both stay
        /// children: the Island is never called unpayable, and once it is
        /// tapped, tapping the other creature pays and tapping the chosen one
        /// doesn't.
        #[test]
        fn a_source_chosen_for_a_deferred_sacrifice_is_searched_apart() {
            let mut scenario = GameScenario::new();
            scenario.at_phase(crate::types::phase::Phase::PreCombatMain);
            let spell = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Witness Spell",
                    true,
                    "As an additional cost to cast this spell, sacrifice an untapped creature.\nDraw a card.",
                )
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Blue, ManaCostShard::Green],
                    generic: 0,
                })
                .id();
            let island = scenario.add_basic_land(P0, ManaColor::Blue);
            for _ in 0..DEAD_LANDS {
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            let chosen = scenario.add_creature_from_oracle(P0, "Elf", 1, 1, ELF).id();
            let twin = scenario.add_creature_from_oracle(P0, "Elf", 1, 1, ELF).id();
            let mut runner = scenario.build();
            let card_id = runner.state().objects[&spell].card_id;
            runner
                .act(GameAction::CastSpell {
                    object_id: spell,
                    card_id,
                    targets: Vec::new(),
                    payment_mode: crate::types::game_state::CastPaymentMode::Manual,
                })
                .expect("the cast asks for the creature to sacrifice");
            runner
                .act(GameAction::SelectCards {
                    cards: vec![chosen],
                })
                .expect("the sacrifice is chosen");
            let state = runner.state().clone();
            assert!(matches!(state.waiting_for, WaitingFor::ManaPayment { .. }));
            assert!(
                state
                    .pending_cast
                    .as_deref()
                    .expect("the cast is pending")
                    .deferred_sacrificed_permanents
                    .iter()
                    .any(|sacrifice| matches!(
                        sacrifice,
                        crate::types::game_state::DeferredSpellSacrifice::Selected { object_id, .. }
                            if *object_id == chosen
                    )),
                "reach: the sacrifice waits for the mana payment"
            );
            let pruning = capture(&state).expect("a plain board can be pruned");
            let kept = pruning.prune_children(&state, candidates(&state));
            assert!(kept.contains(&activation(&state, chosen)));
            assert!(kept.contains(&activation(&state, twin)));
            assert!(
                !completes_without(&state, &activation(&state, island)),
                "the Island is never called unpayable"
            );
            runner
                .act(activation(&state, island))
                .expect("the Island pays {U}");
            let state = runner.state().clone();
            let actions = candidates(&state);
            let batch = witness_payment_continuations(&state, &actions);
            assert_eq!(batch.status, PaymentContinuationBatchStatus::Complete);
            let certified = |source_id: ObjectId| {
                let index = actions
                    .iter()
                    .position(|action| source(action) == Some(source_id))
                    .expect("the source's mana ability is offered");
                batch.successors[index].is_some()
            };
            assert!(
                !certified(chosen),
                "tapping the chosen creature breaks its sacrifice"
            );
            assert!(certified(twin), "tapping the other one pays {{G}}");
        }

        const CHOSEN_COLOR_ROCK: &str = "{T}: Add one mana of the chosen color.";

        /// A "chosen color" source is pure only when it holds its own choice;
        /// otherwise the engine reads the game's last named choice.
        #[test]
        fn a_chosen_color_source_is_pure_only_with_its_own_choice() {
            for own_choice in [false, true] {
                let (mut state, ids) = payment_state(vec![ManaCostShard::Red], |scenario| {
                    vec![scenario
                        .add_artifact_from_oracle(P0, "Chosen Rock", CHOSEN_COLOR_ROCK)
                        .id()]
                });
                if own_choice {
                    state
                        .objects
                        .get_mut(&ids[0])
                        .expect("the rock is on the battlefield")
                        .chosen_attributes
                        .push(crate::types::ability::ChosenAttribute::Color(
                            ManaColor::Red,
                        ));
                }
                let object = &state.objects[&ids[0]];
                let ability = object
                    .abilities
                    .iter()
                    .find(|ability| crate::types::ability::is_mana_ability(ability))
                    .expect("the rock has a mana ability");
                assert!(
                    matches!(
                        &*ability.effect,
                        Effect::Mana {
                            produced: ManaProduction::ChosenColor { .. },
                            ..
                        }
                    ),
                    "reach: the rock adds the chosen color"
                );
                assert_eq!(pure_mana_ability(object, ability), own_choice);
            }
        }
    }
}
