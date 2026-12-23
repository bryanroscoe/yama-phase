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
    FilterProp, ManaProduction, PlayerFilter, QuantityExpr, QuantityRef, SacrificeCost,
    StaticDefinition, TargetFilter,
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
use crate::types::keywords::Keyword;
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
    /// Whether pruning was enabled for the run: the search was allowed to skip
    /// branches no payment needs (mana that pays nothing owed, and a payment
    /// short of the useful mana left).
    #[cfg(feature = "test-support")]
    pub pruning_enabled: bool,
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
    #[cfg(feature = "test-support")]
    if let Some(counters) = &mut counters {
        counters.pruning_enabled = pruning.is_some();
    }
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
            || continuous_effects_read_tap_or_pool(state)
            || commit_costs_read_tap_or_pool(pending)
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

/// CR 106.4 + CR 110.5a + CR 611.2b + CR 611.3a: whether a continuous effect
/// or a static ability could change as a permanent becomes tapped or mana is
/// added: one with a condition (conditions aren't inspected, so any one
/// counts), an effect lasting until a tap or mana event, or one with a filter,
/// value, cost, or keyword that reads tapped status or unspent mana in its
/// affected objects, its mode, or its modifications.
fn continuous_effects_read_tap_or_pool(state: &GameState) -> bool {
    // CR 113.6 + CR 604.1: every static ability that functions where its
    // object is, of any mode.
    state.objects.values().any(|object| {
        object.static_definitions.iter_all().any(|definition| {
            crate::game::functioning_abilities::static_functions_in_zone(object, definition)
                && static_definition_reads_tap_or_pool(definition)
        })
    }) || state
        .transient_continuous_effects
        .iter()
        .any(transient_effect_reads_tap_or_pool)
}

/// CR 601.2h: whether a cost the cast pays at its payment commit, after the
/// mana abilities, reads tapped status or unspent mana: the filter of a
/// sacrifice (a "sacrifice all" set is determined at the commit), any held tap
/// reservation, a required additional cost, or a life-gain cost still unpaid. A
/// cast suspended mid-commit, or holding an activation's cost snapshot, isn't
/// inspected, so it counts too.
fn commit_costs_read_tap_or_pool(pending: &PendingCast) -> bool {
    use crate::types::game_state::{DeferredLifeGainCost, DeferredSpellSacrifice};
    let PendingCast {
        deferred_sacrificed_permanents,
        deferred_tapped_permanents,
        deferred_required_additional_cost,
        deferred_life_gain_cost,
        activation_cost_snapshot,
        prepaid_finalization,
        // A random or whole-hand discard reads only the hand.
        deferred_hand_discard_cost: _,
        // A fixed amount of energy.
        unpaid_replicate_energy: _,
        // Paid or chosen before the mana window, or read at resolution.
        linked_exile: _,
        object_id: _,
        ability: _,
        convoked_creatures: _,
        delved_cards: _,
        cancel_restore_prepared_source: _,
        blight_in_flight: _,
        alt_cost_grant_source: _,
        additional_cost_queue: _,
        additional_cost_prompt: _,
        paying_additional_cost: _,
        accepted_cost_reductions: _,
        cost_reduction_election: _,
        activation_trigger_collection: _,
        cost: _,
        base_cost: _,
        declared_mana_additions: _,
        activation_cost: _,
        additional_cost_flow: _,
        deferred_modal_choice: _,
        target_constraints: _,
        alternative_cost_keyword: _,
        card_id: _,
        prepaid_actual_mana_spent: _,
        activation_cost_paused_on_draw: _,
        activation_ability_index: _,
        pending_loyalty_activation_player: _,
        crime_candidate: _,
        casting_variant: _,
        casting_permission_index: _,
        cast_timing_permission: _,
        distribute: _,
        origin_zone: _,
        object_cost_origin: _,
        deferred_discard_origin: _,
        additional_cost_source: _,
        additional_cost_payment_mode: _,
        deferred_target_selection: _,
        chosen_modes: _,
        additional_cost_decided: _,
        keyword_queue_before_targets: _,
        alternative_cost_election: _,
        declared_kickers_to_pay: _,
        declined_kickers: _,
        pinned_pool_units: _,
        payment_mode: _,
        assist_state: _,
        activation_residual: _,
        activation_target_selection: _,
        activation_cost_committed: _,
        activation_phyrexian_intent: _,
        restore_face_down_in_origin_zone: _,
    } = pending;
    activation_cost_snapshot.is_some()
        || prepaid_finalization.is_some()
        || deferred_sacrificed_permanents
            .iter()
            .any(|sacrifice| match sacrifice {
                DeferredSpellSacrifice::Selected {
                    object_id: _,
                    filter,
                    instance: _,
                    payment_start: _,
                    origin: _,
                }
                | DeferredSpellSacrifice::All { filter, origin: _ } => {
                    filter_reads_tap_or_pool(filter)
                }
            })
        // CR 701.26a: a held tap reservation is paid only by permanents still
        // untapped at the commit.
        || !deferred_tapped_permanents.is_empty()
        || deferred_required_additional_cost
            .as_ref()
            .is_some_and(ability_cost_reads_tap_or_pool)
        || deferred_life_gain_cost
            .as_ref()
            .is_some_and(|cost| match cost {
                DeferredLifeGainCost::Unpaid { cost } => ability_cost_reads_tap_or_pool(cost),
                DeferredLifeGainCost::Owed {
                    recipients: _,
                    amount: _,
                    staged: _,
                    paused_on: _,
                } => false,
            })
}

/// Whether a node of the filter grammar reads what a pure step changes: a
/// permanent's tapped status (CR 110.5a), or unspent mana (CR 106.4) in a
/// value it compares against. The grammar walk reaches every filter nested in
/// those values.
fn reads_tap_or_pool(node: FilterGrammarNode<'_>) -> bool {
    match node {
        // A filter's own variant carries no value; its properties do.
        FilterGrammarNode::Filter(_) => false,
        FilterGrammarNode::Prop(prop) => filter_prop_reads_tap_or_pool(prop),
        FilterGrammarNode::Player(player) => player_filter_reads_tap_or_pool(player),
    }
}

fn filter_prop_reads_tap_or_pool(prop: &FilterProp) -> bool {
    match prop {
        FilterProp::Tapped | FilterProp::Untapped => true,
        FilterProp::Counters { count, .. }
        | FilterProp::Cmc { value: count, .. }
        | FilterProp::PtComparison { value: count, .. } => {
            crate::game::quantity::quantity_expr_uses_unspent_mana(count)
        }
        FilterProp::WithKeyword { value } | FilterProp::WithoutKeyword { value } => {
            keyword_reads_tap_or_pool(value)
        }
        // No value of their own; the grammar walk reaches any nested filter.
        FilterProp::Token
        | FilterProp::NonToken
        | FilterProp::RepresentedByCard
        | FilterProp::ControllerChoseLabel { .. }
        | FilterProp::ControllerMatches { .. }
        | FilterProp::WasPlayed
        | FilterProp::CastFromZone { .. }
        | FilterProp::CastThisTurn { .. }
        | FilterProp::Attacking { .. }
        | FilterProp::Blocking
        | FilterProp::BlockingSource
        | FilterProp::CombatRelation { .. }
        | FilterProp::BlockStatus { .. }
        | FilterProp::AttackingAlone
        | FilterProp::BlockingAlone
        | FilterProp::IsSaddled
        | FilterProp::SaddledSource
        | FilterProp::CrewedThisTurn { .. }
        | FilterProp::ConvokedSource
        | FilterProp::ProtectorMatches { .. }
        | FilterProp::HasHasteOrControlledSinceTurnBegan
        | FilterProp::HasKeywordKind { .. }
        | FilterProp::WithoutKeywordKind { .. }
        | FilterProp::CanEnchant { .. }
        | FilterProp::ManaValueParity { .. }
        | FilterProp::ManaCostIn { .. }
        | FilterProp::InZone { .. }
        | FilterProp::Owned { .. }
        | FilterProp::Foretold
        | FilterProp::HasAdventure
        | FilterProp::EnchantedBy
        | FilterProp::EquippedBy
        | FilterProp::AttachedTo { .. }
        | FilterProp::HasAttachment { .. }
        | FilterProp::HasAnyAttachmentOf { .. }
        | FilterProp::Another
        | FilterProp::OtherThanEarlierTargets
        | FilterProp::Unpaired
        | FilterProp::OtherThanTriggerObject
        | FilterProp::HasColor { .. }
        | FilterProp::PowerGTSource
        | FilterProp::ColorCount { .. }
        | FilterProp::CardTypeCount { .. }
        | FilterProp::ManaSymbolCount { .. }
        | FilterProp::HasSupertype { .. }
        | FilterProp::IsChosenCreatureType
        | FilterProp::MostPrevalentCreatureTypeIn { .. }
        | FilterProp::IsChosenColor
        | FilterProp::IsChosenCardType
        | FilterProp::MatchesLastChosenCardPredicate
        | FilterProp::HasSingleTarget
        | FilterProp::Modal
        | FilterProp::PrepareSpell
        | FilterProp::NotColor { .. }
        | FilterProp::NotSupertype { .. }
        | FilterProp::Suspected
        | FilterProp::Renowned
        | FilterProp::Goaded
        | FilterProp::Prepared
        | FilterProp::ToughnessGTPower
        | FilterProp::PowerExceedsBase
        | FilterProp::AnyOf { .. }
        | FilterProp::Not { .. }
        | FilterProp::InTrackedSet { .. }
        | FilterProp::Modified
        | FilterProp::Historic
        | FilterProp::NotHistoric
        | FilterProp::DifferentNameFrom { .. }
        | FilterProp::DistinctFrom { .. }
        | FilterProp::InAnyZone { .. }
        | FilterProp::SharesQuality { .. }
        | FilterProp::WasDealtDamageThisTurn
        | FilterProp::DealtDamageThisTurn { .. }
        | FilterProp::EnteredThisTurn
        | FilterProp::ControlledContinuouslySinceTurnBegan
        | FilterProp::ZoneChangedThisTurn { .. }
        | FilterProp::AttackedThisTurn { .. }
        | FilterProp::BlockedThisTurn
        | FilterProp::FoughtThisTurn
        | FilterProp::AttackedOrBlockedThisTurn
        | FilterProp::CountersPutOnThisTurn { .. }
        | FilterProp::FaceDown
        | FilterProp::Transformed
        | FilterProp::TargetsOnly { .. }
        | FilterProp::Targets { .. }
        | FilterProp::CouldBeTargetedByTriggeringSpell
        | FilterProp::HasXInManaCost
        | FilterProp::HasXInActivationCost
        | FilterProp::WasKicked
        | FilterProp::HasManaAbility
        | FilterProp::HasNoAbilities
        | FilterProp::Named { .. }
        | FilterProp::SameName
        | FilterProp::SameNameAsParentTarget
        | FilterProp::SameNameAsExiledBySource
        | FilterProp::NameMatchesAnyPermanent { .. }
        | FilterProp::IsCommander
        | FilterProp::SharesCreatureTypeWithCommander
        | FilterProp::Other { .. } => false,
    }
}

fn player_filter_reads_tap_or_pool(player: &PlayerFilter) -> bool {
    use crate::game::quantity::{quantity_expr_uses_unspent_mana, quantity_ref_uses_unspent_mana};
    match player {
        PlayerFilter::ControlsCount { count, .. } => quantity_expr_uses_unspent_mana(count),
        PlayerFilter::PlayerAttribute { attr, value, .. } => {
            quantity_ref_uses_unspent_mana(attr) || quantity_expr_uses_unspent_mana(value)
        }
        // No value of their own; the grammar walk reaches any nested filter.
        PlayerFilter::Controller
        | PlayerFilter::Opponent
        | PlayerFilter::DefendingPlayer
        | PlayerFilter::OpponentLostLife
        | PlayerFilter::OpponentGainedLife
        | PlayerFilter::HasLostTheGame
        | PlayerFilter::OpponentDealtDamage { .. }
        | PlayerFilter::OpponentAttacked { .. }
        | PlayerFilter::OpponentAttackingEnchantedPlayer
        | PlayerFilter::All
        | PlayerFilter::AllExcept { .. }
        | PlayerFilter::HighestSpeed
        | PlayerFilter::ZoneChangedThisWay
        | PlayerFilter::PerformedActionThisWay { .. }
        | PlayerFilter::OwnersOfCardsExiledBySource
        | PlayerFilter::TriggeringPlayer
        | PlayerFilter::TriggeringSourceController
        | PlayerFilter::OpponentOtherThanTriggering
        | PlayerFilter::OpponentOfTriggeringPlayer
        | PlayerFilter::OpponentOfTriggeringPlayerNotAttacked
        | PlayerFilter::VotedFor { .. }
        | PlayerFilter::ParentObjectTargetController
        | PlayerFilter::ChosenPlayer { .. }
        | PlayerFilter::ParentObjectTargetOwner
        | PlayerFilter::GrantingObjectCaster
        | PlayerFilter::AnyOf { .. }
        | PlayerFilter::TargetPlayer
        | PlayerFilter::DeclaredPlayers { .. }
        | PlayerFilter::TrackedSetPossessor { .. } => false,
    }
}

fn filter_reads_tap_or_pool(filter: &TargetFilter) -> bool {
    filter_grammar_any(filter, &reads_tap_or_pool)
}

fn quantity_reads_tap_or_pool(value: &QuantityExpr) -> bool {
    crate::game::quantity::quantity_expr_uses_unspent_mana(value)
        || quantity_expr_grammar_any(value, &reads_tap_or_pool)
}

fn quantity_ref_reads_tap_or_pool(value: &QuantityRef) -> bool {
    crate::game::quantity::quantity_ref_uses_unspent_mana(value)
        || quantity_ref_grammar_any(value, &reads_tap_or_pool)
}

/// Whether a cost reads tapped status or unspent mana in a filter or value it
/// carries. A tap or untap symbol reads its own source's status, tapping other
/// creatures reads theirs (CR 701.26a: only untapped permanents can be tapped),
/// and a cost that is an effect can't be inspected, so those count too.
fn ability_cost_reads_tap_or_pool(cost: &AbilityCost) -> bool {
    let optional =
        |filter: &Option<TargetFilter>| filter.as_ref().is_some_and(filter_reads_tap_or_pool);
    match cost {
        AbilityCost::Tap
        | AbilityCost::Untap
        | AbilityCost::TapCreatures {
            requirement: _,
            filter: _,
        }
        | AbilityCost::EffectCost { effect: _ }
        | AbilityCost::Unimplemented { description: _ } => true,
        AbilityCost::ManaDynamic {
            quantity: value,
            printed: _,
        }
        | AbilityCost::PayLife { amount: value }
        | AbilityCost::PayEnergy { amount: value }
        | AbilityCost::PaySpeed { amount: value } => quantity_reads_tap_or_pool(value),
        AbilityCost::Discard {
            count,
            filter,
            selection: _,
            self_scope: _,
        }
        | AbilityCost::Reveal {
            count,
            filter,
            shared_quality: _,
        } => quantity_reads_tap_or_pool(count) || optional(filter),
        AbilityCost::Exile {
            count: _,
            zone: _,
            filter,
        }
        | AbilityCost::ReturnToHand {
            count: _,
            filter,
            from_zone: _,
        }
        | AbilityCost::RemoveCounter {
            count: _,
            counter_type: _,
            target: filter,
            selection: _,
        } => optional(filter),
        AbilityCost::Sacrifice(SacrificeCost {
            target: filter,
            requirement: _,
        })
        | AbilityCost::ExileMaterials {
            materials: filter,
            count: _,
        }
        | AbilityCost::ExileWithAggregate {
            filter,
            function: _,
            property: _,
            comparator: _,
            value: _,
            zone: _,
        }
        | AbilityCost::UnattachFrom { filter, count: _ }
        | AbilityCost::Behold {
            count: _,
            filter,
            action: _,
            type_choice: _,
        } => filter_reads_tap_or_pool(filter),
        AbilityCost::PerCounter {
            counter: _,
            target,
            base,
        } => filter_reads_tap_or_pool(target) || ability_cost_reads_tap_or_pool(base),
        AbilityCost::Composite { costs } | AbilityCost::OneOf { costs } => {
            costs.iter().any(ability_cost_reads_tap_or_pool)
        }
        AbilityCost::Blight { count } => match count {
            crate::types::ability::BlightCount::Fixed(_) => false,
            crate::types::ability::BlightCount::AnnouncedX { maximum } => {
                quantity_reads_tap_or_pool(maximum)
            }
        },
        AbilityCost::Mana { cost: _ }
        | AbilityCost::Loyalty { amount: _ }
        | AbilityCost::SayPhrase { phrase: _ }
        | AbilityCost::CollectEvidence { amount: _ }
        | AbilityCost::Unattach
        | AbilityCost::Mill { count: _ }
        | AbilityCost::Exert
        | AbilityCost::Waterbend { cost: _ }
        | AbilityCost::NinjutsuFamily {
            variant: _,
            mana_cost: _,
        }
        | AbilityCost::KeywordCostOfCastSpell { keyword: _ }
        | AbilityCost::GetPlayerCounters {
            counter_kind: _,
            count: _,
        } => false,
    }
}

/// Whether a keyword's payload carries a filter, value, cost, or restriction
/// that reads tapped status or unspent mana.
fn keyword_reads_tap_or_pool(keyword: &Keyword) -> bool {
    use crate::types::keywords::{
        BestowCost, BlitzCost, BuybackCost, CyclingCost, DisguiseCost, EchoCost, EmbalmCost,
        EmergeCost, EntwineCost, EscapeCost, EternalizeCost, EvokeCost, FlashbackCost, MorphCost,
        ProtectionColorSet, ProtectionTarget, ReplicateCost,
    };
    match keyword {
        Keyword::Enchant(filter)
        | Keyword::Craft {
            cost: _,
            materials: filter,
            count: _,
        }
        | Keyword::Emerge(EmergeCost {
            mana_cost: _,
            sacrifice_filter: filter,
        })
        | Keyword::Protection(ProtectionTarget::Filter(filter))
        | Keyword::Protection(ProtectionTarget::EachColor(ProtectionColorSet::ColorsOf(filter))) => {
            filter_reads_tap_or_pool(filter)
        }
        Keyword::Replicate(ReplicateCost::TapOne(filter)) => filter_reads_tap_or_pool(filter),
        Keyword::Affinity(filter) => filter_reads_tap_or_pool(&TargetFilter::Typed(filter.clone())),
        Keyword::Mobilize(value) | Keyword::Firebending(value) => quantity_reads_tap_or_pool(value),
        Keyword::Ward(cost) => ward_cost_reads_tap_or_pool(cost),
        Keyword::Crew {
            power: _,
            once_per_turn,
        } => once_per_turn
            .as_deref()
            .is_some_and(|restriction| !restriction_ignores_pure_steps(restriction)),
        Keyword::CumulativeUpkeep(cost)
        | Keyword::Escalate(cost)
        | Keyword::Bestow(BestowCost::NonMana(cost))
        | Keyword::Embalm(EmbalmCost::NonMana(cost))
        | Keyword::Eternalize(EternalizeCost::NonMana(cost))
        | Keyword::Cycling(CyclingCost::NonMana(cost))
        | Keyword::Flashback(FlashbackCost::NonMana(cost))
        | Keyword::Morph(MorphCost::NonMana(cost))
        | Keyword::Escape(EscapeCost::NonMana(cost))
        | Keyword::Evoke(EvokeCost::NonMana(cost))
        | Keyword::Blitz(BlitzCost::NonMana(cost))
        | Keyword::Buyback(BuybackCost::NonMana(cost))
        | Keyword::Echo(EchoCost::NonMana(cost))
        | Keyword::Entwine(EntwineCost::NonMana(cost)) => ability_cost_reads_tap_or_pool(cost),
        Keyword::Disguise(DisguiseCost::Reduced { cost: _, reduction }) => {
            reduction.condition.is_some() || quantity_reads_tap_or_pool(&reduction.count)
        }
        Keyword::Bestow(BestowCost::Mana(_))
        | Keyword::Embalm(EmbalmCost::Mana(_))
        | Keyword::Eternalize(EternalizeCost::Mana(_))
        | Keyword::Cycling(CyclingCost::Mana(_))
        | Keyword::Flashback(FlashbackCost::Mana(_))
        | Keyword::Morph(MorphCost::Mana(_))
        | Keyword::Escape(EscapeCost::Mana(_))
        | Keyword::Evoke(EvokeCost::Mana(_))
        | Keyword::Blitz(BlitzCost::Mana(_))
        | Keyword::Buyback(BuybackCost::Mana(_))
        | Keyword::Echo(EchoCost::Mana(_))
        | Keyword::Entwine(EntwineCost::Mana(_))
        | Keyword::Disguise(DisguiseCost::Mana(_))
        | Keyword::Replicate(ReplicateCost::Mana(_) | ReplicateCost::PayEnergy(_)) => false,
        Keyword::Protection(
            ProtectionTarget::Color(_)
            | ProtectionTarget::CardType(_)
            | ProtectionTarget::Quality(_)
            | ProtectionTarget::Multicolored
            | ProtectionTarget::ChosenColor
            | ProtectionTarget::ChosenCardType
            | ProtectionTarget::ChosenCardName
            | ProtectionTarget::ChosenPlayer
            | ProtectionTarget::Everything
            | ProtectionTarget::FromPlayer(_)
            | ProtectionTarget::EachColor(
                ProtectionColorSet::OutsideCommanderColorIdentity
                | ProtectionColorSet::AmongPermanentsYouControl,
            )
            | ProtectionTarget::RingBearers,
        ) => false,
        // Colors, names, labels, types, counts, and mana costs.
        Keyword::HexproofFrom(_)
        | Keyword::Companion(_)
        | Keyword::Gift(_)
        | Keyword::Bloodthirst(_)
        | Keyword::Partner(_)
        | Keyword::Devour { n: _, quality: _ }
        | Keyword::EtbCounter {
            counter_type: _,
            count: _,
        }
        | Keyword::Reinforce { count: _, cost: _ }
        | Keyword::Prototype {
            cost: _,
            power: _,
            toughness: _,
        }
        | Keyword::Impending {
            cost: _,
            counters: _,
        }
        | Keyword::Suspend { count: _, cost: _ }
        | Keyword::Typecycling {
            cost: _,
            subtype: _,
        }
        | Keyword::Splice {
            subtype: _,
            cost: _,
        }
        | Keyword::Awaken { count: _, cost: _ }
        | Keyword::Flying
        | Keyword::FirstStrike
        | Keyword::DoubleStrike
        | Keyword::Trample
        | Keyword::TrampleOverPlaneswalkers
        | Keyword::Deathtouch
        | Keyword::Lifelink
        | Keyword::Vigilance
        | Keyword::Haste
        | Keyword::Reach
        | Keyword::Defender
        | Keyword::Menace
        | Keyword::Indestructible
        | Keyword::Hexproof
        | Keyword::Shroud
        | Keyword::Flash
        | Keyword::Fear
        | Keyword::Intimidate
        | Keyword::Skulk
        | Keyword::Shadow
        | Keyword::Horsemanship
        | Keyword::Wither
        | Keyword::Infect
        | Keyword::Afflict(_)
        | Keyword::StartingIntensity(_)
        | Keyword::Prowess
        | Keyword::Undying
        | Keyword::Persist
        | Keyword::Cascade
        | Keyword::Exalted
        | Keyword::Flanking
        | Keyword::Evolve
        | Keyword::Extort
        | Keyword::Exploit
        | Keyword::Explore
        | Keyword::Ascend
        | Keyword::Storied
        | Keyword::StartYourEngines
        | Keyword::Dredge(_)
        | Keyword::Modular(_)
        | Keyword::Renown(_)
        | Keyword::Fabricate(_)
        | Keyword::Annihilator(_)
        | Keyword::Bushido(_)
        | Keyword::Frenzy(_)
        | Keyword::Tribute(_)
        | Keyword::Soulbond
        | Keyword::Unearth(_)
        | Keyword::Convoke
        | Keyword::Waterbend
        | Keyword::Delve
        | Keyword::Devoid
        | Keyword::Changeling
        | Keyword::Phasing
        | Keyword::Battlecry
        | Keyword::Decayed
        | Keyword::Unleash
        | Keyword::Riot
        | Keyword::Afterlife(_)
        | Keyword::Reconfigure(_)
        | Keyword::LivingWeapon
        | Keyword::JobSelect
        | Keyword::TotemArmor
        | Keyword::Fading(_)
        | Keyword::Vanishing(_)
        | Keyword::Kicker(_)
        | Keyword::Equip(_)
        | Keyword::Landwalk(_)
        | Keyword::Rampage(_)
        | Keyword::Absorb(_)
        | Keyword::Ninjutsu(_)
        | Keyword::CommanderNinjutsu(_)
        | Keyword::Prowl(_)
        | Keyword::Megamorph(_)
        | Keyword::Mayhem(_)
        | Keyword::Madness(_)
        | Keyword::Miracle(_)
        | Keyword::Dash(_)
        | Keyword::Harmonize(_)
        | Keyword::Foretell(_)
        | Keyword::Mutate(_)
        | Keyword::Disturb(_)
        | Keyword::Overload(_)
        | Keyword::Spectacle(_)
        | Keyword::Surge(_)
        | Keyword::Encore(_)
        | Keyword::Casualty(_)
        | Keyword::Outlast(_)
        | Keyword::Scavenge(_)
        | Keyword::Fortify(_)
        | Keyword::Plot(_)
        | Keyword::Offspring(_)
        | Keyword::LevelUp(_)
        | Keyword::Banding
        | Keyword::BandsWithOther(_)
        | Keyword::Epic
        | Keyword::Fuse
        | Keyword::Gravestorm
        | Keyword::Haunt
        | Keyword::Hideaway(_)
        | Keyword::Improvise
        | Keyword::Ingest
        | Keyword::Melee
        | Keyword::Mentor
        | Keyword::Myriad
        | Keyword::Provoke
        | Keyword::Rebound
        | Keyword::Retrace
        | Keyword::Ripple(_)
        | Keyword::SplitSecond
        | Keyword::Storm
        | Keyword::Totem
        | Keyword::Warp(_)
        | Keyword::Sneak(_)
        | Keyword::WebSlinging(_)
        | Keyword::Discover(_)
        | Keyword::Spree
        | Keyword::Tiered
        | Keyword::Ravenous
        | Keyword::Daybound
        | Keyword::Nightbound
        | Keyword::Enlist
        | Keyword::ReadAhead
        | Keyword::Compleated
        | Keyword::Conspire
        | Keyword::Demonstrate
        | Keyword::Dethrone
        | Keyword::DoubleTeam
        | Keyword::LivingMetal
        | Keyword::Poisonous(_)
        | Keyword::Amplify(_)
        | Keyword::Graft(_)
        | Keyword::Toxic(_)
        | Keyword::Saddle(_)
        | Keyword::Teamwork(_)
        | Keyword::Soulshift(_)
        | Keyword::Backup(_)
        | Keyword::Squad(_)
        | Keyword::Bargain
        | Keyword::Sunburst
        | Keyword::Champion(_)
        | Keyword::Training
        | Keyword::Assist
        | Keyword::Augment
        | Keyword::Aftermath
        | Keyword::JumpStart
        | Keyword::Cipher
        | Keyword::Transmute(_)
        | Keyword::Transfigure(_)
        | Keyword::Recover(_)
        | Keyword::Cleave(_)
        | Keyword::Undaunted
        | Keyword::Paradigm
        | Keyword::Station
        | Keyword::ForMirrodin
        | Keyword::MoreThanMeetsTheEye(_)
        | Keyword::Freerunning(_)
        | Keyword::Increment
        | Keyword::Specialize(_)
        | Keyword::Offering(_)
        | Keyword::Unknown(_) => false,
    }
}

fn ward_cost_reads_tap_or_pool(cost: &crate::types::keywords::WardCost) -> bool {
    use crate::types::keywords::WardCost;
    match cost {
        WardCost::Discard {
            count: _,
            filter,
            selection: _,
        } => filter.as_ref().is_some_and(filter_reads_tap_or_pool),
        WardCost::Sacrifice { count: _, filter } => filter_reads_tap_or_pool(filter),
        WardCost::Compound(costs) => costs.iter().any(ward_cost_reads_tap_or_pool),
        WardCost::Mana(_)
        | WardCost::Blight(_)
        | WardCost::PayLife(_)
        | WardCost::PayLifeEqualToPower
        | WardCost::Waterbend(_)
        | WardCost::GetPlayerCounters {
            counter_kind: _,
            count: _,
        } => false,
    }
}

fn transient_effect_reads_tap_or_pool(effect: &TransientContinuousEffect) -> bool {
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
        || filter_reads_tap_or_pool(affected)
        || modifications.iter().any(modification_reads_tap_or_pool)
}

fn static_definition_reads_tap_or_pool(definition: &StaticDefinition) -> bool {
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
        || affected.as_ref().is_some_and(filter_reads_tap_or_pool)
        || static_mode_reads_tap_or_pool(mode)
        || modifications.iter().any(modification_reads_tap_or_pool)
}

/// Whether a static ability's mode carries a filter, value, cost, or keyword
/// that reads tapped status or unspent mana. A permanent's entering
/// modifications are read only as it enters, and a permission to spend mana
/// is read through the cast it applies to (`pending_cast_has_mana_spend_permission`).
fn static_mode_reads_tap_or_pool(mode: &StaticMode) -> bool {
    let optional =
        |filter: &Option<TargetFilter>| filter.as_ref().is_some_and(filter_reads_tap_or_pool);
    let count =
        |count: &Option<QuantityRef>| count.as_ref().is_some_and(quantity_ref_reads_tap_or_pool);
    let extra = |extra: &Option<crate::types::statics::CastExtraCost>| {
        extra
            .as_ref()
            .is_some_and(|extra| ability_cost_reads_tap_or_pool(&extra.cost))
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
        | StaticMode::MaxUntapPerType { filter, max: _ } => filter_reads_tap_or_pool(filter),
        StaticMode::MustBeBlocked { by: filter }
        | StaticMode::MustBeBlockedByAll { blockers: filter }
        | StaticMode::PerTurnCastLimit {
            who: _,
            max: _,
            spell_filter: filter,
        } => optional(filter),
        StaticMode::ImposeAdditionalCost {
            cost,
            spell_filter: filter,
            action: _,
        } => ability_cost_reads_tap_or_pool(cost) || optional(filter),
        StaticMode::SuppressTriggers {
            source_filter,
            trigger_source_filter,
            events: _,
        } => filter_reads_tap_or_pool(source_filter) || optional(trigger_source_filter),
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
                    .is_some_and(|player| player_filter_grammar_any(player, &reads_tap_or_pool))
        }
        StaticMode::MaximumHandSize {
            modification: HandSizeModification::EqualTo(value),
        } => quantity_reads_tap_or_pool(value),
        StaticMode::MustAttackDefender {
            defender: RequiredDefender::Matching { filter },
        } => player_filter_grammar_any(filter, &reads_tap_or_pool),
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
            cost,
            timing_permission: _,
            frequency: _,
        }
        | StaticMode::AlternativeKeywordCost {
            keyword: _,
            cost,
            frequency: _,
        } => ability_cost_reads_tap_or_pool(cost),
        StaticMode::GraveyardCastPermission {
            frequency: _,
            play_mode: _,
            graveyard_destination_replacement: _,
            extra_cost,
            enters_with_counter: _,
            enter_tapped: _,
            required_cast_keyword: _,
            pool: _,
            cast_limit: _,
            mana_spend_permission: _,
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
            extra_cost,
            enters_with_counter: _,
            grantee: _,
        } => extra(extra_cost),
        StaticMode::TopOfLibraryCastPermission {
            library: _,
            mana_spend_permission: _,
            play_mode: _,
            frequency: _,
            alt_cost,
            enters_modifications: _,
        } => alt_cost
            .as_ref()
            .is_some_and(ability_cost_reads_tap_or_pool),
        StaticMode::CastWithKeyword { keyword } | StaticMode::CantHaveKeyword { keyword } => {
            keyword_reads_tap_or_pool(keyword)
        }
        StaticMode::CastFromHandFree {
            frequency: _,
            origin: _,
        }
        | StaticMode::DefilerCostReduction {
            color: _,
            life_cost: _,
            mana_reduction: _,
            reach: _,
        } => false,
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

/// Whether a continuous modification carries a filter, value, condition,
/// keyword, or granted static that reads tapped status or unspent mana. An
/// ability, trigger, or replacement it grants, or copies (CR 707.2), sits on
/// the object it modifies and is read there like a printed one.
fn modification_reads_tap_or_pool(modification: &ContinuousModification) -> bool {
    match modification {
        ContinuousModification::GrantAllActivatedAbilitiesOf {
            source,
            cap,
            kind: _,
        } => {
            filter_reads_tap_or_pool(source)
                || cap
                    .as_ref()
                    .is_some_and(|cap| !restriction_ignores_pure_steps(cap))
        }
        ContinuousModification::GrantAllTriggeredAbilitiesOf { source } => {
            filter_reads_tap_or_pool(source)
        }
        ContinuousModification::AddStaticMode { mode } => static_mode_reads_tap_or_pool(mode),
        ContinuousModification::GrantStaticAbility { definition } => {
            static_definition_reads_tap_or_pool(definition)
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
        } => quantity_reads_tap_or_pool(value),
        ContinuousModification::CopyValues {
            values: _,
            display: _,
        }
        | ContinuousModification::GrantAbility { definition: _ }
        | ContinuousModification::GrantTrigger { trigger: _ }
        | ContinuousModification::GrantReplacement { replacement: _ }
        | ContinuousModification::AddKeywordWithDerivedCost {
            kind: _,
            derivation: _,
        } => false,
        ContinuousModification::AddKeyword { keyword }
        | ContinuousModification::RemoveKeyword { keyword } => keyword_reads_tap_or_pool(keyword),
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
/// pure step changes. The permanents whose colors a production reads count
/// only through their characteristics unless its filter reads tapped status or
/// unspent mana. A production of what other permanents could produce never
/// does: CR 106.7 reads those permanents' own mana abilities, which may in turn
/// read any permanent's status, an opponent's included.
fn production_ignores_pure_steps(produced: &ManaProduction) -> bool {
    let fixed = |count: &QuantityExpr| matches!(count, QuantityExpr::Fixed { .. });
    let untimed = |filter: &TargetFilter| !filter_reads_tap_or_pool(filter);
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
        ManaProduction::AnyOneColorAmongPermanents { count, filter, .. } => {
            fixed(count) && untimed(filter)
        }
        ManaProduction::AnyProduceableBy { .. }
        | ManaProduction::DistinctColorsAmongPermanents { .. }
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
/// `None` when that cost can take mana of any type (a generic part), can use
/// another permanent's state (tapping or untapping another permanent, or
/// sacrificing one that isn't the source), or is a discard or life payment
/// whose amount or cards read tapped status or unspent mana (CR 602.2b +
/// CR 601.2f: the amount is fixed as the ability is activated).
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
        AbilityCost::Discard { .. } | AbilityCost::PayLife { .. } => {
            (!ability_cost_reads_tap_or_pool(cost)).then_some(())
        }
        AbilityCost::Mana {
            cost: ManaCost::NoCost,
        }
        | AbilityCost::Tap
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
}
