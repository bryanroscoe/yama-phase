use std::cell::{Cell, OnceCell};
use std::collections::{HashMap, HashSet};

use engine::game::casting::{
    activation_cost_before_target_selection, can_activate_ability_now, can_cast_object_now,
    can_pay_cost_after_auto_tap, exile_lands_playable_by_permission,
    graveyard_lands_playable_by_permission, object_permits_non_controller_activation,
    DisplayAlternativeSpellCast,
};
use engine::game::combat::{
    attacker_declaration_pending_for, blocker_constraints_for_player, get_valid_attack_targets,
    get_valid_blocker_ids, AttackTarget, CombatRequirement,
};
use engine::game::functioning_abilities::{
    active_trigger_definitions, static_opts_in_to_command_zone,
};
use engine::game::game_object::GameObject;
use engine::game::keywords::{has_flash, object_has_effective_keyword_kind};
use engine::game::mana_abilities::is_mana_ability;
use engine::game::players::{is_opponent, is_turn_player};
use engine::game::static_abilities::additional_land_drops;
use engine::game::triggers::phase_trigger_scoped_to_turn_of;
use engine::game::turn_control::turn_decision_maker;
use engine::game::turns::projected_turn_order;
use engine::types::ability::{
    AbilityCondition, AbilityDefinition, AbilityKind, ActivationRestriction,
    AttackersDeclaredCountSubject, CastingPermission, ContinuousModification, ControllerRef,
    CostCategory, DamageKindFilter, DelayedTriggerCondition, DigSource, Effect, LibraryPosition,
    ParsedCondition, PermissionGrantee, PlayerFilter, PlayerRelation, QuantityExpr, QuantityRef,
    ResolvedAbility, StaticCondition, TargetFilter, TargetRef, TriggerCondition, TriggerDefinition,
    TurnGate, TypeFilter, TypedFilter,
};
use engine::types::actions::GameAction;
use engine::types::card::LayoutKind;
use engine::types::card_type::CoreType;
use engine::types::game_state::{DelayedTrigger, GameState, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::keywords::{Keyword, KeywordKind};
use engine::types::mana::{ManaCost, ManaType, ManaUnit};
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::statics::StaticMode;
use engine::types::triggers::{AttackTargetFilter, TriggerMode};
use engine::types::zones::Zone;
use engine::types::StaticDefinition;

use crate::ability_chain::{collect_scoped_nodes, AbilityScope};
use crate::deck_knowledge::remaining_deck_view;
use crate::eval::StrategicIntent;
use crate::features::DeckFeatures;

use super::activation::turn_only;
use super::context::PolicyContext;
use super::registry::{DecisionKind, PolicyId, PolicyReason, PolicyVerdict, TacticalPolicy};
use super::ritual_sink::{
    activation_mana_cost, activation_mana_payable_now, alternative_cast_surface,
    bounded_display_alternative_spell_casts, cast_trigger_matches, delayed_event_triggers,
    front_face_display_spell_cost, is_cast_trigger_mode, own_cast_triggers_on,
    own_face_alternative_casts, own_spell_candidates, player_granted_statics,
    record_cast_and_resolution, sacrifices_a_source_the_ai_does_not_control, spell_cost_now,
    sum_mana_costs, too_large_to_scan, CastTriggerReach, CloneBudget, ProbeBudget, SourcedTrigger,
};
#[cfg(test)]
use engine::types::game_state::CastPaymentMode;

pub struct TutorPolicy;

impl TutorPolicy {
    pub fn score(&self, ctx: &PolicyContext<'_>) -> f64 {
        if !matches!(ctx.candidate.action, GameAction::CastSpell { .. }) {
            return 0.0;
        }

        let Some(facts) = ctx.cast_facts() else {
            return 0.0;
        };
        if !facts.has_search_library() {
            return 0.0;
        }

        let remaining = remaining_deck_view(ctx.state, ctx.ai_player);
        if remaining.entries.is_empty() {
            return 0.0;
        }

        let available_mana = crate::zone_eval::available_mana(ctx.state, ctx.ai_player);
        let best_follow_up = remaining
            .entries
            .iter()
            .map(|entry| entry_score(entry, available_mana, ctx.strategic_intent(), ctx))
            .fold(0.0, f64::max);

        let most_wanted = most_wanted_findable(ctx, &facts);

        0.34 + best_follow_up * 0.8 + most_wanted * WANTED_CARD_TUTOR_CAST_BONUS
    }
}

/// How much the seat wants the card it wants most among those this spell's
/// library search could find ([`crate::combo::plan::PursuitView::wanted`]);
/// zero when it wants none of them. A search for a land finds no creature.
fn most_wanted_findable(ctx: &PolicyContext<'_>, facts: &crate::cast_facts::CastFacts<'_>) -> f64 {
    let filters = crate::combo::plan::library_search_filters(facts.object);
    ctx.context
        .pursuit
        .most_wanted_findable(ctx.state, ctx.ai_player, facts.object.id, &filters)
}

impl TacticalPolicy for TutorPolicy {
    fn id(&self) -> PolicyId {
        PolicyId::Tutor
    }

    fn decision_kinds(&self) -> &'static [DecisionKind] {
        &[DecisionKind::CastSpell]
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
        // A hold, not a lean: a preference here was outweighed by the credit
        // other policies give a tutor that finds a combo piece, though the
        // found card cannot be drawn before the next draw step either way.
        if top_of_library_tutor_can_wait(ctx) {
            return PolicyVerdict::reject(PolicyReason::new("tutor_hold_for_next_draw"));
        }
        PolicyVerdict::Score {
            delta: self.score(ctx),
            reason: PolicyReason::new("tutor_score"),
        }
    }
}

/// The most offers in a decision the hold weighs ([`can_draw_this_turn`]).
const MAX_TUTOR_HOLD_CANDIDATES: usize = 256;

/// The most cards and permanents [`can_draw_this_turn`] scans.
const MAX_DRAW_SCAN_OBJECTS: usize = 128;

/// How many state copies the hold may make, its own and those the engine
/// makes answering it, each charged before it is made:
/// [`can_draw_this_turn`] for the engine's prices and listings of a card's
/// casts, telling them apart ([`creditable_alternative_casts`]), its
/// auto-pay probes and its legality reads ([`FollowUpLegality`]), then the
/// turn projection and the end-step position the tutor is cast in, with the
/// engine's read of it ([`castable_in_window`]).
const MAX_TUTOR_STATE_CLONES: u32 = 48;

/// The most state copies the engine makes for each way it tries casting a
/// spell when asked whether it may be cast now ([`cast_read_copies`]):
/// preparing the cast, its payment probe and the state that probe runs on.
const CAST_READ_COPIES_PER_WAY: u32 = 4;

/// The state copies the engine's harmonize payment check makes for each
/// creature it may tap (CR 702.180a): a state with that creature tapped,
/// then that state's payment probes.
const HARMONIZE_COPIES_PER_CREATURE: u32 = 4;

/// The most state copies the engine makes asking whether an ability may be
/// activated now: its cost's dry run, the state its payment is read on, and
/// that state's payment probe.
const ACTIVATION_READ_COPIES: u32 = 4;

/// The state copy an auto-pay probe makes to tap sources on.
const AUTO_PAY_PROBE_COPIES: u32 = 1;

/// How many auto-pay probes [`can_draw_this_turn`] may make.
const MAX_AUTO_PAY_PROBES: u32 = 16;

/// The most objects, triggers and instructions [`hand_may_be_lost_before`]
/// reads.
const MAX_HAND_LOSS_SCAN_NODES: usize = 512;

/// The most instructions of one delayed trigger's ability
/// [`resolved_reaches_top_card`] reads.
const MAX_RESOLVED_DRAW_NODES: usize = 512;

/// Whether casting this tutor now only gives information away: an instant-speed
/// spell (CR 304.1 / CR 702.8a) whose search (CR 701.23a) puts the card on top
/// of the library, cast on the AI's own turn once its draw step has begun
/// (CR 504.1), with no way to draw this turn. The found card waits for the next
/// draw step either way, so casting it at the end of the turn before the AI's
/// keeps the mana open and the card hidden in hand until then. In the AI's own
/// upkeep it is drawn this turn, so it is not held there. Only a tutor in hand
/// is sure to be castable then: one cast from another zone may lean on a
/// permission that ends with the turn (CR 601.3 + CR 611.2a). A tutor that
/// does more as it resolves than its search, or whose loss of life pays off
/// for the AI, is not held ([`tutor_resolution_pays_off`]).
fn top_of_library_tutor_can_wait(ctx: &PolicyContext<'_>) -> bool {
    let GameAction::CastSpell { object_id, .. } = &ctx.candidate.action else {
        return false;
    };
    let Some(tutor) = ctx.state.objects.get(object_id) else {
        return false;
    };
    // The hold weighs an empty stack only: anything on it is a window to
    // answer now. A state too large to scan, or no time left, casts the tutor
    // before anything is read.
    if !ctx.state.stack.is_empty() || too_large_to_scan(ctx) {
        return false;
    }
    let instant_speed =
        tutor.card_types.core_types.contains(&CoreType::Instant) || has_flash(tutor);
    if tutor.zone != Zone::Hand
        || !instant_speed
        || turn_decision_maker(ctx.state) != ctx.ai_player
        || matches!(ctx.state.phase, Phase::Untap | Phase::Upkeep)
    {
        return false;
    }
    let Some(instructions) = spell_instructions_within(ctx, tutor) else {
        return false;
    };
    if !search_puts_card_on_top(&instructions)
        || controls_mana_paid_mana_ability(ctx.state, ctx.ai_player)
        || tutor_resolution_pays_off(ctx, &instructions)
    {
        return false;
    }
    let clones = CloneBudget::new(MAX_TUTOR_STATE_CLONES);
    // CR 603.2 + CR 702.108a: a cast trigger of the AI's that does more than
    // make mana, or prowess, pays off casting the tutor now, whether on the
    // battlefield, in the command zone or delayed (CR 114.4 + CR 603.7a).
    // One that only makes mana may pay for a draw after the tutor.
    let Some(payoffs) =
        own_cast_triggers_on(ctx, tutor, CastTriggerReach::OffBattlefieldToo, &clones)
    else {
        return false;
    };
    let cast_mana = if payoffs.uncounted_mana {
        TutorCastMana::Unpriced
    } else {
        TutorCastMana::None
    };
    if payoffs.beyond_mana || can_draw_this_turn(ctx, tutor, cast_mana, &clones) {
        return false;
    }
    let Some(turns) = turns_before_next_own_turn(ctx, &clones) else {
        return false;
    };
    !hand_may_be_lost_before(ctx, &turns) && castable_in_window(ctx, tutor.id, &turns, &clones)
}

/// CR 117.1d + CR 601.2g: whether `player` controls a permanent with a mana
/// ability that taps it and costs mana (a filter land). When a cost can't be
/// paid automatically, the engine's castability and activation reads try
/// paying it through each of `player`'s other mana sources activating such
/// an ability, a state copy for each route and each choice along it, more
/// than the hold can charge for. So the hold makes no engine read at all:
/// the tutor is cast now, the stand-down direction.
fn controls_mana_paid_mana_ability(state: &GameState, player: PlayerId) -> bool {
    state
        .battlefield
        .iter()
        .filter_map(|id| state.objects.get(id))
        .filter(|obj| obj.controller == player)
        .flat_map(|obj| obj.abilities.iter())
        .any(|ability| {
            is_mana_ability(ability)
                && ability.cost.as_ref().is_some_and(|cost| {
                    cost.categories().contains(&CostCategory::TapsSelf)
                        && activation_mana_cost(cost).is_some()
                })
        })
}

/// CR 103.1 + CR 500.7 + CR 500.11: the players whose turns come before the
/// AI's next one, in the order the engine projects (its turn direction and
/// shared turns), starting with this turn's player when it is not the AI's
/// own turn (the AI controls another's, CR 723.1); the last is the player
/// whose end step the hold waits for. `None`, the stand-down direction, when
/// an extra or skipped turn is pending, when the AI's own turn comes straight
/// after this one or past the projection, or when the projection's state
/// copy is not allowed (`clones`) or the verdict is out of time.
fn turns_before_next_own_turn(
    ctx: &PolicyContext<'_>,
    clones: &CloneBudget,
) -> Option<Vec<PlayerId>> {
    let state = ctx.state;
    if !state.extra_turns.is_empty()
        || state.turns_to_skip.iter().any(|&turns| turns > 0)
        || ctx.deadline_expired()
        || !clones.spend_many(state, 1)
    {
        return None;
    }
    let order = projected_turn_order(state, state.players.len() + 1);
    let (&current, later) = order.split_first()?;
    let next_own = later.iter().position(|&player| player == ctx.ai_player)?;
    let this_turn = (current != ctx.ai_player).then_some(current);
    let turns: Vec<PlayerId> = this_turn
        .into_iter()
        .chain(later[..next_own].iter().copied())
        .collect();
    (!turns.is_empty()).then_some(turns)
}

/// CR 101.2 + CR 601.3: whether the tutor can still be cast in the window the
/// hold waits for, the end step of the last of `turns` (CR 102.1: that
/// player is active then). The engine's castability authority reads that
/// position, so a rule that lets the AI cast only at sorcery speed or only
/// during its own turn keeps the tutor from waiting. CR 106.4 + CR 500.5:
/// the AI's mana pool has emptied by then; mana an effect would keep is not
/// counted, the stand-down direction. CR 514.2: a window in a later turn
/// comes after this turn's cleanup step, so this turn's "until end of turn"
/// and "this turn" effects have ended by then ([`end_this_turn`]). The copy
/// and the copies the engine's read of it makes ([`cast_read_copies`]) are
/// charged to `clones` first. Without the copies left, when this turn's
/// cleanup stops for a choice, or out of time, before or after the engine
/// answers, the tutor is cast now.
fn castable_in_window(
    ctx: &PolicyContext<'_>,
    tutor: ObjectId,
    turns: &[PlayerId],
    clones: &CloneBudget,
) -> bool {
    let Some(&window_player) = turns.last() else {
        return false;
    };
    if ctx.deadline_expired() {
        return false;
    }
    let Some(mut window) = clones.copy(ctx.state) else {
        return false;
    };
    let later_turn = turns.len() > 1 || window_player != ctx.state.active_player;
    if later_turn && !end_this_turn(&mut window) {
        return false;
    }
    // CR 514.2 + CR 305.7: an effect ending at cleanup (a basic land type
    // set until end of turn) may give a land back the mana ability it lost,
    // so the window's board is read again before the engine is asked.
    if ctx.deadline_expired() || controls_mana_paid_mana_ability(&window, ctx.ai_player) {
        return false;
    }
    window.active_player = window_player;
    window.priority_player = ctx.ai_player;
    window.phase = Phase::End;
    window.waiting_for = WaitingFor::Priority {
        player: ctx.ai_player,
    };
    window.stack.clear();
    if let Some(player) = window
        .players
        .iter_mut()
        .find(|player| player.id == ctx.ai_player)
    {
        player.mana_pool.clear();
    }
    let Some(read_copies) = window
        .objects
        .get(&tutor)
        .and_then(|obj| cast_read_copies(&window, ctx.ai_player, obj))
    else {
        return false;
    };
    if ctx.deadline_expired() || !clones.spend_many(&window, read_copies) {
        return false;
    }
    can_cast_object_now(&window, ctx.ai_player, tutor) && !ctx.deadline_expired()
}

/// The most state copies the engine makes answering whether `player` may
/// cast `obj` now (`can_cast_object_now`): [`CAST_READ_COPIES_PER_WAY`] for
/// each way it tries, the printed cast, a retry, and each other way to cast
/// it ([`alternative_cast_surface`]), all of them again for a card with a
/// second face it retries through (CR 709.3 + CR 712.11 + CR 715.3a), and
/// [`HARMONIZE_COPIES_PER_CREATURE`] for each untapped creature `player`
/// controls when harmonize may pay for it (CR 702.180a). `None` for a card
/// with assist (CR 702.132a), whose payment the engine probes for each
/// player who may help, a search not bounded here. Both keywords are read as
/// the engine reads them, granted ones included ([`spell_may_have_keyword`]).
fn cast_read_copies(state: &GameState, player: PlayerId, obj: &GameObject) -> Option<u32> {
    if spell_may_have_keyword(state, player, obj, KeywordKind::Assist) {
        return None;
    }
    let ways = 2 + u32::try_from(alternative_cast_surface(state, player, obj)).ok()?;
    let faces = 1 + u32::from(obj.back_face.is_some());
    let harmonize = if spell_may_have_keyword(state, player, obj, KeywordKind::Harmonize) {
        let creatures = state
            .battlefield
            .iter()
            .filter_map(|id| state.objects.get(id))
            .filter(|creature| {
                creature.controller == player
                    && !creature.tapped
                    && creature.card_types.core_types.contains(&CoreType::Creature)
            })
            .count();
        u32::try_from(creatures).ok()?
    } else {
        0
    };
    CAST_READ_COPIES_PER_WAY
        .checked_mul(ways)?
        .checked_mul(faces)?
        .checked_add(HARMONIZE_COPIES_PER_CREATURE.checked_mul(harmonize)?)
}

/// Whether `player` may cast `obj` with a keyword of `kind` (CR 702.180a:
/// harmonize; CR 702.132a: assist): `obj` has it, printed or granted where
/// it is (CR 613.1f, the engine's effective keywords, off the battlefield
/// too), or a static in play or one an effect has granted `player`
/// ([`player_granted_statics`]) grants it to spells (CR 604.1). Which
/// spells such a grant covers is not read, so it is taken to cover `obj`,
/// the stand-down direction.
fn spell_may_have_keyword(
    state: &GameState,
    player: PlayerId,
    obj: &GameObject,
    kind: KeywordKind,
) -> bool {
    let grants_kind = |definition: &StaticDefinition| matches!(&definition.mode, StaticMode::CastWithKeyword { keyword } if keyword.kind() == kind);
    object_has_effective_keyword_kind(state, obj.id, kind)
        || engine::game::functioning_abilities::game_active_statics(state)
            .any(|(_, definition)| grants_kind(definition))
        || player_granted_statics(state, player).any(grants_kind)
}

/// CR 514.2: runs this turn's cleanup step on `window`, a copy of the state,
/// so its "until end of turn" and "this turn" effects end, and evaluates the
/// layers again without them (CR 613.1). `false` whenever the cleanup does
/// not simply end: it stops for a discard to hand size (CR 514.1, which
/// casting the tutor now avoids), performs a state-based action or has a
/// trigger waiting, so players get priority in it (CR 514.3a), or ends the
/// game. The hold does not play any of those out.
fn end_this_turn(window: &mut GameState) -> bool {
    window.phase = Phase::Cleanup;
    if engine::game::turns::execute_cleanup(window, &mut Vec::new()).is_some() {
        return false;
    }
    engine::game::layers::flush_layers(window);
    true
}

/// Whether the AI's hand may be taken before the window the hold waits for,
/// the end step of the last of `turns`, by a delayed trigger that may
/// trigger before the AI's next turn
/// ([`delayed_may_trigger_before_next_own_turn`]) or a trigger at the
/// beginning of a step (CR 603.2b) still ahead this turn or in one of
/// `turns` ([`step_trigger_turns_before`]), whose effects discard (CR
/// 701.9a) or move cards out of the AI's hand ([`effect_takes_hand_of`]).
/// The stack is empty here.
///
/// Past [`MAX_HAND_LOSS_SCAN_NODES`] read, or out of time, the hand is taken
/// to be at risk: the stand-down direction.
fn hand_may_be_lost_before(ctx: &PolicyContext<'_>, turns: &[PlayerId]) -> bool {
    let ai = ctx.ai_player;
    let read = std::cell::Cell::new(0usize);
    let past_scan_limit = || {
        read.set(read.get() + 1);
        read.get() > MAX_HAND_LOSS_SCAN_NODES || ctx.deadline_expired()
    };
    // Each node is counted as it is queued, so `pending` never outgrows the
    // limit.
    let resolved_takes_hand = |root: &ResolvedAbility| {
        if past_scan_limit() {
            return true;
        }
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            if effect_takes_hand_of(
                &node.effect,
                PlayerNaming {
                    scope: node.player_scope.as_ref(),
                    controller: node.controller,
                    scoped_player: node.scoped_player,
                    targets: Some(&node.targets),
                },
                ai,
            ) {
                return true;
            }
            for next in [&node.sub_ability, &node.else_ability]
                .into_iter()
                .flatten()
            {
                if past_scan_limit() {
                    return true;
                }
                pending.push(&**next);
            }
        }
        false
    };
    // `active` is the player whose turn the trigger fires in, whom the
    // engine binds "that player" to.
    let definition_takes_hand =
        |root: &AbilityDefinition, controller: PlayerId, active: PlayerId| {
            if past_scan_limit() {
                return true;
            }
            let mut pending = vec![root];
            while let Some(node) = pending.pop() {
                if effect_takes_hand_of(
                    &node.effect,
                    PlayerNaming {
                        scope: node.player_scope.as_ref(),
                        controller,
                        scoped_player: Some(active),
                        targets: None,
                    },
                    ai,
                ) {
                    return true;
                }
                // CR 608.2c + CR 700.2: the otherwise branch and each mode too.
                let children = [&node.sub_ability, &node.else_ability]
                    .into_iter()
                    .flatten()
                    .map(|next| &**next)
                    .chain(node.mode_abilities.iter());
                for next in children {
                    if past_scan_limit() {
                        return true;
                    }
                    pending.push(next);
                }
            }
            false
        };
    let delayed = ctx.state.delayed_triggers.iter().any(|delayed| {
        past_scan_limit()
            || (delayed_may_trigger_before_next_own_turn(ctx, delayed)
                && resolved_takes_hand(&delayed.ability))
    });
    if delayed {
        return true;
    }
    ctx.state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .any(|object| {
            past_scan_limit()
                || object.trigger_definitions.iter_unchecked().any(|entry| {
                    // Every trigger read counts, one no turn ahead sets off too.
                    if past_scan_limit() {
                        return true;
                    }
                    let definition = &entry.definition;
                    let (Some(phase), Some(ability)) =
                        (definition.phase, definition.execute.as_deref())
                    else {
                        return false;
                    };
                    step_trigger_turns_before(ctx, definition, object.controller, phase, turns)
                        .any(|active| definition_takes_hand(ability, object.controller, active))
                })
        })
}

/// CR 603.2b: the active players of the turns before the AI's next one in
/// which a trigger of `controller`'s at the beginning of `phase` triggers:
/// this turn's if that step is still ahead, then each of `turns`, on a turn
/// the engine scopes it to.
fn step_trigger_turns_before<'a>(
    ctx: &'a PolicyContext<'_>,
    definition: &'a TriggerDefinition,
    controller: PlayerId,
    phase: Phase,
    turns: &'a [PlayerId],
) -> impl Iterator<Item = PlayerId> + 'a {
    let this_turn = (phase > ctx.state.phase).then_some(ctx.state.active_player);
    this_turn
        .into_iter()
        .chain(turns.iter().copied())
        .filter(move |&active| {
            phase_trigger_scoped_to_turn_of(ctx.state, definition, controller, active)
        })
}

/// CR 603.7a: whether a delayed trigger may trigger before the AI's next
/// turn. One waiting for a step of the AI's own next turn waits past the
/// hold's window unless that step is still ahead this turn and its turn
/// floor has passed; any other may trigger before it.
fn delayed_may_trigger_before_next_own_turn(
    ctx: &PolicyContext<'_>,
    delayed: &DelayedTrigger,
) -> bool {
    match &delayed.condition {
        DelayedTriggerCondition::AtNextPhaseForPlayer {
            phase,
            player,
            gate,
            ..
        } if *player == ctx.ai_player => {
            ctx.state.active_player == ctx.ai_player
                && *phase > ctx.state.phase
                && match gate {
                    TurnGate::None => true,
                    TurnGate::After(turn) => ctx.state.turn_number > *turn,
                    TurnGate::AfterCreationTurn => false,
                }
        }
        _ => true,
    }
}

/// Who an instruction is done for and who it may name: its controller, its
/// "each player" scope (CR 608.2c) and the player that scope is visiting,
/// and the players it targets (CR 115.1), `None` before they are chosen.
#[derive(Clone, Copy)]
struct PlayerNaming<'a> {
    scope: Option<&'a PlayerFilter>,
    controller: PlayerId,
    scoped_player: Option<PlayerId>,
    targets: Option<&'a [TargetRef]>,
}

impl PlayerNaming<'_> {
    /// Whether the player `target` names may be `player`
    /// ([`named_player_may_be`]), else whether a player it targets may be.
    fn may_be(&self, target: &TargetFilter, player: PlayerId) -> bool {
        named_player_may_be(
            target,
            self.scope,
            self.controller,
            self.scoped_player,
            player,
        )
        .unwrap_or_else(|| self.targets_may_name(player))
    }

    /// Whether a player the instruction targets may be `player`: a target
    /// not yet chosen, or none that is a player, may be anyone, the
    /// stand-down direction.
    fn targets_may_name(&self, player: PlayerId) -> bool {
        self.targets.is_none_or(|targets| {
            targets_player(targets, player)
                || !targets
                    .iter()
                    .any(|target| matches!(target, TargetRef::Player(_)))
        })
    }

    /// Whether the hand a filter for cards in a hand names may be `player`'s:
    /// one its controller names ("your hand", "an opponent's hand", a
    /// targeted player's), any for a filter that names none.
    fn hand_may_be(&self, target: &TargetFilter, player: PlayerId) -> bool {
        if let Some(scope) = self.scope {
            return scope_may_include(scope, self.controller, player);
        }
        let TargetFilter::Typed(typed) = target else {
            return true;
        };
        match typed.controller {
            Some(ControllerRef::You) => self.controller == player,
            Some(ControllerRef::Opponent) => self.controller != player,
            Some(ControllerRef::TargetPlayer | ControllerRef::TargetOpponent) => {
                self.targets_may_name(player)
            }
            _ => true,
        }
    }
}

/// CR 701.9a + CR 400.1: whether `effect` may take cards out of `player`'s
/// hand: a discard by a player it may name, or a move of cards out of a
/// hand, its origin or a zone its filter names (as resolution reads them,
/// `change_zone_all_origin_zones`), whose owner it may name.
fn effect_takes_hand_of(effect: &Effect, naming: PlayerNaming<'_>, player: PlayerId) -> bool {
    match effect {
        Effect::Discard { target, .. } | Effect::DiscardCard { target, .. } => {
            naming.may_be(target, player)
        }
        Effect::ChangeZone { origin, target, .. }
        | Effect::ChangeZoneAll { origin, target, .. } => {
            (*origin == Some(Zone::Hand) || target.extract_zones().contains(&Zone::Hand))
                && naming.hand_may_be(target, player)
        }
        _ => false,
    }
}

/// CR 608.2c: the instructions `spell` follows as it resolves: each node of
/// its spell abilities, their follow-ups, their "otherwise" branches and
/// their modes, read with a worklist. Each node is counted before it is
/// queued; `None` past [`MAX_RESOLVED_DRAW_NODES`] of them, or out of time,
/// checked per node and before answering.
fn spell_instructions_within<'a>(
    ctx: &PolicyContext<'_>,
    spell: &'a GameObject,
) -> Option<Vec<&'a Effect>> {
    let mut queued = 0usize;
    let mut pending: Vec<&AbilityDefinition> = Vec::new();
    let mut instructions = Vec::new();
    let roots = spell
        .abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell);
    for node in roots {
        queued += 1;
        if queued > MAX_RESOLVED_DRAW_NODES {
            return None;
        }
        pending.push(node);
    }
    while let Some(node) = pending.pop() {
        if ctx.deadline_expired() {
            return None;
        }
        instructions.push(&*node.effect);
        let children = [&node.sub_ability, &node.else_ability]
            .into_iter()
            .flatten()
            .map(|next| &**next)
            .chain(node.mode_abilities.iter());
        for next in children {
            queued += 1;
            if queued > MAX_RESOLVED_DRAW_NODES {
                return None;
            }
            pending.push(next);
        }
    }
    (!ctx.deadline_expired()).then_some(instructions)
}

/// Whether a spell's search, given its `instructions`
/// ([`spell_instructions_within`]), ends with the found card on top of the
/// library rather than in hand or on the battlefield (a top-of-library
/// search).
fn search_puts_card_on_top(instructions: &[&Effect]) -> bool {
    instructions
        .iter()
        .any(|effect| matches!(effect, Effect::SearchLibrary { .. }))
        && instructions.iter().any(|effect| {
            matches!(
                effect,
                Effect::PutAtLibraryPosition {
                    position: LibraryPosition::Top,
                    ..
                }
            )
        })
        && !instructions.iter().any(|effect| {
            matches!(
                effect,
                Effect::ChangeZone {
                    destination: Zone::Hand | Zone::Battlefield,
                    ..
                }
            )
        })
}

/// CR 608.2c: whether a top-of-library tutor does more as it resolves than
/// its search does, given its `instructions` ([`spell_instructions_within`]):
/// an instruction besides the search, the shuffle, putting the card on top
/// of the library (a card put anywhere else in it is more) and its
/// controller losing life, or a loss of life that pays off for the AI
/// ([`life_loss_pays_off`]). Out of time, it is taken to: the stand-down
/// direction.
fn tutor_resolution_pays_off(ctx: &PolicyContext<'_>, instructions: &[&Effect]) -> bool {
    let mut loses_life = false;
    for effect in instructions {
        if ctx.deadline_expired() {
            return true;
        }
        match effect {
            Effect::SearchLibrary { .. }
            | Effect::Shuffle { .. }
            | Effect::PutAtLibraryPosition {
                position: LibraryPosition::Top,
                ..
            } => {}
            Effect::LoseLife {
                target: Some(TargetFilter::Controller),
                ..
            } => loses_life = true,
            _ => return true,
        }
    }
    loses_life && life_loss_pays_off(ctx)
}

/// How much [`life_loss_pays_off`] reads: one unit for each object,
/// definition, modification, restriction, condition node and quantity
/// reference.
const MAX_LIFE_READ_NODES: usize = 512;

/// The work left to [`life_loss_pays_off`]. A reader that can't take a unit
/// answers that it reads life: the stand-down direction.
struct LifeReadBudget<'c, 's> {
    ctx: &'c PolicyContext<'s>,
    left: Cell<usize>,
}

impl<'c, 's> LifeReadBudget<'c, 's> {
    fn new(ctx: &'c PolicyContext<'s>) -> Self {
        Self {
            ctx,
            left: Cell::new(MAX_LIFE_READ_NODES),
        }
    }

    /// Spends one unit: false when none is left or out of time.
    fn take(&self) -> bool {
        if self.ctx.deadline_expired() {
            return false;
        }
        let Some(left) = self.left.get().checked_sub(1) else {
            return false;
        };
        self.left.set(left);
        true
    }
}

/// CR 119.3 + CR 603.2: whether the AI losing life sets off or changes
/// something of its own: a trigger of its on the AI losing life or its life
/// total changing ([`life_trigger_may_name`]), or a trigger, static or
/// activated ability that reads a life total or life lost
/// ([`tree_reads_life`]): a power and toughness change or setting (CR
/// 613.4a, CR 613.4b, CR 613.4c), a condition, an intervening "if" (CR
/// 603.4). Read on the AI's permanents, on its objects in the command zone
/// whose abilities function there (CR 114.4 + CR 113.6b), and on its
/// delayed triggers (CR 603.7a), within [`MAX_LIFE_READ_NODES`]. A quantity
/// an instruction resolves with is not read. Past that, or out of time, it
/// is taken to: the stand-down direction.
fn life_loss_pays_off(ctx: &PolicyContext<'_>) -> bool {
    let state = ctx.state;
    let budget = LifeReadBudget::new(ctx);
    let own = |obj: &&GameObject| obj.controller == ctx.ai_player;
    let trigger_reads =
        |trigger: &TriggerDefinition| trigger_reads_life(state, trigger, ctx.ai_player, &budget);
    for obj in state
        .battlefield
        .iter()
        .filter_map(|id| state.objects.get(id))
        .filter(own)
    {
        if !budget.take() {
            return true;
        }
        if obj.is_phased_out() {
            continue;
        }
        if obj
            .trigger_definitions
            .iter_unchecked()
            .any(|entry| trigger_reads(&entry.definition))
            || obj
                .static_definitions
                .iter_unchecked()
                .any(|definition| static_reads_life(definition, &budget))
            || obj.abilities.iter().any(|ability| {
                ability.kind == AbilityKind::Activated && activation_reads_life(ability, &budget)
            })
        {
            return true;
        }
    }
    for obj in state
        .command_zone
        .iter()
        .filter_map(|id| state.objects.get(id))
        .filter(own)
    {
        if !budget.take() {
            return true;
        }
        if active_trigger_definitions(state, obj).any(|active| trigger_reads(active.definition))
            || obj
                .static_definitions
                .iter_unchecked()
                .filter(|definition| obj.is_emblem || static_opts_in_to_command_zone(definition))
                .any(|definition| static_reads_life(definition, &budget))
        {
            return true;
        }
    }
    for delayed in &state.delayed_triggers {
        if !budget.take() {
            return true;
        }
        if delayed.controller == ctx.ai_player
            && delayed_event_triggers(&delayed.condition).any(trigger_reads)
        {
            return true;
        }
    }
    ctx.deadline_expired()
}

/// CR 603.2 + CR 603.4: whether a trigger of `ai`'s is set off by its losing
/// life or its life total changing ([`life_trigger_may_name`]), or has a
/// condition that reads a life total or life lost.
fn trigger_reads_life(
    state: &GameState,
    trigger: &TriggerDefinition,
    ai: PlayerId,
    budget: &LifeReadBudget<'_, '_>,
) -> bool {
    if !budget.take() {
        return true;
    }
    let set_off = matches!(
        trigger.mode,
        TriggerMode::LifeLost | TriggerMode::LifeLostAll | TriggerMode::LifeChanged
    ) && life_trigger_may_name(state, trigger.valid_target.as_ref(), ai, ai);
    set_off
        || trigger
            .condition
            .as_ref()
            .is_some_and(|condition| tree_reads_life(LifeReadNode::Trigger(condition), budget))
}

/// CR 119.3 + CR 102.3: whether a life trigger's player filter, read as the
/// engine's matcher reads it for a trigger `controller` controls, may name
/// `player`: any player, its controller, or an opponent of its controller.
/// Any other filter may, the stand-down direction.
fn life_trigger_may_name(
    state: &GameState,
    filter: Option<&TargetFilter>,
    controller: PlayerId,
    player: PlayerId,
) -> bool {
    match filter {
        Some(
            TargetFilter::Controller
            | TargetFilter::Typed(TypedFilter {
                controller: Some(ControllerRef::You),
                ..
            }),
        ) => controller == player,
        Some(
            TargetFilter::Opponent
            | TargetFilter::Typed(TypedFilter {
                controller: Some(ControllerRef::Opponent),
                ..
            }),
        ) => is_opponent(state, controller, player),
        _ => true,
    }
}

/// CR 613.4a + CR 613.4b + CR 613.4c + CR 604.3: a static ability whose
/// power and toughness setting or change, or whose condition, reads a life
/// total or life lost.
fn static_reads_life(definition: &StaticDefinition, budget: &LifeReadBudget<'_, '_>) -> bool {
    if !budget.take() {
        return true;
    }
    definition.modifications.iter().any(|modification| {
        if !budget.take() {
            return true;
        }
        match modification {
            ContinuousModification::AddDynamicPower { value }
            | ContinuousModification::AddDynamicToughness { value }
            | ContinuousModification::SetDynamicPower { value }
            | ContinuousModification::SetDynamicToughness { value }
            | ContinuousModification::SetPowerDynamic { value }
            | ContinuousModification::SetToughnessDynamic { value } => {
                tree_reads_life(LifeReadNode::Quantity(value), budget)
            }
            _ => false,
        }
    }) || definition
        .condition
        .as_ref()
        .is_some_and(|condition| tree_reads_life(LifeReadNode::Static(condition), budget))
}

/// CR 602.1b: an activated ability whose condition or activation
/// restriction reads a life total or life lost.
fn activation_reads_life(ability: &AbilityDefinition, budget: &LifeReadBudget<'_, '_>) -> bool {
    if !budget.take() {
        return true;
    }
    ability
        .condition
        .as_ref()
        .is_some_and(|condition| tree_reads_life(LifeReadNode::Ability(condition), budget))
        || ability.activation_restrictions.iter().any(|restriction| {
            if !budget.take() {
                return true;
            }
            match restriction {
                ActivationRestriction::RequiresCondition {
                    condition: Some(ParsedCondition::QuantityComparison { lhs, rhs, .. }),
                } => [lhs, rhs]
                    .into_iter()
                    .any(|side| tree_reads_life(LifeReadNode::Quantity(side), budget)),
                _ => false,
            }
        })
}

/// A node of a condition or quantity tree [`life_loss_pays_off`] reads.
#[derive(Clone, Copy)]
enum LifeReadNode<'a> {
    Trigger(&'a TriggerCondition),
    Static(&'a StaticCondition),
    Ability(&'a AbilityCondition),
    Quantity(&'a QuantityExpr),
}

/// Queues `nodes` for [`tree_reads_life`], one unit of `budget` each,
/// before it is queued: false when the budget or the time runs out.
fn queue_life_read_nodes<'a>(
    pending: &mut Vec<LifeReadNode<'a>>,
    budget: &LifeReadBudget<'_, '_>,
    nodes: impl IntoIterator<Item = LifeReadNode<'a>>,
) -> bool {
    for node in nodes {
        if !budget.take() {
            return false;
        }
        pending.push(node);
    }
    true
}

/// CR 119.3: whether a condition or quantity tree rooted at `root` reads a
/// life total, life lost (a "lost life" leaf too), life above the starting
/// total, or a life total at least a number. Read with a worklist, every
/// node matched by kind: the combinators (and, or, not, "instead", the
/// event-time wrapper), the quantity wrappers and their operands, each
/// queued for one unit of `budget`. Past the budget, or out of time, it is
/// taken to read life: the stand-down direction.
fn tree_reads_life<'a>(root: LifeReadNode<'a>, budget: &LifeReadBudget<'_, '_>) -> bool {
    let mut pending = Vec::new();
    if !queue_life_read_nodes(&mut pending, budget, [root]) {
        return true;
    }
    while let Some(node) = pending.pop() {
        let mut queue = |nodes: &mut dyn Iterator<Item = LifeReadNode<'a>>| {
            !queue_life_read_nodes(&mut pending, budget, nodes)
        };
        let reads_life = match node {
            LifeReadNode::Trigger(
                TriggerCondition::And { conditions } | TriggerCondition::Or { conditions },
            ) => queue(&mut conditions.iter().map(LifeReadNode::Trigger)),
            LifeReadNode::Trigger(
                TriggerCondition::Not { condition } | TriggerCondition::EventTime { condition },
            ) => queue(&mut std::iter::once(LifeReadNode::Trigger(condition))),
            LifeReadNode::Trigger(
                TriggerCondition::LostLife | TriggerCondition::LifeTotalGE { .. },
            ) => true,
            LifeReadNode::Trigger(TriggerCondition::QuantityComparison { lhs, rhs, .. }) => {
                queue(&mut [lhs, rhs].into_iter().map(LifeReadNode::Quantity))
            }
            LifeReadNode::Trigger(TriggerCondition::QuantityQuality { quantity, .. }) => {
                queue(&mut std::iter::once(LifeReadNode::Quantity(quantity)))
            }
            LifeReadNode::Trigger(
                TriggerCondition::GainedLife { .. }
                | TriggerCondition::Descended
                | TriggerCondition::ControlsType { .. }
                | TriggerCondition::NoSpellsCastLastTurn
                | TriggerCondition::TwoOrMoreSpellsCastLastTurn
                | TriggerCondition::DuringPlayersTurn { .. }
                | TriggerCondition::SourceEnteredThisTurn
                | TriggerCondition::SourceAttackedThisCombat
                | TriggerCondition::ChoseOtherRingBearer
                | TriggerCondition::ChoseRingBearer
                | TriggerCondition::EchoDue
                | TriggerCondition::MinCoAttackers { .. }
                | TriggerCondition::SolveConditionMet
                | TriggerCondition::ClassLevelGE { .. }
                | TriggerCondition::SourceIsHarnessed
                | TriggerCondition::AttractionVisitRoll { .. }
                | TriggerCondition::WasCast { .. }
                | TriggerCondition::WasPlayed
                | TriggerCondition::AdditionalCostPaid { .. }
                | TriggerCondition::SourceIsAttacking { .. }
                | TriggerCondition::CastVariantPaid { .. }
                | TriggerCondition::CastVariantPaidPersistent { .. }
                | TriggerCondition::ActivatedAbilityIsNonMana
                | TriggerCondition::LoyaltyCountersRemovedAtLeast { .. }
                | TriggerCondition::DealtDamageBySourceThisTurn
                | TriggerCondition::DealtDamageThisTurnBySource { .. }
                | TriggerCondition::FirstTimeObjectTappedThisTurn
                | TriggerCondition::FirstTimeObjectCountersAddedThisTurn
                | TriggerCondition::WasType { .. }
                | TriggerCondition::ControlCount { .. }
                | TriggerCondition::ControlsNone { .. }
                | TriggerCondition::AttackedThisTurn
                | TriggerCondition::FirstCombatPhaseOfTurn
                | TriggerCondition::CastSpellThisTurn { .. }
                | TriggerCondition::HasMaxSpeed
                | TriggerCondition::IsMonarch { .. }
                | TriggerCondition::IsPoisoned { .. }
                | TriggerCondition::IsDefendingPlayer { .. }
                | TriggerCondition::HasBoon { .. }
                | TriggerCondition::IsInitiative
                | TriggerCondition::NoMonarch
                | TriggerCondition::WasStartingPlayer { .. }
                | TriggerCondition::SpellCastWithVariantThisTurn { .. }
                | TriggerCondition::HasCityBlessing
                | TriggerCondition::HasEnduringStory
                | TriggerCondition::CompletedDungeon { .. }
                | TriggerCondition::SourceIsTapped
                | TriggerCondition::SourceIsTransformed
                | TriggerCondition::SourceIsFaceUp
                | TriggerCondition::SourceIsFaceDown
                | TriggerCondition::SourceInZone { .. }
                | TriggerCondition::CounterAddedThisTurn
                | TriggerCondition::LostLifeLastTurn
                | TriggerCondition::DefendingPlayerControlsNone { .. }
                | TriggerCondition::TributeNotPaid
                | TriggerCondition::CastDuringPhase { .. }
                | TriggerCondition::CurrentPhaseIs { .. }
                | TriggerCondition::CastTimingPermission { .. }
                | TriggerCondition::ManaColorSpent { .. }
                | TriggerCondition::ManaSpentCondition { .. }
                | TriggerCondition::HadCounters { .. }
                | TriggerCondition::ControlsCommander { .. }
                | TriggerCondition::IsRenowned { .. }
                | TriggerCondition::HasCounters { .. }
                | TriggerCondition::ZoneChangeObjectMatchesFilter { .. }
                | TriggerCondition::ZoneChangeObjectIsTapped
                | TriggerCondition::SourceMatchesFilter { .. }
                | TriggerCondition::EventDamageSourceMatchesFilter { .. }
                | TriggerCondition::EventObjectMatchesFilter { .. }
                | TriggerCondition::DamagedPlayerIsEventSourceOwner
                | TriggerCondition::ChosenLabelIs { .. }
                | TriggerCondition::AttackersDeclaredCount { .. }
                | TriggerCondition::ExceptFirstDrawInDrawStep
                | TriggerCondition::PlacedByAbilitySource
                | TriggerCondition::AddedManaWithThisAbilityThisTurn
                | TriggerCondition::TriggeringSpellTargetsFilter { .. }
                | TriggerCondition::TriggeringSpellMatchesFilter { .. },
            ) => false,
            LifeReadNode::Static(
                StaticCondition::And { conditions } | StaticCondition::Or { conditions },
            ) => queue(&mut conditions.iter().map(LifeReadNode::Static)),
            LifeReadNode::Static(StaticCondition::Not { condition }) => {
                queue(&mut std::iter::once(LifeReadNode::Static(condition)))
            }
            LifeReadNode::Static(StaticCondition::QuantityComparison { lhs, rhs, .. }) => {
                queue(&mut [lhs, rhs].into_iter().map(LifeReadNode::Quantity))
            }
            LifeReadNode::Static(StaticCondition::QuantityQuality { quantity, .. }) => {
                queue(&mut std::iter::once(LifeReadNode::Quantity(quantity)))
            }
            LifeReadNode::Static(
                StaticCondition::DevotionGE { .. }
                | StaticCondition::IsPresent { .. }
                | StaticCondition::ChosenColorIs { .. }
                | StaticCondition::ChosenLabelIs { .. }
                | StaticCondition::HasMaxSpeed
                | StaticCondition::SpeedGE { .. }
                | StaticCondition::DayNightIs { .. }
                | StaticCondition::HasCounters { .. }
                | StaticCondition::CastVariantPaid { .. }
                | StaticCondition::RecipientHasCounters { .. }
                | StaticCondition::ClassLevelGE { .. }
                | StaticCondition::DefendingPlayerControls { .. }
                | StaticCondition::SourceAttackingAlone
                | StaticCondition::SourceIsAttacking
                | StaticCondition::SourceIsBlocking
                | StaticCondition::SourceIsBlocked
                | StaticCondition::IsMonarch { .. }
                | StaticCondition::IsDefendingPlayer { .. }
                | StaticCondition::HasBoon { .. }
                | StaticCondition::IsInitiative
                | StaticCondition::NoMonarch
                | StaticCondition::HasCityBlessing
                | StaticCondition::HasEnduringStory
                | StaticCondition::CompletedADungeon
                | StaticCondition::WasStartingPlayer { .. }
                | StaticCondition::SpellCastWithVariantThisTurn { .. }
                | StaticCondition::AnyPlayerAttackedYouLastTurn { .. }
                | StaticCondition::PlayerAttackedPlayer { .. }
                | StaticCondition::OpponentPoisonAtLeast { .. }
                | StaticCondition::PlayerIsPoisoned { .. }
                | StaticCondition::UnlessPay { .. }
                | StaticCondition::Unrecognized { .. }
                | StaticCondition::DuringYourTurn
                | StaticCondition::FirstCombatPhaseOfTurn
                | StaticCondition::DuringOpponentsTurn
                | StaticCondition::SharesColorWithMostCommonColorAmongPermanents
                | StaticCondition::SourceEnteredThisTurn
                | StaticCondition::SourceHasDealtDamage { .. }
                | StaticCondition::SourceExertedThisTurn
                | StaticCondition::WasCast { .. }
                | StaticCondition::IsRingBearer
                | StaticCondition::RingLevelAtLeast { .. }
                | StaticCondition::ControlsCommander { .. }
                | StaticCondition::SourceIsTapped
                | StaticCondition::IsTapped { .. }
                | StaticCondition::SourceIsFaceUp
                | StaticCondition::SourceIsSaddled
                | StaticCondition::SourceControllerEquals { .. }
                | StaticCondition::SourceIsEquipped
                | StaticCondition::SourceIsEnchanted
                | StaticCondition::SourceIsMonstrous
                | StaticCondition::SourceIsHarnessed
                | StaticCondition::SourceAttachedToCreature
                | StaticCondition::SourceMatchesFilter { .. }
                | StaticCondition::TopOfLibraryMatches { .. }
                | StaticCondition::RecipientMatchesFilter { .. }
                | StaticCondition::RecipientAttackingOwnerTarget { .. }
                | StaticCondition::SourceIsPaired
                | StaticCondition::SourceInZone { .. }
                | StaticCondition::EnchantedIsFaceDown
                | StaticCondition::AdditionalCostPaid
                | StaticCondition::CastingAsVariant { .. }
                | StaticCondition::None,
            ) => false,
            LifeReadNode::Ability(
                AbilityCondition::And { conditions } | AbilityCondition::Or { conditions },
            ) => queue(&mut conditions.iter().map(LifeReadNode::Ability)),
            LifeReadNode::Ability(
                AbilityCondition::Not { condition }
                | AbilityCondition::ConditionInstead { inner: condition },
            ) => queue(&mut std::iter::once(LifeReadNode::Ability(condition))),
            LifeReadNode::Ability(AbilityCondition::QuantityCheck { lhs, rhs, .. }) => {
                queue(&mut [lhs, rhs].into_iter().map(LifeReadNode::Quantity))
            }
            LifeReadNode::Ability(
                AbilityCondition::QuantityQuality { quantity, .. }
                | AbilityCondition::PreviousEffectAmount { rhs: quantity, .. },
            ) => queue(&mut std::iter::once(LifeReadNode::Quantity(quantity))),
            LifeReadNode::Ability(
                AbilityCondition::TriggerEventTargetDamagedBySourceThisTurn
                | AbilityCondition::TriggerEventTargetExploitedBySource
                | AbilityCondition::AdditionalCostPaid { .. }
                | AbilityCondition::AdditionalCostPaidInstead
                | AbilityCondition::AlternativeManaCostPaid
                | AbilityCondition::EffectOutcome { .. }
                | AbilityCondition::EventOutcomeWon
                | AbilityCondition::CoinFlipOutcome { .. }
                | AbilityCondition::ChosenLabelIs { .. }
                | AbilityCondition::WhenYouDo
                | AbilityCondition::WasCast { .. }
                | AbilityCondition::CastDuringPhase { .. }
                | AbilityCondition::CurrentPhaseIs { .. }
                | AbilityCondition::CastTimingPermission { .. }
                | AbilityCondition::ManaColorSpent { .. }
                | AbilityCondition::RevealedHasCardType { .. }
                | AbilityCondition::ObjectsShareQuality { .. }
                | AbilityCondition::TargetSharesNameWithOtherExiledThisWay { .. }
                | AbilityCondition::SourceEnteredThisTurn
                | AbilityCondition::CastVariantPaid { .. }
                | AbilityCondition::CastVariantPaidInstead { .. }
                | AbilityCondition::HasMaxSpeed
                | AbilityCondition::IsMonarch
                | AbilityCondition::IsInitiative
                | AbilityCondition::HasCityBlessing
                | AbilityCondition::HasEnduringStory
                | AbilityCondition::ControlsCommander { .. }
                | AbilityCondition::DiscardedCardMatchesFilter { .. }
                | AbilityCondition::IsRingBearer
                | AbilityCondition::CompletedDungeon { .. }
                | AbilityCondition::TargetHasKeywordInstead { .. }
                | AbilityCondition::TargetMatchesFilter { .. }
                | AbilityCondition::HasObjectTarget
                | AbilityCondition::TriggeringSpellTargetsFilter { .. }
                | AbilityCondition::SourceMatchesFilter { .. }
                | AbilityCondition::PostReplacementDamageSourceMatchesFilter { .. }
                | AbilityCondition::ZoneChangeObjectMatchesFilter { .. }
                | AbilityCondition::ControllerControlsMatching { .. }
                | AbilityCondition::ControllerControlledMatchingAsCast { .. }
                | AbilityCondition::IsYourTurn
                | AbilityCondition::WasStartingPlayer { .. }
                | AbilityCondition::SpellCastWithVariantThisTurn { .. }
                | AbilityCondition::FirstCombatPhaseOfTurn
                | AbilityCondition::FirstEndStepOfTurn
                | AbilityCondition::ZoneChangedThisWay { .. }
                | AbilityCondition::CostPaidObjectMatchesFilter { .. }
                | AbilityCondition::SourceIsTapped
                | AbilityCondition::SourceAttachedToCreature
                | AbilityCondition::DayNightIsNeither
                | AbilityCondition::DayNightIs { .. }
                | AbilityCondition::AbilityUseCountThisTurn { .. }
                | AbilityCondition::SourceLacksKeyword { .. }
                | AbilityCondition::ScopedPlayerMatches { .. }
                | AbilityCondition::PlayerAttackedPlayer { .. },
            ) => false,
            LifeReadNode::Quantity(QuantityExpr::Ref { qty }) => matches!(
                qty,
                QuantityRef::LifeTotal { .. }
                    | QuantityRef::LifeLost { .. }
                    | QuantityRef::LifeAboveStarting
            ),
            LifeReadNode::Quantity(QuantityExpr::Fixed { .. }) => false,
            LifeReadNode::Quantity(
                QuantityExpr::Offset { inner, .. }
                | QuantityExpr::ClampMin { inner, .. }
                | QuantityExpr::Multiply { inner, .. }
                | QuantityExpr::DivideRounded { inner, .. }
                | QuantityExpr::UpTo { max: inner }
                | QuantityExpr::Power {
                    exponent: inner, ..
                },
            ) => queue(&mut std::iter::once(LifeReadNode::Quantity(inner))),
            LifeReadNode::Quantity(QuantityExpr::Sum { exprs } | QuantityExpr::Max { exprs }) => {
                queue(&mut exprs.iter().map(LifeReadNode::Quantity))
            }
            LifeReadNode::Quantity(QuantityExpr::Difference { left, right }) => queue(
                &mut [left, right]
                    .into_iter()
                    .map(|side| LifeReadNode::Quantity(side)),
            ),
        };
        if reads_life {
            return true;
        }
    }
    false
}

/// Whether the AI has a way to get the top card of its library this turn, so
/// the card the tutor puts there is not stuck until the next draw step. Each
/// way draws it or reaches it otherwise ([`chain_reaches_top_card`]):
///
/// * a spell or ability on the stack that draws the AI a card, anyone's
///   ([`node_draws_for`]), or that reaches the top card, the AI's own;
/// * another spell the AI may cast, from its hand or another zone (CR 601.3:
///   flashback, escape, a permission), by its own face or an alternative
///   cast (a split or modal double-faced back face, an Adventure or Omen, an
///   alternative cost), whose cast face does either, has cascade (CR
///   702.85a), or is a permanent that does either as it enters (CR 603.6a),
///   castable in this window and payable together with the tutor;
/// * an ability on a card in hand that does either (cycling, CR 702.29a, or
///   another hand-activated draw);
/// * an activated ability on its battlefield that does either and can be
///   activated now (CR 602.2 + CR 118.3), its mana paid together with the
///   tutor's;
/// * a triggered ability that does either and can still trigger later this
///   turn ([`trigger_can_fire_later_this_turn`]), on its battlefield or on
///   an object of its in the command zone that functions there (CR 114.4:
///   an emblem; CR 113.6b + CR 113.6p: a trigger stated to function there).
///   A spell-cast trigger counts only for another spell the AI can cast
///   now beside the tutor that sets it off: one the tutor's own cast sets
///   off goes on the stack above it (CR 603.3) and resolves before the
///   card is on top;
/// * a delayed trigger (CR 603.7a), the AI's that does either or anyone's
///   that draws the AI a card ([`resolved_reaches_top_card`]), that can
///   still trigger later this turn ([`delayed_fires_later_this_turn`]);
/// * a permission to cast the top card of its library (CR 601.2a: the card
///   moves from there to the stack), or, on the AI's own turn before its end
///   step, to plot it from there (CR 702.170a + CR 702.170f: a main-phase
///   special action that exiles it), from its battlefield or an emblem.
///
/// Every one is the stand-down direction: the tutor is cast as before. So is
/// running out of time, more offers than the hold weighs, more auto-pay
/// probes than it makes, and an engine legality read past `clones`
/// ([`FollowUpLegality`]). When the tutor's cast adds mana no count here
/// prices (`cast_mana`), any mana a follow-up costs is taken to be payable.
fn can_draw_this_turn(
    ctx: &PolicyContext<'_>,
    tutor: &GameObject,
    cast_mana: TutorCastMana,
    clones: &CloneBudget,
) -> bool {
    if ctx.decision.candidates.len() > MAX_TUTOR_HOLD_CANDIDATES {
        return true;
    }
    let legality = FollowUpLegality {
        ctx,
        tutor: tutor.id,
        clones,
        cast_mana,
        post_tutor: OnceCell::new(),
    };
    let main_phase = matches!(
        ctx.state.phase,
        Phase::PreCombatMain | Phase::PostCombatMain
    );
    // CR 601.2f + CR 601.2h: the tutor and the draw spell are paid together,
    // at their costs now. `available_mana` counts sources, one mana each, so
    // when that count is short `mana_capacity` reads what every source really
    // makes (a rock that taps for {C}{C}); an auto-pay probe of the two costs
    // together then settles colour.
    let available = crate::zone_eval::available_mana(ctx.state, ctx.ai_player);
    let capacity = OnceCell::new();
    let tutor_cost = spell_cost_now(ctx, tutor);
    let probes = ProbeBudget::new(MAX_AUTO_PAY_PROBES);
    let castable_beside_tutor = |card: &GameObject, card_cost: &ManaCost| {
        if cast_mana == TutorCastMana::Unpriced {
            return true;
        }
        let total = tutor_cost
            .mana_value()
            .saturating_add(card_cost.mana_value());
        let fits = total <= available
            || total
                <= *capacity.get_or_init(|| crate::reach::mana_capacity(ctx.state, ctx.ai_player));
        fits && (!legality.probe(&probes)
            || can_pay_cost_after_auto_tap(
                ctx.state,
                ctx.ai_player,
                card.id,
                &sum_mana_costs([&tutor_cost, card_cost]),
            ))
    };
    let own_face_reaches = |card: &GameObject| {
        face_reaches_top_card(
            &card.card_types.core_types,
            card.has_keyword(&Keyword::Cascade),
            &card.abilities,
            card.trigger_definitions
                .iter_unchecked()
                .map(|entry| &entry.definition),
            ctx.ai_player,
        )
    };
    // CR 601.3: every card a rule or effect may let the AI cast, from its hand
    // or elsewhere (flashback, CR 702.34a; escape; a cast permission). A card
    // outside its hand costs only what the engine charges from there
    // (`display_spell_cost`), and its non-mana costs must be payable too (CR
    // 118.3 + CR 119.4: flashback that pays 3 life needs 3 life), which the
    // engine's castability authority settles, after the tutor has resolved.
    // So does it for a card in hand: what is not mana (CR 601.2b + CR
    // 601.2h: a card to discard as an additional cost) must be payable once
    // the tutor has left the hand.
    let castable_now = |card: &GameObject| {
        if !(main_phase
            || card.card_types.core_types.contains(&CoreType::Instant)
            || has_flash(card))
        {
            return false;
        }
        let in_hand = card.zone == Zone::Hand;
        let castable_after_tutor = |card_cost: &ManaCost| {
            legality
                .read(
                    Some(card_cost),
                    cast_read_copies(ctx.state, ctx.ai_player, card),
                    |state| can_cast_object_now(state, ctx.ai_player, card.id),
                )
                .unwrap_or(true)
        };
        // With no mana from the tutor's cast, the mana a card in hand costs
        // is settled beside the tutor's first, which copies little; only one
        // that pays is read by the engine.
        if in_hand && cast_mana == TutorCastMana::None {
            let card_cost = spell_cost_now(ctx, card);
            return castable_beside_tutor(card, &card_cost) && castable_after_tutor(&card_cost);
        }
        let card_cost = if in_hand {
            Some(spell_cost_now(ctx, card))
        } else {
            // Out of copies to price it, the card is taken to draw.
            let Some(price) = front_face_display_spell_cost(ctx, clones, card) else {
                return true;
            };
            price
        };
        card_cost.is_some_and(|card_cost| {
            castable_after_tutor(&card_cost) && castable_beside_tutor(card, &card_cost)
        })
    };
    let own_face_draws = |card: &GameObject| own_face_reaches(card) && castable_now(card);
    // CR 709.3b + CR 712.8f + CR 715.3b + CR 720.3b: an alternative cast of
    // an Adventure, an Omen, or the back face of a split or modal
    // double-faced card has that face's characteristics alone; any other
    // casts the card's own face ([`creditable_alternative_casts`]). The engine
    // lists the casts whose non-mana costs the AI can pay, at what each costs
    // now, and whether each can be cast at instant speed. A card none of whose
    // faces reaches the top card is passed over before any of that is asked.
    // When telling its casts apart needs more state copies than the hold
    // allows, the card is taken to draw: the stand-down direction.
    let alternative_draws = |card: &GameObject| {
        let own_reaches = own_face_reaches(card);
        let back_reaches = card.back_face.as_ref().is_some_and(|face| {
            face_reaches_top_card(
                &face.card_types.core_types,
                face.keywords.contains(&Keyword::Cascade),
                &face.abilities,
                face.trigger_definitions.iter_unchecked(),
                ctx.ai_player,
            )
        });
        if !own_reaches && !back_reaches {
            return false;
        }
        creditable_alternative_casts(
            ctx,
            card,
            FacesReaching {
                own: own_reaches,
                back: back_reaches,
            },
            clones,
        )
        .is_none_or(|casts| {
            casts.iter().any(|alt| {
                (alt.instant_speed || main_phase) && castable_beside_tutor(card, &alt.mana_cost)
            })
        })
    };
    // Past `MAX_DRAW_SCAN_OBJECTS` cards and permanents scanned, or out of
    // time, the rest are taken to draw: the stand-down direction. So are the
    // AI's spell candidates past their own cap ([`own_spell_candidates`]),
    // listed without asking the engine whether each may be cast.
    let scanned = std::cell::Cell::new(0usize);
    let past_scan_limit = || {
        scanned.set(scanned.get() + 1);
        scanned.get() > MAX_DRAW_SCAN_OBJECTS || ctx.deadline_expired()
    };
    let Some(mut castable) = own_spell_candidates(ctx) else {
        return true;
    };
    castable.retain(|card| card.id != tutor.id);
    let cast_draw = castable
        .iter()
        .any(|card| past_scan_limit() || own_face_draws(card) || alternative_draws(card));
    if cast_draw {
        return true;
    }
    let hand_draw = ctx
        .state
        .players
        .get(ctx.ai_player.0 as usize)
        .is_some_and(|player| {
            player
                .hand
                .iter()
                .filter(|id| **id != tutor.id)
                .filter_map(|id| ctx.state.objects.get(id))
                .any(|card| {
                    past_scan_limit()
                        || card
                            .keywords
                            .iter()
                            .any(|keyword| matches!(keyword, Keyword::Cycling(_)))
                        || card
                            .abilities
                            .iter()
                            .filter(|ability| {
                                ability.kind == AbilityKind::Activated
                                    && ability.activation_zone == Some(Zone::Hand)
                            })
                            .any(|ability| ability_reaches_top_card(ability, ctx.ai_player))
                })
        });
    if hand_draw {
        return true;
    }
    let later = LaterThisTurn::new(ctx);
    // CR 601.2i + CR 603.2: a spell-cast trigger fires later this turn on
    // another spell the AI casts now, after the tutor, that sets it off.
    let fires_later = |trigger: SourcedTrigger<'_>| {
        // CR 603.2: a trigger the engine scopes to another player's turn
        // can't fire in this one, read before any candidate is scanned.
        if !phase_trigger_scoped_to_turn_of(
            ctx.state,
            trigger.definition,
            trigger.controller,
            ctx.state.active_player,
        ) {
            return false;
        }
        if !is_cast_trigger_mode(&trigger.definition.mode) {
            return trigger_can_fire_later_this_turn(
                ctx,
                trigger.source,
                trigger.definition,
                &later,
            );
        }
        castable.iter().any(|card| {
            past_scan_limit()
                || (cast_trigger_matches(ctx, trigger, card, Some(tutor)) && castable_now(card))
        })
    };
    let triggered_draw = |trigger: SourcedTrigger<'_>| {
        trigger
            .definition
            .execute
            .as_deref()
            .is_some_and(|ability| ability_reaches_top_card(ability, ctx.ai_player))
            && fires_later(trigger)
    };
    // Whether resolving `root`, controlled by `controller`, makes the AI draw
    // a card in any branch or mode (CR 608.2c + CR 700.2), "that player"
    // being `active`, the player whose turn it fires in. Each instruction is
    // counted as it is queued; past the scan limit it is taken to.
    let draws_for_ai =
        |root: &AbilityDefinition, controller: PlayerId, active: Option<PlayerId>| {
            if past_scan_limit() {
                return true;
            }
            let mut pending = vec![root];
            while let Some(node) = pending.pop() {
                if let Effect::Draw { target, .. } = &*node.effect {
                    let may_be_ai = named_player_may_be(
                        target,
                        node.player_scope.as_ref(),
                        controller,
                        active,
                        ctx.ai_player,
                    );
                    if may_be_ai.unwrap_or(true) {
                        return true;
                    }
                }
                let children = [&node.sub_ability, &node.else_ability]
                    .into_iter()
                    .flatten()
                    .map(|next| &**next)
                    .chain(node.mode_abilities.iter());
                for next in children {
                    if past_scan_limit() {
                        return true;
                    }
                    pending.push(next);
                }
            }
            false
        };
    // CR 603.2 + CR 603.2b: another player's trigger that makes the AI draw
    // later this turn, when the engine scopes it to this turn
    // ([`phase_trigger_scoped_to_turn_of`]): at the beginning of a step still
    // ahead, on this turn's active player; on an attack, combat damage or a
    // land play still to come this turn ([`event_trigger_can_fire_later`]);
    // or on a spell the AI casts after the tutor ("that player" is the
    // caster).
    let others_trigger_draws = |trigger: SourcedTrigger<'_>| {
        let definition = trigger.definition;
        let Some(ability) = definition.execute.as_deref() else {
            return false;
        };
        let active = ctx.state.active_player;
        if !phase_trigger_scoped_to_turn_of(ctx.state, definition, trigger.controller, active) {
            return false;
        }
        if is_cast_trigger_mode(&definition.mode) {
            return draws_for_ai(ability, trigger.controller, None) && fires_later(trigger);
        }
        if let Some(fires) = event_trigger_can_fire_later(ctx, trigger.source, definition, &later) {
            return fires && draws_for_ai(ability, trigger.controller, Some(active));
        }
        definition
            .phase
            .is_some_and(|phase| phase > ctx.state.phase)
            && draws_for_ai(ability, trigger.controller, Some(active))
    };
    let plots_this_turn = ctx.state.active_player == ctx.ai_player
        && !matches!(ctx.state.phase, Phase::End | Phase::Cleanup);
    // CR 702.170a + CR 702.170f: plotting from the top of the library is a
    // special action in the AI's own main phase, so it reaches the tutored
    // card only on the AI's turn with a main phase left.
    let casts_from_top = |definition: &StaticDefinition| match definition.mode {
        StaticMode::TopOfLibraryCastPermission { .. } => true,
        StaticMode::TopOfLibraryPlotPermission => plots_this_turn,
        _ => false,
    };
    // CR 602.2: another player's permanent counts when it lets the AI
    // activate one of its abilities; the AI then controls that ability
    // (CR 113.8), so a "you draw" draws for the AI. Its triggers and statics
    // stay its controller's.
    let board_draw = ctx
        .state
        .battlefield
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .any(|obj| {
            if ctx.deadline_expired() {
                return true;
            }
            let activates = obj.controller == ctx.ai_player
                || object_permits_non_controller_activation(ctx.state, ctx.ai_player, obj);
            // Another player's permanent is read only for its triggers, or
            // for an ability the AI may activate.
            if !activates && obj.trigger_definitions.iter_unchecked().next().is_none() {
                return false;
            }
            if past_scan_limit() {
                return true;
            }
            let activated_draw = activates
                && obj.abilities.iter().enumerate().any(|(index, ability)| {
                    ability.kind == AbilityKind::Activated
                        && ability_reaches_top_card(ability, ctx.ai_player)
                        && activation_payable_beside(&legality, obj, index, &tutor_cost, &probes)
                });
            if obj.controller != ctx.ai_player {
                return activated_draw
                    || obj
                        .trigger_definitions
                        .iter_unchecked()
                        .any(|entry| others_trigger_draws(SourcedTrigger::on(obj, entry)));
            }
            activated_draw
                || obj
                    .trigger_definitions
                    .iter_unchecked()
                    .any(|entry| triggered_draw(SourcedTrigger::on(obj, entry)))
                || obj.static_definitions.iter_unchecked().any(casts_from_top)
        });
    if board_draw {
        return true;
    }
    // CR 114.4 + CR 113.6b: in the command zone, an emblem's abilities
    // function, and another object's only when stated to; the engine's
    // functioning gate reads which triggers do.
    let command_zone_draw = ctx
        .state
        .command_zone
        .iter()
        .filter_map(|id| ctx.state.objects.get(id))
        .any(|obj| {
            if obj.controller != ctx.ai_player {
                return past_scan_limit()
                    || active_trigger_definitions(ctx.state, obj)
                        .any(|active| others_trigger_draws(SourcedTrigger::active(obj, &active)));
            }
            past_scan_limit()
                || active_trigger_definitions(ctx.state, obj)
                    .any(|active| triggered_draw(SourcedTrigger::active(obj, &active)))
                || obj
                    .static_definitions
                    .iter_unchecked()
                    .filter(|definition| {
                        obj.is_emblem || static_opts_in_to_command_zone(definition)
                    })
                    .any(casts_from_top)
        });
    if command_zone_draw {
        return true;
    }
    ctx.state.delayed_triggers.iter().any(|delayed| {
        past_scan_limit()
            || (resolved_reaches_top_card(ctx, &delayed.ability, delayed.controller, ctx.ai_player)
                && delayed_fires_later_this_turn(ctx, delayed, &fires_later))
    })
}

/// Whether resolving `ability`, controlled by `controller`, gets `player`
/// the top card of their library: a node that draws them a card, anyone's
/// ([`node_draws_for`]), or, when it is `player`'s own, a chain that
/// reaches the top card otherwise ([`chain_reaches_top_card`]). Past
/// [`MAX_RESOLVED_DRAW_NODES`] instructions or out of time it is taken to:
/// the stand-down direction.
fn resolved_reaches_top_card(
    ctx: &PolicyContext<'_>,
    ability: &ResolvedAbility,
    controller: PlayerId,
    player: PlayerId,
) -> bool {
    let Some(nodes) = resolved_nodes_within(ctx, ability) else {
        return true;
    };
    nodes.iter().any(|node| node_draws_for(node, player))
        || (controller == player
            && chain_reaches_top_card(
                &nodes
                    .iter()
                    .filter(|node| {
                        scope_reaches_controller(node.player_scope.as_ref(), node.controller)
                    })
                    .map(|node| &node.effect)
                    .collect::<Vec<_>>(),
                player,
            ))
}

/// `root` and each instruction after it, otherwise branches included (CR
/// 608.2c); `None` past [`MAX_RESOLVED_DRAW_NODES`] or out of time.
fn resolved_nodes_within<'a>(
    ctx: &PolicyContext<'_>,
    root: &'a ResolvedAbility,
) -> Option<Vec<&'a ResolvedAbility>> {
    let mut nodes = Vec::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if nodes.len() >= MAX_RESOLVED_DRAW_NODES || ctx.deadline_expired() {
            return None;
        }
        nodes.push(node);
        pending.extend(
            [&node.else_ability, &node.sub_ability]
                .into_iter()
                .flatten()
                .map(|next| &**next),
        );
    }
    Some(nodes)
}

/// CR 603.7a: whether `delayed` can still trigger later this turn:
/// * at the next step or phase, anyone's or its player's, when that step
///   is still ahead this turn (CR 500.1 order), on the turn it waits for
///   and no earlier than a turn floor it has;
/// * at an added phase, taken to come this turn, the stand-down direction;
///   at a granted turn, never: that turn comes after this one (CR 500.7);
/// * on an object leaving or entering the battlefield, taken to, the
///   stand-down direction;
/// * on an event, when `fires_later` says one of its triggers can.
fn delayed_fires_later_this_turn(
    ctx: &PolicyContext<'_>,
    delayed: &DelayedTrigger,
    fires_later: &impl Fn(SourcedTrigger<'_>) -> bool,
) -> bool {
    let ahead = |phase: &Phase| *phase > ctx.state.phase;
    match &delayed.condition {
        DelayedTriggerCondition::AtNextPhase { phase } => ahead(phase),
        DelayedTriggerCondition::AtNextPhaseForPlayer {
            phase,
            player,
            gate,
            ..
        } => {
            *player == ctx.state.active_player
                && ahead(phase)
                && match gate {
                    TurnGate::None => true,
                    TurnGate::After(turn) => ctx.state.turn_number > *turn,
                    TurnGate::AfterCreationTurn => false,
                }
        }
        DelayedTriggerCondition::AtBeginningOfAddedPhase { .. } => true,
        DelayedTriggerCondition::AtBeginningOfGrantedTurn { .. } => false,
        DelayedTriggerCondition::WhenLeavesPlay { .. }
        | DelayedTriggerCondition::WhenDies { .. }
        | DelayedTriggerCondition::WhenLeavesPlayFiltered { .. }
        | DelayedTriggerCondition::WhenEntersBattlefield { .. }
        | DelayedTriggerCondition::WhenDiesOrExiled { .. } => true,
        DelayedTriggerCondition::WheneverEvent { .. }
        | DelayedTriggerCondition::WhenNextEvent { .. } => {
            delayed_event_triggers(&delayed.condition).any(|trigger| {
                fires_later(SourcedTrigger::detached(
                    delayed.source_id,
                    delayed.controller,
                    trigger,
                ))
            })
        }
    }
}

/// CR 602.2 + CR 118.3: whether the AI can activate `obj`'s ability `index`
/// now (the engine's activation authority: who may activate it, timing,
/// restrictions, life, taps), but not by sacrificing another player's
/// permanent (CR 701.21a), with any mana it costs paid together with the tutor's `tutor_cost`,
/// never by `obj` tapping for it when the cost taps `obj`
/// ([`activation_mana_payable_now`]). The engine's answer is read through
/// `legality`, which may fund the mana the tutor's cast adds. A read past
/// the hold's budget, a probe `probes` has no budget for, or mana the
/// tutor's cast adds that no count prices reads as payable: the stand-down
/// direction.
fn activation_payable_beside(
    legality: &FollowUpLegality<'_, '_>,
    obj: &GameObject,
    index: usize,
    tutor_cost: &ManaCost,
    probes: &ProbeBudget,
) -> bool {
    let ctx = legality.ctx;
    let cost = activation_cost_before_target_selection(ctx.state, ctx.ai_player, obj.id, index);
    let mana = cost.as_ref().and_then(activation_mana_cost);
    let activatable = legality.read(mana.as_ref(), Some(ACTIVATION_READ_COPIES), |state| {
        can_activate_ability_now(state, ctx.ai_player, obj.id, index)
    });
    if activatable == Some(false) {
        return false;
    }
    if cost
        .as_ref()
        .is_some_and(|cost| sacrifices_a_source_the_ai_does_not_control(ctx, obj, cost))
    {
        return false;
    }
    mana.is_none_or(|mana| {
        legality.cast_mana == TutorCastMana::Unpriced
            || !legality.probe(probes)
            || activation_mana_payable_now(
                ctx.state,
                ctx.ai_player,
                obj.id,
                index,
                &sum_mana_costs([tutor_cost, &mana]),
            )
    })
}

/// What the tutor's own cast adds to the mana a follow-up is paid from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TutorCastMana {
    /// Nothing.
    None,
    /// The mana of a cast trigger it sets off that only makes mana (CR 603.2
    /// + CR 106.4), which no count of the AI's sources prices.
    Unpriced,
}

/// How much mana of each type [`FollowUpLegality`] funds the AI's pool with,
/// and so the most a follow-up it reads may cost.
const FUNDED_MANA_PER_TYPE: u32 = 16;

/// The engine's legality reads for a draw after the tutor, made on one copy
/// of the state once the tutor has been cast and has resolved
/// ([`FollowUpLegality::post_tutor_copy`]). The copy, and the copies the
/// engine makes answering each read, are charged to the hold's `clones`
/// before they are made. With mana the tutor's cast adds unpriced
/// ([`TutorCastMana::Unpriced`]), the copy's AI mana pool holds
/// [`FUNDED_MANA_PER_TYPE`] mana of each type, so only what is not mana (its
/// timing, its taps, a card to discard, a limit) can stop the follow-up;
/// otherwise its mana is also read against the AI's sources beside the
/// tutor's cost.
struct FollowUpLegality<'a, 'b> {
    ctx: &'a PolicyContext<'b>,
    tutor: ObjectId,
    clones: &'a CloneBudget,
    cast_mana: TutorCastMana,
    post_tutor: OnceCell<Option<GameState>>,
}

impl FollowUpLegality<'_, '_> {
    /// What `answer` says of the state a follow-up costing `cost` is read on,
    /// the engine making at most `copies` state copies to say it. `None`, the
    /// stand-down direction: with no bound on those copies, past `clones`,
    /// out of time before or after it answers, or for a cost the funded pool
    /// cannot cover.
    fn read(
        &self,
        cost: Option<&ManaCost>,
        copies: Option<u32>,
        answer: impl FnOnce(&GameState) -> bool,
    ) -> Option<bool> {
        let copies = copies?;
        if self.ctx.deadline_expired() {
            return None;
        }
        if self.cast_mana == TutorCastMana::Unpriced
            && cost.is_some_and(|cost| cost.mana_value() > FUNDED_MANA_PER_TYPE)
        {
            return None;
        }
        let state = self
            .post_tutor
            .get_or_init(|| self.post_tutor_copy())
            .as_ref()?;
        if !self.clones.spend_many(state, copies) {
            return None;
        }
        let answer = answer(state);
        (!self.ctx.deadline_expired()).then_some(answer)
    }

    /// Whether an auto-pay probe may be made: one of `probes`, and its state
    /// copy charged to `clones`. Without either, the cost it would read is
    /// taken to be payable, the stand-down direction.
    fn probe(&self, probes: &ProbeBudget) -> bool {
        probes.take(self.ctx)
            && self
                .clones
                .spend_many(self.ctx.state, AUTO_PAY_PROBE_COPIES)
    }

    /// CR 601.2i + CR 608.2n: a copy of the state with the tutor cast this
    /// turn and resolved into its graveyard, at `clones`' expense, so a
    /// follow-up that asks whether a spell was cast this turn reads the
    /// tutor's and one that discards a card no longer has the tutor to
    /// discard. CR 106.4: with unpriced mana, the funded mana is in the AI's
    /// pool.
    fn post_tutor_copy(&self) -> Option<GameState> {
        let tutor = self.ctx.state.objects.get(&self.tutor)?;
        let mut state = self.clones.copy(self.ctx.state)?;
        record_cast_and_resolution(&mut state, tutor, self.ctx.ai_player)?;
        if self.cast_mana == TutorCastMana::None {
            return Some(state);
        }
        let player = state
            .players
            .iter_mut()
            .find(|player| player.id == self.ctx.ai_player)?;
        for mana_type in [
            ManaType::White,
            ManaType::Blue,
            ManaType::Black,
            ManaType::Red,
            ManaType::Green,
            ManaType::Colorless,
        ] {
            for _ in 0..FUNDED_MANA_PER_TYPE {
                player
                    .mana_pool
                    .add(ManaUnit::new(mana_type, ObjectId(0), false, Vec::new()));
            }
        }
        Some(state)
    }
}

/// Which of a card's faces reach the top card ([`face_reaches_top_card`]).
#[derive(Clone, Copy)]
struct FacesReaching {
    own: bool,
    back: bool,
}

/// The alternative casts of `card` for `player` that cast a face that
/// reaches the top card (`reaching`). A face-down cast (CR 702.37b + CR
/// 702.37c: morph and megamorph; CR 702.168a + CR 702.168b: disguise) is a
/// 2/2 creature with no name, subtypes or mana cost and no text but
/// disguise's ward {2} (CR 708.2), so it reaches nothing. Every other
/// alternative that is not a back face casts the card's own face up —
/// evoke (CR 702.74a), prototype (CR 702.160a), warp (CR 702.185a), a cast
/// permission — with its triggers. A card whose own morph, megamorph or
/// disguise lists the face-down cast is asked again without that keyword,
/// which drops only that cast. When the keyword comes from another object's
/// effect the engine cannot tell the face-down cast from the face-up ones,
/// so none of them is credited; back faces still are.
///
/// Every listing is charged to `clones` before the engine is asked
/// ([`bounded_display_alternative_spell_casts`]), and telling the casts apart
/// copies the state at their expense too; none is copied when every cast
/// casts a reaching face face up. `None` when a copy is needed and none is
/// left.
fn creditable_alternative_casts(
    ctx: &PolicyContext<'_>,
    card: &GameObject,
    reaching: FacesReaching,
    clones: &CloneBudget,
) -> Option<Vec<DisplayAlternativeSpellCast>> {
    let state = ctx.state;
    let player = ctx.ai_player;
    let casts = bounded_display_alternative_spell_casts(ctx, card, state, clones)?;
    let back_face = card.back_face.is_some();
    let face_down = !casts.is_empty() && has_effective_face_down_keyword(state, card.id);
    let every_face_reaches = reaching.own && (reaching.back || !back_face);
    if !face_down && every_face_reaches {
        return Some(casts);
    }
    // The own face's face-up casts, listed on a copy without its own morph,
    // megamorph or disguise when it has one.
    let mut own_face_up = !face_down;
    let mut face_up_state = None;
    let mut casts = casts;
    if face_down && reaching.own {
        let mut face_up = clones.copy(state)?;
        if let Some(copy) = face_up.objects.get_mut(&card.id) {
            let face_down = |keyword: &Keyword| {
                matches!(
                    keyword,
                    Keyword::Morph(_) | Keyword::Megamorph(_) | Keyword::Disguise(_)
                )
            };
            copy.keywords.retain(|keyword| !face_down(keyword));
            copy.base_keywords.retain(|keyword| !face_down(keyword));
        }
        if !has_effective_face_down_keyword(&face_up, card.id) {
            own_face_up = true;
            let face_up_card = face_up.objects.get(&card.id)?;
            casts = bounded_display_alternative_spell_casts(ctx, face_up_card, &face_up, clones)?;
            face_up_state = Some(face_up);
        }
    }
    if own_face_up && every_face_reaches {
        return Some(casts);
    }
    let listing = face_up_state.as_ref().unwrap_or(state);
    let own_face = if back_face && !casts.is_empty() {
        Some(own_face_alternative_casts(
            listing, player, card.id, clones,
        )?)
    } else {
        None
    };
    Some(
        casts
            .into_iter()
            .filter(|alt| match &own_face {
                Some(own_face) if !own_face.contains(alt) => reaching.back,
                _ => own_face_up && reaching.own,
            })
            .collect(),
    )
}

/// Whether `object_id` can be cast face down by a morph, megamorph or
/// disguise keyword it has, printed or granted.
fn has_effective_face_down_keyword(state: &GameState, object_id: ObjectId) -> bool {
    [
        KeywordKind::Morph,
        KeywordKind::Megamorph,
        KeywordKind::Disguise,
    ]
    .into_iter()
    .any(|kind| object_has_effective_keyword_kind(state, object_id, kind))
}

/// Whether casting a face with these characteristics gets the AI the top
/// card of its library: cascade (CR 702.85a), a spell ability that draws or
/// reaches it ([`ability_reaches_top_card`]), or, for a permanent spell, an
/// enters-the-battlefield trigger of its own that does (CR 603.6a). A land is
/// played, not cast, so its triggers are not counted.
fn face_reaches_top_card<'a>(
    core_types: &[CoreType],
    cascade: bool,
    abilities: &[AbilityDefinition],
    triggers: impl IntoIterator<Item = &'a TriggerDefinition>,
    controller: PlayerId,
) -> bool {
    let permanent = !core_types.contains(&CoreType::Land)
        && core_types
            .iter()
            .any(|core_type| core_type.is_permanent_type());
    cascade
        || abilities
            .iter()
            .filter(|ability| ability.kind == AbilityKind::Spell)
            .any(|ability| ability_reaches_top_card(ability, controller))
        || permanent
            && triggers.into_iter().any(|trigger| {
                trigger.mode == TriggerMode::ChangesZone
                    && trigger.destination == Some(Zone::Battlefield)
                    && matches!(trigger.valid_card, Some(TargetFilter::SelfRef))
                    && trigger
                        .execute
                        .as_deref()
                        .is_some_and(|execute| ability_reaches_top_card(execute, controller))
            })
}

/// Whether `ability`'s chain, for its `controller`, draws a card or reaches
/// the top card of the library otherwise ([`chain_reaches_top_card`]).
fn ability_reaches_top_card(ability: &AbilityDefinition, controller: PlayerId) -> bool {
    let effects = effects_for_controller(ability, controller);
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::Draw { .. }))
        || chain_reaches_top_card(&effects, controller)
}

/// The effects of `ability`'s chain done for its `controller`, in every
/// branch it may take: its sub-abilities, an "otherwise" branch (CR 608.2c)
/// and each mode (CR 700.2), so a top card reached in either branch of a
/// reveal counts. A node whose "each player" scope leaves the controller
/// out (CR 608.2c: "each opponent") acts for other players only
/// ([`scope_reaches_controller`]).
fn effects_for_controller(ability: &AbilityDefinition, controller: PlayerId) -> Vec<&Effect> {
    collect_scoped_nodes(ability, AbilityScope::Potential)
        .into_iter()
        .filter(|node| scope_reaches_controller(node.player_scope.as_ref(), controller))
        .map(|node| &*node.effect)
        .collect()
}

/// Whether a node with this "each player" `scope` acts for its `controller`:
/// with no scope it does, and otherwise when the scope may include the
/// controller ([`scope_may_include`]).
fn scope_reaches_controller(scope: Option<&PlayerFilter>, controller: PlayerId) -> bool {
    scope.is_none_or(|scope| scope_may_include(scope, controller, controller))
}

/// Whether a chain of effects done for its `controller` gets the top card of
/// the controller's library into its hand or onto the battlefield, or lets
/// it cast or play the card, without drawing it:
///
/// * a look at the top cards that keeps some in hand or on the battlefield
///   (`Dig`), or a reveal until a card that does (`RevealUntil`);
/// * discover (CR 701.57a: the card is cast or put into hand), cascade (CR
///   702.85a), or a free cast from among cards in the library;
/// * manifesting (CR 701.40a), manifesting dread (CR 701.62a) or cloaking
///   (CR 701.58a) the top card: it is put onto the battlefield face down;
/// * a reveal of the top card (CR 701.20a), or a look with no destination
///   (`Dig`: the engine leaves the kept cards in place for the instructions
///   after it, and one that keeps none, a look at or reveal of the top cards
///   whose count may vary, leaves them all for those instructions to place),
///   that the chain then gets ([`moves_shown_top_card`]);
/// * a move from the library to hand or battlefield in a chain that doesn't
///   search it (a search's move is a tutor's, not the top card's);
/// * an exile of the top card (`ExileTop`, `ExileFromTopUntil`) that the
///   chain then gets back ([`recovers_from_exile`]). An exile that nothing
///   returns, or of another player's library, is not.
///
/// A look that puts what it keeps into a zone and keeps no card gets none.
/// Its callers leave out the effects done for other players only
/// ([`effects_for_controller`]).
fn chain_reaches_top_card(effects: &[&Effect], controller: PlayerId) -> bool {
    let reaches_directly = effects.iter().any(|effect| match effect {
        Effect::Dig {
            player,
            destination: Some(destination),
            source: DigSource::Library,
            keep_count,
            ..
        } => own_library(player) && kept(destination) && *keep_count != Some(0),
        Effect::RevealUntil {
            player,
            kept_destination,
            ..
        } => own_library(player) && kept(kept_destination),
        Effect::Discover { player, .. } => own_library(player),
        Effect::Cascade | Effect::ManifestDread => true,
        Effect::FreeCastFromZones { zones, .. } => zones.contains(&Zone::Library),
        Effect::Manifest {
            target,
            object_source: None,
            ..
        }
        | Effect::Cloak {
            target,
            object_source: None,
            ..
        } => own_library(target),
        _ => false,
    });
    let shows_top = effects.iter().any(|effect| match effect {
        Effect::RevealTop { player, .. } => own_library(player),
        Effect::Dig {
            player,
            destination: None,
            source: DigSource::Library,
            ..
        } => own_library(player),
        _ => false,
    });
    let searches = effects
        .iter()
        .any(|effect| matches!(effect, Effect::SearchLibrary { .. }));
    let moves_from_library = |effect: &&Effect| match effect {
        Effect::ChangeZone {
            origin: Some(Zone::Library),
            destination,
            ..
        }
        | Effect::ChangeZoneAll {
            origin: Some(Zone::Library),
            destination,
            ..
        } => kept(destination),
        _ => false,
    };
    let exiles_top = effects.iter().any(|effect| match effect {
        Effect::ExileTop {
            player,
            position: LibraryPosition::Top,
            ..
        }
        | Effect::ExileFromTopUntil { player, .. } => own_library(player),
        _ => false,
    });
    reaches_directly
        || shows_top && effects.iter().any(|effect| moves_shown_top_card(effect))
        || !searches && effects.iter().any(moves_from_library)
        || exiles_top
            && effects
                .iter()
                .any(|effect| recovers_from_exile(effect, controller))
}

/// Whether a card put here is the AI's to use: its hand or the battlefield.
fn kept(zone: &Zone) -> bool {
    matches!(zone, Zone::Hand | Zone::Battlefield)
}

/// Whether an effect gets a card a reveal or look left on the library for
/// the AI: a move of it to hand or battlefield (CR 608.2c: "if it's a land
/// card, put it onto the battlefield; otherwise, put it into your hand"), a
/// cast of it or of a copy of it while the ability resolves, or a
/// permission to play it ([`permission_plays_the_card`]).
fn moves_shown_top_card(effect: &Effect) -> bool {
    match effect {
        Effect::ChangeZone {
            origin: None | Some(Zone::Library),
            destination,
            ..
        }
        | Effect::ChangeZoneAll {
            origin: None | Some(Zone::Library),
            destination,
            ..
        } => kept(destination),
        // A cast of the source itself, or of a card in another zone, does
        // not cast the card shown.
        Effect::CastFromZone { target, .. } => {
            !matches!(target, TargetFilter::SelfRef)
                && target
                    .extract_in_zone()
                    .is_none_or(|zone| zone == Zone::Library)
        }
        Effect::CastCopyOfCard { .. } => true,
        Effect::GrantCastingPermission {
            permission,
            grantee,
            ..
        } => permission_plays_the_card(permission, grantee),
        _ => false,
    }
}

/// Whether a permission lets the AI play the card it names from where it
/// is now. Warp, plot and foretell cast on a later turn (CR 702.185a,
/// CR 702.170d, CR 702.143d); an Adventure's permission is for the creature
/// exiled from the stack.
fn permission_plays_the_card(permission: &CastingPermission, grantee: &PermissionGrantee) -> bool {
    let plays_now = match permission {
        CastingPermission::PlayFromExile { .. }
        | CastingPermission::ExileWithAltCost { .. }
        | CastingPermission::ExileWithAltAbilityCost { .. } => true,
        CastingPermission::AdventureCreature
        | CastingPermission::WarpExile { .. }
        | CastingPermission::Plotted { .. }
        | CastingPermission::Foretold { .. } => false,
    };
    let to_the_ai = match grantee {
        PermissionGrantee::AbilityController
        | PermissionGrantee::ObjectOwner
        | PermissionGrantee::ObjectExiler => true,
        PermissionGrantee::ParentTargetController
        | PermissionGrantee::TriggeringSourceController => false,
    };
    plays_now && to_the_ai
}

/// Whether `player` names the library of the ability's controller.
fn own_library(player: &TargetFilter) -> bool {
    matches!(
        player,
        TargetFilter::Controller | TargetFilter::SourceController
    )
}

/// Whether an effect gets a card the chain exiled back for its `controller`:
/// a move from exile to hand or battlefield, directly or by a delayed
/// trigger; a cast of it while the ability resolves ("you may cast that
/// card", a free cast from among cards in exile); or a permission to play it
/// from exile.
fn recovers_from_exile(effect: &Effect, controller: PlayerId) -> bool {
    match effect {
        Effect::ChangeZone {
            origin: Some(Zone::Exile),
            destination: Zone::Hand | Zone::Battlefield,
            ..
        } => true,
        // A cast of the source itself, or of a card in a zone other than
        // exile, does not cast the exiled card.
        Effect::CastFromZone { target, .. } => {
            !matches!(target, TargetFilter::SelfRef)
                && target
                    .extract_in_zone()
                    .is_none_or(|zone| zone == Zone::Exile)
        }
        Effect::FreeCastFromZones { zones, .. } => zones.contains(&Zone::Exile),
        Effect::CreateDelayedTrigger { effect, .. } => effects_for_controller(effect, controller)
            .into_iter()
            .any(|effect| recovers_from_exile(effect, controller)),
        Effect::GrantCastingPermission {
            permission,
            grantee,
            ..
        } => permission_plays_the_card(permission, grantee),
        _ => false,
    }
}

/// Whether this node of a stack entry makes `player` draw: a `Draw` whose
/// recipient may be `player` ([`named_player_may_be`]), or a player it
/// targets (CR 115.1).
fn node_draws_for(node: &ResolvedAbility, player: PlayerId) -> bool {
    let Effect::Draw { target, .. } = &node.effect else {
        return false;
    };
    named_player_may_be(
        target,
        node.player_scope.as_ref(),
        node.controller,
        node.scoped_player,
        player,
    )
    .unwrap_or_else(|| targets_player(&node.targets, player))
}

/// Whether the player `target` names, on an instruction `controller`
/// controls with this "each player" `scope` visiting `scoped_player`, may be
/// `player`: its controller (CR 109.5), each player the scope covers (CR
/// 608.2c, [`scope_may_include`]), the player it is visiting, or an
/// opponent. A player read from the triggering event or a parent target is
/// not knowable here and counts, the stand-down direction. `None` when only
/// the players the instruction targets (CR 115.1) say.
fn named_player_may_be(
    target: &TargetFilter,
    scope: Option<&PlayerFilter>,
    controller: PlayerId,
    scoped_player: Option<PlayerId>,
    player: PlayerId,
) -> Option<bool> {
    if let Some(scope) = scope {
        return Some(scope_may_include(scope, controller, player));
    }
    match target {
        TargetFilter::Controller | TargetFilter::SelfRef | TargetFilter::SourceController => {
            Some(controller == player)
        }
        TargetFilter::ScopedPlayer => Some(scoped_player.unwrap_or(controller) == player),
        // CR 506.2: the defending player is an opponent of the attacker's
        // controller.
        TargetFilter::DefendingPlayer { .. } | TargetFilter::Opponent => Some(controller != player),
        TargetFilter::TriggeringPlayer
        | TargetFilter::TriggeringSpellController
        | TargetFilter::TriggeringSourceController
        | TargetFilter::ParentTargetController
        | TargetFilter::EventTargetController => Some(true),
        _ => None,
    }
}

/// Whether `targets` names `player`.
fn targets_player(targets: &[TargetRef], player: PlayerId) -> bool {
    targets
        .iter()
        .any(|target| matches!(target, TargetRef::Player(id) if *id == player))
}

/// Whether an "each player" scope on an ability `controller` controls may
/// include `player`. Opponent-relative scopes never include the controller; a
/// scope naming a player by the event, a vote, a choice or a target may be
/// anyone and counts, the stand-down direction.
fn scope_may_include(scope: &PlayerFilter, controller: PlayerId, player: PlayerId) -> bool {
    match scope {
        PlayerFilter::Controller => controller == player,
        PlayerFilter::All => true,
        PlayerFilter::HasLostTheGame => false,
        PlayerFilter::Opponent
        | PlayerFilter::OpponentLostLife
        | PlayerFilter::OpponentGainedLife
        | PlayerFilter::OpponentDealtDamage { .. }
        | PlayerFilter::OpponentAttacked { .. }
        | PlayerFilter::OpponentAttackingEnchantedPlayer
        | PlayerFilter::OpponentOtherThanTriggering
        | PlayerFilter::DefendingPlayer => controller != player,
        PlayerFilter::AllExcept { relation, .. }
        | PlayerFilter::PerformedActionThisWay { relation, .. }
        | PlayerFilter::ControlsCount { relation, .. }
        | PlayerFilter::PlayerAttribute { relation, .. }
        | PlayerFilter::TrackedSetPossessor { relation, .. } => match relation {
            PlayerRelation::Controller => controller == player,
            PlayerRelation::Opponent => controller != player,
            PlayerRelation::All => true,
        },
        PlayerFilter::AnyOf { filters } => filters
            .iter()
            .any(|filter| scope_may_include(filter, controller, player)),
        PlayerFilter::HighestSpeed
        | PlayerFilter::ZoneChangedThisWay
        | PlayerFilter::OwnersOfCardsExiledBySource
        | PlayerFilter::TriggeringPlayer
        | PlayerFilter::TriggeringSourceController
        | PlayerFilter::OpponentOfTriggeringPlayer
        | PlayerFilter::OpponentOfTriggeringPlayerNotAttacked
        | PlayerFilter::VotedFor { .. }
        | PlayerFilter::ParentObjectTargetController
        | PlayerFilter::ChosenPlayer { .. }
        | PlayerFilter::ParentObjectTargetOwner
        | PlayerFilter::GrantingObjectCaster
        | PlayerFilter::TargetPlayer
        | PlayerFilter::DeclaredPlayers { .. } => true,
    }
}

/// What the AI may still do this turn that sets off a trigger, read without
/// copying the state, each answer once.
///
/// CR 508.1 + CR 500.8: which of the AI's creatures can still be declared as
/// attackers this turn, in this turn's combat or an extra one, as the engine
/// reads it (`attacker_declaration_pending_for`, CR 508.1a + CR 302.6:
/// untapped, without defender, and under the AI's control since the turn
/// began or with haste).
///
/// CR 305.1 + CR 305.2a + CR 505.6b: whether the AI can still play a land
/// this turn ([`Self::can_play_land`]).
struct LaterThisTurn<'c, 's> {
    ctx: &'c PolicyContext<'s>,
    attackers: OnceCell<usize>,
    land_play: OnceCell<bool>,
}

impl<'c, 's> LaterThisTurn<'c, 's> {
    fn new(ctx: &'c PolicyContext<'s>) -> Self {
        Self {
            ctx,
            attackers: OnceCell::new(),
            land_play: OnceCell::new(),
        }
    }

    fn can_attack(&self, creature: ObjectId) -> bool {
        attacker_declaration_pending_for(self.ctx.state, creature)
    }

    /// How many of the AI's creatures can still be declared as attackers.
    fn attackers_available(&self) -> usize {
        let ctx = self.ctx;
        *self.attackers.get_or_init(|| {
            ctx.state
                .battlefield
                .iter()
                .filter(|&&id| {
                    ctx.state
                        .objects
                        .get(&id)
                        .is_some_and(|creature| creature.controller == ctx.ai_player)
                        && self.can_attack(id)
                })
                .count()
        })
    }

    fn any_can_attack(&self) -> bool {
        self.attackers_available() > 0
    }

    /// Whether creatures are attacking in this turn's combat.
    fn attacking_now(&self) -> bool {
        self.ctx
            .state
            .combat
            .as_ref()
            .is_some_and(|combat| !combat.attackers.is_empty())
    }

    /// CR 509.1: whether blockers are still to be declared against an attack
    /// of the AI's this turn: a creature can still attack, or creatures
    /// attack and the declare blockers step is ahead.
    fn blockers_ahead(&self) -> bool {
        self.any_can_attack()
            || (self.ctx.state.phase < Phase::DeclareBlockers && self.attacking_now())
    }

    /// CR 508.1a + CR 509.1h: whether `creature` itself can still be an
    /// attacker that blockers are declared against: it can still be declared
    /// as an attacker, or it attacks and the declare blockers step is ahead.
    fn attacks_into_blocks(&self, creature: ObjectId) -> bool {
        self.can_attack(creature)
            || (self.ctx.state.phase < Phase::DeclareBlockers
                && self.ctx.state.combat.as_ref().is_some_and(|combat| {
                    combat
                        .attackers
                        .iter()
                        .any(|attacker| attacker.object_id == creature)
                }))
    }

    /// CR 509.1a: whether `creature` can still be declared as a blocker this
    /// turn: blockers are still to be declared, and it is an untapped
    /// creature of a defending player. Once creatures attack, the engine
    /// lists those (`get_valid_blocker_ids`). Before then, with no combat
    /// yet or the empty one of the beginning of combat step (CR 507.1), any
    /// player but the active one may become a defending player (CR 506.2),
    /// and `creature` is read as the engine reads a blocker, without a state
    /// copy: on the battlefield, phased in, untapped, and without decayed (CR
    /// 702.147a). Either way it must not be detained (CR 701.35a) nor under
    /// a "can't block" or "can't attack or block" restriction (CR 509.1b), as
    /// the engine's blocker constraints list those. Out of time, it is taken
    /// to: the stand-down direction.
    fn can_block(&self, creature: ObjectId) -> bool {
        if !self.blockers_ahead() {
            return false;
        }
        let state = self.ctx.state;
        if self.ctx.deadline_expired() {
            return true;
        }
        let Some(obj) = state.objects.get(&creature) else {
            return false;
        };
        let listed = if self.attacking_now() {
            get_valid_blocker_ids(state).contains(&creature)
        } else {
            obj.zone == Zone::Battlefield
                && !obj.is_phased_out()
                && obj.controller != state.active_player
                && obj.card_types.core_types.contains(&CoreType::Creature)
                && !obj.tapped
                && !obj.has_keyword(&Keyword::Decayed)
        };
        if !listed || !obj.detained_by.is_empty() {
            return false;
        }
        let restricted = matches!(
            blocker_constraints_for_player(state, obj.controller, &HashMap::new()).get(&creature),
            Some(CombatRequirement::CantBlock { .. })
        );
        self.ctx.deadline_expired() || !restricted
    }

    /// CR 509.1g + CR 510.1d: whether `creature` is a blocking creature
    /// blocking at least one attacking creature, so it assigns combat damage.
    fn blocks_an_attacker(&self, creature: ObjectId) -> bool {
        self.ctx.state.combat.as_ref().is_some_and(|combat| {
            combat
                .blocker_to_attacker
                .get(&creature)
                .is_some_and(|attackers| !attackers.is_empty())
        })
    }

    /// CR 305.1 + CR 305.2a + CR 505.6b: whether the AI can still play a land
    /// this turn: its turn, a main phase now or still ahead, fewer lands
    /// played than its turn allows (with those statics add, CR 305.2), and a
    /// land it may play: a land card in its hand, or the front face of a
    /// modal double-faced card whose back face is a land (CR 712.12; a
    /// transforming card's back face is not played, CR 712.8a), or a land in
    /// a graveyard or exile that a permission lets it play, as the engine
    /// lists those (CR 604.2). A permission to play the top card of its
    /// library is read on its own ([`can_draw_this_turn`]). An effect that
    /// stops a land play is not read. Past [`MAX_DRAW_SCAN_OBJECTS`] cards in
    /// those zones, or out of time, it is taken to: the stand-down direction.
    fn can_play_land(&self) -> bool {
        let ctx = self.ctx;
        *self.land_play.get_or_init(|| {
            let state = ctx.state;
            if !is_turn_player(state, ctx.ai_player) || state.phase > Phase::PostCombatMain {
                return false;
            }
            let Some(player) = state.players.iter().find(|p| p.id == ctx.ai_player) else {
                return false;
            };
            let played = if state.format_config.topology().has_shared_team_turns() {
                player.lands_played_this_turn
            } else {
                state.lands_played_this_turn
            };
            let allowed = state
                .max_lands_per_turn
                .saturating_add(additional_land_drops(state, ctx.ai_player));
            if played >= allowed {
                return false;
            }
            let other_zones = state
                .players
                .iter()
                .map(|p| p.graveyard.len())
                .sum::<usize>()
                .saturating_add(state.exile.len());
            if ctx.deadline_expired()
                || player.hand.len().saturating_add(other_zones) > MAX_DRAW_SCAN_OBJECTS
            {
                return true;
            }
            let land_in_hand = player.hand.iter().any(|id| {
                state.objects.get(id).is_some_and(|card| {
                    card.card_types.core_types.contains(&CoreType::Land)
                        || card.back_face.as_ref().is_some_and(|face| {
                            face.layout_kind == Some(LayoutKind::Modal)
                                && face.card_types.core_types.contains(&CoreType::Land)
                        })
                })
            });
            if land_in_hand
                || !graveyard_lands_playable_by_permission(state, ctx.ai_player).is_empty()
                || ctx.deadline_expired()
            {
                return true;
            }
            !exile_lands_playable_by_permission(state, ctx.ai_player).is_empty()
                || ctx.deadline_expired()
        })
    }
}

/// Whether a triggered ability of the AI's, on `source`, can still trigger
/// later in its own turn: not a step or phase trigger whose step has passed
/// (CR 500.1 order), and an attack, block, combat-damage or land-play
/// trigger only while what sets it off is still to come
/// ([`event_trigger_can_fire_later`]). Whose turn it is scoped to is read
/// first, by the caller.
fn trigger_can_fire_later_this_turn(
    ctx: &PolicyContext<'_>,
    source: ObjectId,
    trigger: &TriggerDefinition,
    later: &LaterThisTurn<'_, '_>,
) -> bool {
    if let Some(step) = trigger.phase {
        return step > ctx.state.phase;
    }
    event_trigger_can_fire_later(ctx, source, trigger, later).unwrap_or(true)
}

/// Whether a trigger on `source` set off by a combat declaration, by combat damage or by a land play can still trigger
/// later this turn ([`LaterThisTurn`]). `None` for any other trigger.
///
/// * CR 508.3a + CR 508.3d: an attack trigger, while a creature can still be
///   declared as an attacker: `source` itself for "whenever this creature
///   attacks", else any creature of the AI's, enough of them for a count
///   the trigger reads ([`attack_counts_may_hold`]).
/// * CR 508.3f + CR 509.1h + CR 509.3g: a block, "blocked" or "isn't
///   blocked" trigger, while blockers are still to be declared
///   ([`LaterThisTurn::blockers_ahead`]). One set off by `source` itself
///   (an attacker-side "blocked" or "isn't blocked" trigger always is; a
///   block or "becomes blocked" one when it names this creature) needs
///   that creature: as an attacker, on a creature of the player whose turn
///   it is, it must still be able to attack or be attacking
///   ([`LaterThisTurn::attacks_into_blocks`]); as a blocker, otherwise, it
///   must be able to block ([`LaterThisTurn::can_block`], CR 509.1a: only a
///   defending player's untapped creatures block).
/// * CR 510.2: a combat-damage trigger, until combat damage is over. CR
///   506.2 + CR 510.1d: one that needs `source` itself to deal the damage,
///   on a creature of a player whose turn it isn't, can be set off only as
///   that creature blocks, dealing damage to an attacking creature: so only
///   while it can still block or blocks an attacking creature
///   ([`LaterThisTurn::blocks_an_attacker`]), and not when the damage must
///   be dealt to a player, planeswalker or battle.
/// * CR 305.1: a land-play trigger, while the AI can still play a land.
fn event_trigger_can_fire_later(
    ctx: &PolicyContext<'_>,
    source: ObjectId,
    trigger: &TriggerDefinition,
    later: &LaterThisTurn<'_, '_>,
) -> Option<bool> {
    let state = ctx.state;
    let source_attacks_this_turn = || {
        state
            .objects
            .get(&source)
            .is_some_and(|obj| is_turn_player(state, obj.controller))
    };
    let counts_may_hold = || {
        trigger.condition.as_ref().is_none_or(|condition| {
            let controller = state
                .objects
                .get(&source)
                .map_or(ctx.ai_player, |obj| obj.controller);
            attack_counts_may_hold(state, condition, controller, ctx.ai_player, later)
        })
    };
    let self_ref = matches!(trigger.valid_card, Some(TargetFilter::SelfRef));
    match trigger.mode {
        TriggerMode::Attacks if self_ref => Some(later.can_attack(source) && counts_may_hold()),
        TriggerMode::Attacks
        | TriggerMode::AttackersDeclared
        | TriggerMode::AttackersDeclaredOneTarget
        | TriggerMode::YouAttack => Some(later.any_can_attack() && counts_may_hold()),
        TriggerMode::AttackerBlocked
        | TriggerMode::AttackerBlockedOnce
        | TriggerMode::AttackerBlockedByCreature
        | TriggerMode::AttackerUnblocked
        | TriggerMode::AttackerUnblockedOnce => {
            Some(later.attacks_into_blocks(source) && counts_may_hold())
        }
        TriggerMode::AttacksOrBlocks
        | TriggerMode::Blocks
        | TriggerMode::BecomesBlocked
        | TriggerMode::BlocksOrBecomesBlocked
            if self_ref =>
        {
            if source_attacks_this_turn() {
                return Some(match trigger.mode {
                    TriggerMode::AttacksOrBlocks => later.can_attack(source),
                    TriggerMode::BecomesBlocked | TriggerMode::BlocksOrBecomesBlocked => {
                        later.attacks_into_blocks(source)
                    }
                    _ => false,
                });
            }
            Some(trigger.mode != TriggerMode::BecomesBlocked && later.can_block(source))
        }
        TriggerMode::AttacksOrBlocks
        | TriggerMode::Blocks
        | TriggerMode::BlockersDeclared
        | TriggerMode::BlocksOrBecomesBlocked
        | TriggerMode::BecomesBlocked
        | TriggerMode::YouAttackUnblocked => Some(later.blockers_ahead() && counts_may_hold()),
        TriggerMode::DamageDone | TriggerMode::DamageDoneOnce
            if trigger.damage_kind == DamageKindFilter::CombatOnly =>
        {
            if state.phase > Phase::CombatDamage {
                return Some(false);
            }
            let blocks_only = matches!(trigger.valid_source, Some(TargetFilter::SelfRef))
                && !source_attacks_this_turn();
            Some(
                !blocks_only
                    || ((later.can_block(source) || later.blocks_an_attacker(source))
                        && trigger
                            .valid_target
                            .as_ref()
                            .is_none_or(may_be_an_attacking_creature)),
            )
        }
        TriggerMode::LandPlayed => Some(later.can_play_land()),
        _ => None,
    }
}

/// CR 508.1a + CR 603.2: whether the attacker counts `condition` reads ("you
/// attack with two or more creatures", "none of those creatures attacked
/// you") may hold for an attack the AI can still declare, a trigger
/// `controller` controls. A count of the AI's attackers runs from one (or
/// none, when only some of them are counted) to every creature that can
/// still attack; a count of another player's attackers is none. A count of
/// the creatures attacking `controller` is at least one when `controller`
/// is the only thing the AI can attack (CR 506.3: a player, planeswalker or
/// battle), else from none. Every other condition, and a count of an
/// unknown player's attackers, may hold: the stand-down direction.
fn attack_counts_may_hold(
    state: &GameState,
    condition: &TriggerCondition,
    controller: PlayerId,
    ai_player: PlayerId,
    later: &LaterThisTurn<'_, '_>,
) -> bool {
    let recurse = |inner: &TriggerCondition| {
        attack_counts_may_hold(state, inner, controller, ai_player, later)
    };
    match condition {
        TriggerCondition::And { conditions } => conditions.iter().all(recurse),
        TriggerCondition::Or { conditions } => conditions.iter().any(recurse),
        TriggerCondition::EventTime { condition } => recurse(condition),
        TriggerCondition::AttackersDeclaredCount {
            subject,
            comparator,
            count,
        } => {
            let available = later.attackers_available();
            let (fewest, most) = match subject {
                AttackersDeclaredCountSubject::Controller { scope, filter } => {
                    let names_ai = match scope {
                        ControllerRef::You => Some(controller == ai_player),
                        ControllerRef::Opponent => Some(controller != ai_player),
                        _ => None,
                    };
                    match names_ai {
                        Some(false) => (0, 0),
                        _ => (usize::from(filter.is_none()), available),
                    }
                }
                AttackersDeclaredCountSubject::AttackTarget {
                    controller: ControllerRef::You,
                    attacked: AttackTargetFilter::Player,
                    filter: None,
                } if only_attack_target_is(state, ai_player, controller) => (1, available),
                _ => (0, available),
            };
            let count = i32::try_from(*count).unwrap_or(i32::MAX);
            (fewest..=most).any(|attackers| {
                comparator.evaluate(i32::try_from(attackers).unwrap_or(i32::MAX), count)
            })
        }
        _ => true,
    }
}

/// CR 506.3 + CR 508.1b + CR 310.9b: whether `defender` is all `attacker`
/// can attack this turn, as the engine lists the turn's attack targets
/// (`get_valid_attack_targets`): its opponents, their planeswalkers, and
/// the battles another player protects, a Siege `attacker` controls among
/// them.
fn only_attack_target_is(state: &GameState, attacker: PlayerId, defender: PlayerId) -> bool {
    state.active_player == attacker
        && get_valid_attack_targets(state) == [AttackTarget::Player(defender)]
}

/// Whether a combat-damage trigger's recipient filter may name an attacking
/// creature: not one naming only players (CR 102.1, CR 120.3: a player,
/// you, an opponent, a player by a predicate or a stated player), nor only
/// planeswalkers or battles. Any other filter may, the stand-down direction.
fn may_be_an_attacking_creature(filter: &TargetFilter) -> bool {
    match filter {
        TargetFilter::Or { filters } => filters.iter().any(may_be_an_attacking_creature),
        TargetFilter::Typed(typed) if !typed.type_filters.is_empty() => {
            !typed.type_filters.iter().all(|type_filter| {
                matches!(type_filter, TypeFilter::Planeswalker | TypeFilter::Battle)
            })
        }
        TargetFilter::Typed(typed) => typed.controller.is_none() || !typed.properties.is_empty(),
        TargetFilter::Player
        | TargetFilter::AllPlayers
        | TargetFilter::Controller
        | TargetFilter::Opponent
        | TargetFilter::PlayerMatching { .. }
        | TargetFilter::SpecificPlayer { .. } => false,
        _ => true,
    }
}

#[cfg(test)]
thread_local! {
    /// Test witness: search-choice selections scored on this thread.
    pub(crate) static SEARCH_SELECTIONS_SCORED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Score one whole `SelectCards` selection the engine issued for a search.
///
/// Whole-selection rather than per-card, because a multi-card search is
/// combinatorial: an opponent may pick the worst card of the chosen set (Gifts
/// Ungiven), and redundant names are worth less together than apart. A
/// single-card selection is just the degenerate case — rank 0 takes neither the
/// duplicate-name discount nor the decay, so it scores exactly its card's
/// intrinsic tutor value.
///
/// Both discounts are applied by **value rank, not by slice position**. The
/// caller hands over ids in whatever order the engine enumerated them —
/// combinations are emitted in pool order and the candidate list is then sorted
/// by `GameAction::cmp_stable`, i.e. by `ObjectId` — so a position-indexed decay
/// would discount by object id, and two selections holding the same cards could
/// score differently. Ranking makes the score a function of the *set*, which is
/// what "the opponent takes the worst card" actually models.
///
/// `wanted` is what the seat is looking for
/// ([`crate::combo::plan::PursuitView::wanted`]): a card in it takes the combo-piece
/// bonus scaled by how much the seat wants it.
pub(crate) fn score_search_choice_selection(
    state: &GameState,
    ai_player: PlayerId,
    chosen: &[ObjectId],
    wanted: &HashMap<String, f64>,
) -> f64 {
    #[cfg(test)]
    SEARCH_SELECTIONS_SCORED.with(|c| c.set(c.get() + 1));
    let available_mana = crate::zone_eval::available_mana(state, ai_player);
    let intent = crate::eval::strategic_intent(state, ai_player);
    let mana_constrained = materially_mana_constrained_state(state, ai_player);
    // Each card takes the larger of its two combo bonuses: the rehearsed want
    // (weighted by how close its combos are and how many share it) and the
    // static registry's curated near-reachable lines. Either alone may miss a
    // line the other knows.
    let combo_targets = combo_missing_piece_names(state, ai_player);

    let mut scored: Vec<(&str, f64)> = chosen
        .iter()
        .filter_map(|object_id| state.objects.get(object_id))
        .map(|object| {
            let registry_bonus = if combo_targets.contains(&object.name.as_str()) {
                COMBO_PIECE_TUTOR_BONUS
            } else {
                0.0
            };
            let wanted_bonus = wanted
                .get(&object.name.to_lowercase())
                .map_or(0.0, |weight| COMBO_PIECE_TUTOR_BONUS * weight);
            let score = tutor_object_score(object, available_mana, intent, mana_constrained)
                + registry_bonus.max(wanted_bonus);
            (object.name.as_str(), score)
        })
        .collect();

    // Descending before the redundancy discount, so the copy that keeps full
    // value is the most valuable one rather than the first one listed.
    scored.sort_by(|left, right| right.1.total_cmp(&left.1));
    let mut seen_names = HashSet::new();
    let mut values: Vec<f64> = scored
        .into_iter()
        .map(|(name, score)| {
            if seen_names.insert(name) {
                score
            } else {
                score * 0.7
            }
        })
        .collect();

    // Re-sort: a discounted duplicate can drop below a card it outranked before
    // the discount, and the decay must fall on whatever is weakest *now*.
    values.sort_by(|left, right| right.total_cmp(left));
    values
        .iter()
        .enumerate()
        .map(|(rank, score)| score * 0.88_f64.powi(rank as i32))
        .sum()
}

/// Score bump applied to a tutor target that closes a near-reachable combo
/// line. Sized to dominate the existing `tutor_object_score` cap of `0.8`,
/// so the combo-completing card is preferred over even the highest-EV
/// generic creature. Kept as a module-level constant so the rationale stays
/// adjacent to the call site rather than buried in [`super::PolicyPenalties`].
const COMBO_PIECE_TUTOR_BONUS: f64 = 1.5;

/// What casting a spell that searches gains while the seat is one card short
/// of a combo it has rehearsed and won with, scaled down for a combo further
/// off. Sized above the follow-up term's ceiling (`0.8 * 0.8`), so finding the
/// last piece is preferred to developing the board with the same mana.
const WANTED_CARD_TUTOR_CAST_BONUS: f64 = 0.7;

/// Returns the set of card names that, if tutored into the appropriate zone,
/// would complete a registered cEDH combo line for `ai_player`. Empty for
/// non-cEDH boards (combos with their normal pieces missing show up too,
/// but the names match cEDH staples — false positives are bounded by the
/// registry's curation).
fn combo_missing_piece_names(state: &GameState, ai_player: PlayerId) -> HashSet<&'static str> {
    let registry = crate::combo::ComboRegistry::default();
    registry
        .missing_pieces_for_near_reachable_lines(state, ai_player)
        .into_iter()
        .collect()
}

fn entry_score(
    entry: &engine::game::deck_loading::DeckEntry,
    available_mana: u32,
    intent: StrategicIntent,
    ctx: &PolicyContext<'_>,
) -> f64 {
    let card = &entry.card;
    tutor_face_score(
        card,
        available_mana,
        intent,
        materially_mana_constrained(ctx),
    )
}

fn fixed_pt_value(value: &Option<engine::types::ability::PtValue>) -> i32 {
    match value {
        Some(engine::types::ability::PtValue::Fixed(value)) => *value,
        _ => 0,
    }
}

fn keyword_score(keywords: &[Keyword]) -> f64 {
    keywords
        .iter()
        .map(|keyword| match keyword {
            Keyword::Flying
            | Keyword::Trample
            | Keyword::Menace
            | Keyword::Lifelink
            | Keyword::Haste
            | Keyword::DoubleStrike => 0.05,
            _ => 0.0,
        })
        .sum::<f64>()
        .min(0.15)
}

fn materially_mana_constrained(ctx: &PolicyContext<'_>) -> bool {
    materially_mana_constrained_state(ctx.state, ctx.ai_player)
}

fn is_stabilizer(card: &engine::types::card::CardFace) -> bool {
    card.card_type.core_types.contains(&CoreType::Creature)
        && (fixed_pt_value(&card.toughness) >= 4
            || card.abilities.iter().any(|ability| {
                matches!(
                    *ability.effect,
                    engine::types::ability::Effect::Destroy { .. }
                        | engine::types::ability::Effect::DealDamage { .. }
                        | engine::types::ability::Effect::Draw { .. }
                )
            }))
}

fn is_push_card(card: &engine::types::card::CardFace) -> bool {
    (card.card_type.core_types.contains(&CoreType::Creature)
        && (fixed_pt_value(&card.power) >= 4
            || card.keywords.iter().any(|keyword| {
                matches!(keyword, Keyword::Flying | Keyword::Haste | Keyword::Trample)
            })))
        || card.abilities.iter().any(|ability| {
            matches!(
                *ability.effect,
                engine::types::ability::Effect::DealDamage { .. }
                    | engine::types::ability::Effect::Destroy { .. }
            )
        })
}

fn tutor_object_score(
    object: &GameObject,
    available_mana: u32,
    intent: StrategicIntent,
    mana_constrained: bool,
) -> f64 {
    let mana_value = object.mana_cost.mana_value();
    let castability = castability_score(mana_value, available_mana);
    let type_value = type_value_for_object(object, mana_constrained);
    let text_value = object
        .abilities
        .iter()
        .map(effect_text_value)
        .fold(0.0, f64::max);
    let intent_bonus = intent_bonus_for_object(object, intent, text_value);

    (castability + type_value + text_value + intent_bonus).min(0.8)
}

fn tutor_face_score(
    card: &engine::types::card::CardFace,
    available_mana: u32,
    intent: StrategicIntent,
    mana_constrained: bool,
) -> f64 {
    let mana_value = card.mana_cost.mana_value();
    let castability = castability_score(mana_value, available_mana);
    let type_value = type_value_for_face(card, mana_constrained);
    let text_value = card
        .abilities
        .iter()
        .map(effect_text_value)
        .fold(0.0, f64::max);
    let intent_bonus = intent_bonus_for_face(card, intent, text_value);

    (castability + type_value + text_value + intent_bonus).min(0.8)
}

fn castability_score(mana_value: u32, available_mana: u32) -> f64 {
    if mana_value <= available_mana {
        0.16
    } else if mana_value <= available_mana + 2 {
        0.09
    } else {
        0.03
    }
}

fn type_value_for_object(object: &GameObject, mana_constrained: bool) -> f64 {
    if object.card_types.core_types.contains(&CoreType::Creature) {
        let power = object.power.unwrap_or(0);
        let toughness = object.toughness.unwrap_or(0);
        ((power + toughness) as f64 / 10.0).min(0.35) + keyword_score(&object.keywords)
    } else if object
        .card_types
        .core_types
        .contains(&CoreType::Planeswalker)
    {
        0.34
    } else if object.card_types.core_types.contains(&CoreType::Land) {
        if mana_constrained {
            0.28
        } else {
            0.02
        }
    } else {
        0.08
    }
}

fn type_value_for_face(card: &engine::types::card::CardFace, mana_constrained: bool) -> f64 {
    if card.card_type.core_types.contains(&CoreType::Creature) {
        let power = fixed_pt_value(&card.power);
        let toughness = fixed_pt_value(&card.toughness);
        ((power + toughness) as f64 / 10.0).min(0.35) + keyword_score(&card.keywords)
    } else if card.card_type.core_types.contains(&CoreType::Planeswalker) {
        0.34
    } else if card.card_type.core_types.contains(&CoreType::Land) {
        if mana_constrained {
            0.28
        } else {
            0.02
        }
    } else {
        0.08
    }
}

fn effect_text_value(ability: &engine::types::ability::AbilityDefinition) -> f64 {
    match &*ability.effect {
        engine::types::ability::Effect::Destroy { .. }
        | engine::types::ability::Effect::DealDamage { .. }
        | engine::types::ability::Effect::Counter { .. } => 0.22,
        engine::types::ability::Effect::Draw { .. } => 0.16,
        engine::types::ability::Effect::SearchLibrary { .. } => 0.14,
        _ => 0.0,
    }
}

fn intent_bonus_for_object(object: &GameObject, intent: StrategicIntent, text_value: f64) -> f64 {
    match intent {
        StrategicIntent::Stabilize if is_stabilizer_object(object) => 0.16,
        StrategicIntent::PushLethal if is_push_object(object) => 0.16,
        StrategicIntent::Develop => 0.08,
        StrategicIntent::PreserveAdvantage if text_value > 0.15 => 0.08,
        _ => 0.0,
    }
}

fn intent_bonus_for_face(
    card: &engine::types::card::CardFace,
    intent: StrategicIntent,
    text_value: f64,
) -> f64 {
    match intent {
        StrategicIntent::Stabilize if is_stabilizer(card) => 0.16,
        StrategicIntent::PushLethal if is_push_card(card) => 0.16,
        StrategicIntent::Develop => 0.08,
        StrategicIntent::PreserveAdvantage if text_value > 0.15 => 0.08,
        _ => 0.0,
    }
}

fn materially_mana_constrained_state(state: &GameState, ai_player: PlayerId) -> bool {
    crate::zone_eval::available_mana(state, ai_player) < 4
        && state.players[ai_player.0 as usize]
            .hand
            .iter()
            .filter_map(|object_id| state.objects.get(object_id))
            .all(|object| !object.card_types.core_types.contains(&CoreType::Land))
}

fn is_stabilizer_object(object: &GameObject) -> bool {
    object.card_types.core_types.contains(&CoreType::Creature)
        && (object.toughness.unwrap_or(0) >= 4
            || object.abilities.iter().any(|ability| {
                matches!(
                    *ability.effect,
                    engine::types::ability::Effect::Destroy { .. }
                        | engine::types::ability::Effect::DealDamage { .. }
                        | engine::types::ability::Effect::Draw { .. }
                )
            }))
}

fn is_push_object(object: &GameObject) -> bool {
    (object.card_types.core_types.contains(&CoreType::Creature)
        && (object.power.unwrap_or(0) >= 4
            || object.keywords.iter().any(|keyword| {
                matches!(keyword, Keyword::Flying | Keyword::Haste | Keyword::Trample)
            })))
        || object.abilities.iter().any(|ability| {
            matches!(
                *ability.effect,
                engine::types::ability::Effect::DealDamage { .. }
                    | engine::types::ability::Effect::Destroy { .. }
            )
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::config::AiConfig;
    use engine::ai_support::{ActionMetadata, AiDecisionContext, CandidateAction, TacticalClass};
    use engine::game::zones::create_object;
    use engine::types::ability::{
        AbilityDefinition, AbilityKind, Effect, PtValue, QuantityExpr, TargetFilter,
    };
    use engine::types::card::CardFace;
    use engine::types::card_type::CardType;
    use engine::types::game_state::{GameState, PlayerDeckPool, WaitingFor};
    use engine::types::identifiers::CardId;
    use engine::types::mana::ManaCost;
    use engine::types::player::PlayerId;
    use engine::types::zones::Zone;

    #[test]
    fn scores_tutor_when_remaining_deck_has_strong_follow_up() {
        let mut state = GameState::new_two_player(42);
        state.phase = engine::types::phase::Phase::PreCombatMain;
        state.active_player = PlayerId(0);
        state.waiting_for = WaitingFor::Priority {
            player: PlayerId(0),
        };
        state.deck_pools.push(PlayerDeckPool {
            player: PlayerId(0),
            current_main: std::sync::Arc::new(vec![engine::game::deck_loading::DeckEntry {
                card: CardFace {
                    name: "Deck Titan".to_string(),
                    mana_cost: ManaCost::Cost {
                        shards: Vec::new(),
                        generic: 4,
                    },
                    card_type: CardType {
                        supertypes: Vec::new(),
                        core_types: vec![CoreType::Creature],
                        subtypes: Vec::new(),
                    },
                    power: Some(PtValue::Fixed(6)),
                    toughness: Some(PtValue::Fixed(6)),
                    ..Default::default()
                },
                count: 1,
            }]),
            ..Default::default()
        });
        for index in 0..4 {
            let land = create_object(
                &mut state,
                CardId(100 + index),
                PlayerId(0),
                format!("Swamp {index}"),
                Zone::Battlefield,
            );
            state
                .objects
                .get_mut(&land)
                .unwrap()
                .card_types
                .core_types
                .push(CoreType::Land);
        }

        let tutor = create_object(
            &mut state,
            CardId(10),
            PlayerId(0),
            "Tutor".to_string(),
            Zone::Hand,
        );
        Arc::make_mut(&mut state.objects.get_mut(&tutor).unwrap().abilities).push(
            AbilityDefinition::new(
                AbilityKind::Spell,
                Effect::SearchLibrary {
                    filter: TargetFilter::Any,
                    count: QuantityExpr::Fixed { value: 1 },
                    reveal: false,
                    target_player: None,
                    selection_constraint: engine::types::ability::SearchSelectionConstraint::None,
                    split: None,
                    source_zones: vec![engine::types::zones::Zone::Library],
                },
            ),
        );

        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id: tutor,
                card_id: CardId(10),
                targets: Vec::new(),

                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(PlayerId(0)), TacticalClass::Spell),
        };
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority {
                player: PlayerId(0),
            },
            candidates: vec![candidate.clone()],
        };
        let config = AiConfig::default();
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

        assert!(
            TutorPolicy.score(&ctx) > 0.5,
            "expected tutor to score positively with a strong remaining deck"
        );
    }

    #[test]
    fn search_choice_prefers_strongest_single_target() {
        let mut state = GameState::new_two_player(42);

        let titan = create_object(
            &mut state,
            CardId(11),
            PlayerId(0),
            "Titan".to_string(),
            Zone::Library,
        );
        {
            let titan_obj = state.objects.get_mut(&titan).unwrap();
            titan_obj.card_types.core_types.push(CoreType::Creature);
            titan_obj.power = Some(6);
            titan_obj.toughness = Some(6);
            titan_obj.keywords.push(Keyword::Flying);
        }

        let land = create_object(
            &mut state,
            CardId(12),
            PlayerId(0),
            "Swamp".to_string(),
            Zone::Library,
        );
        state
            .objects
            .get_mut(&land)
            .unwrap()
            .card_types
            .core_types
            .push(CoreType::Land);

        // Single-card selections are what the enumerator issues for a count-1
        // search, so score them the same way the AI ranks them.
        let titan_score =
            score_search_choice_selection(&state, PlayerId(0), &[titan], &HashMap::new());
        let land_score =
            score_search_choice_selection(&state, PlayerId(0), &[land], &HashMap::new());

        assert!(titan_score > land_score);

        // The score must be a function of the SET, not of the order the engine
        // happened to enumerate the ids in. The enumerator emits combinations in
        // pool order and the candidate list is then sorted by `ObjectId`, so a
        // position-indexed decay would rank two identical selections
        // differently purely on object id — and would discount the STRONG card
        // whenever it sorted second.
        let strong_first =
            score_search_choice_selection(&state, PlayerId(0), &[titan, land], &HashMap::new());
        let weak_first =
            score_search_choice_selection(&state, PlayerId(0), &[land, titan], &HashMap::new());
        assert_eq!(
            strong_first, weak_first,
            "selection score must not depend on the order the ids arrived in"
        );
        // Pins WHICH card takes the decay: the weakest one. Without this an
        // order-independent but wrongly-ranked implementation (ascending sort)
        // would satisfy the equality above.
        assert_eq!(
            strong_first,
            titan_score + 0.88 * land_score,
            "the decay must fall on the weaker card, at full value for the best"
        );
    }

    #[test]
    fn search_choice_combination_applies_redundancy_discount() {
        let mut state = GameState::new_two_player(42);

        let first = create_object(
            &mut state,
            CardId(21),
            PlayerId(0),
            "Titan".to_string(),
            Zone::Library,
        );
        let second = create_object(
            &mut state,
            CardId(22),
            PlayerId(0),
            "Titan".to_string(),
            Zone::Library,
        );
        let removal = create_object(
            &mut state,
            CardId(23),
            PlayerId(0),
            "Answer".to_string(),
            Zone::Library,
        );
        for object_id in [first, second] {
            let object = state.objects.get_mut(&object_id).unwrap();
            object.card_types.core_types.push(CoreType::Creature);
            object.power = Some(6);
            object.toughness = Some(6);
        }
        Arc::make_mut(&mut state.objects.get_mut(&removal).unwrap().abilities).push(
            AbilityDefinition::new(
                AbilityKind::Spell,
                Effect::Destroy {
                    target: TargetFilter::Any,
                    cant_regenerate: false,
                },
            ),
        );

        let duplicate_score =
            score_search_choice_selection(&state, PlayerId(0), &[first, second], &HashMap::new());
        let mixed_score =
            score_search_choice_selection(&state, PlayerId(0), &[first, removal], &HashMap::new());

        assert!(mixed_score > duplicate_score);
    }

    /// Tutor target inference: when Heliod is on the AI's battlefield,
    /// Walking Ballista in the library must outscore an otherwise-stronger
    /// generic creature because grabbing it completes the registered
    /// Heliod+Ballista combo line.
    #[test]
    fn search_choice_prefers_combo_piece_over_generic_threat() {
        let mut state = GameState::new_two_player(42);

        // Heliod, Sun-Crowned on the AI's battlefield → near-reachable line.
        let heliod = create_object(
            &mut state,
            CardId(100),
            PlayerId(0),
            "Heliod, Sun-Crowned".to_string(),
            Zone::Battlefield,
        );
        state
            .objects
            .get_mut(&heliod)
            .unwrap()
            .card_types
            .core_types
            .push(CoreType::Creature);

        // The library candidates: a generic flying 6/6 (high tutor score) and
        // Walking Ballista (the missing combo piece, a 0/0 by default).
        let titan = create_object(
            &mut state,
            CardId(200),
            PlayerId(0),
            "Titan".to_string(),
            Zone::Library,
        );
        {
            let obj = state.objects.get_mut(&titan).unwrap();
            obj.card_types.core_types.push(CoreType::Creature);
            obj.power = Some(6);
            obj.toughness = Some(6);
            obj.keywords.push(Keyword::Flying);
        }
        let ballista = create_object(
            &mut state,
            CardId(201),
            PlayerId(0),
            "Walking Ballista".to_string(),
            Zone::Library,
        );
        state
            .objects
            .get_mut(&ballista)
            .unwrap()
            .card_types
            .core_types
            .push(CoreType::Creature);

        let titan_score =
            score_search_choice_selection(&state, PlayerId(0), &[titan], &HashMap::new());
        let ballista_score =
            score_search_choice_selection(&state, PlayerId(0), &[ballista], &HashMap::new());

        assert!(
            ballista_score > titan_score,
            "expected combo-piece bonus to outscore generic threat; ballista={ballista_score}, titan={titan_score}"
        );
    }

    /// A seat that has rehearsed a combo and won with it looks for the card it
    /// is missing: a search takes that card over a stronger one. A combo not
    /// rehearsed, or rehearsed and not won, changes nothing.
    #[test]
    fn a_search_takes_the_card_a_rehearsed_combo_is_missing() {
        use crate::combo::plan::PursuitView;
        use crate::combo::{CatalogCombo, Rehearsal};
        use crate::session::AiSession;

        let mut state = GameState::new_two_player(42);
        create_object(
            &mut state,
            CardId(300),
            PlayerId(0),
            "Engine Piece".to_string(),
            Zone::Battlefield,
        );
        let titan = create_object(
            &mut state,
            CardId(301),
            PlayerId(0),
            "Titan".to_string(),
            Zone::Library,
        );
        {
            let obj = state.objects.get_mut(&titan).unwrap();
            obj.card_types.core_types.push(CoreType::Creature);
            obj.power = Some(6);
            obj.toughness = Some(6);
            obj.keywords.push(Keyword::Flying);
        }
        let piece = create_object(
            &mut state,
            CardId(302),
            PlayerId(0),
            "Last Piece".to_string(),
            Zone::Library,
        );
        create_object(
            &mut state,
            CardId(303),
            PlayerId(0),
            "Sink".to_string(),
            Zone::Library,
        );
        crate::test_support::register_deck_lists(&mut state, None);
        let combo = CatalogCombo {
            id: "c".to_string(),
            cards: vec!["Engine Piece".to_string(), "Last Piece".to_string()],
        };
        let known = |outcome: Rehearsal| {
            AiSession::from_game(&state)
                .with_combos(PlayerId(0), vec![combo.clone()])
                .with_rehearsals(PlayerId(0), [("c".to_string(), outcome)])
        };

        let unrehearsed =
            AiSession::from_game(&state).with_combos(PlayerId(0), vec![combo.clone()]);
        let wanted_cards =
            |session: &AiSession| PursuitView::of(session, PlayerId(0)).wanted(&state, PlayerId(0));
        assert!(wanted_cards(&unrehearsed).is_empty());
        assert!(wanted_cards(&known(Rehearsal::NoWin)).is_empty());

        let wanted = wanted_cards(&known(Rehearsal::Wins {
            with: Vec::new(),
            cast: Vec::new(),
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        }));
        assert_eq!(wanted.get("last piece"), Some(&1.0));
        assert_eq!(wanted.len(), 1);
        // A payoff the rehearsal needed is looked for too, and two cards short
        // each counts half.
        let with_payoff = wanted_cards(&known(Rehearsal::Wins {
            cast: Vec::new(),
            with: vec!["Sink".to_string()],
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        }));
        assert_eq!(with_payoff.get("last piece"), Some(&0.5));
        assert_eq!(with_payoff.get("sink"), Some(&0.5));

        let nothing = HashMap::new();
        let titan_plain = score_search_choice_selection(&state, PlayerId(0), &[titan], &nothing);
        let piece_plain = score_search_choice_selection(&state, PlayerId(0), &[piece], &nothing);
        assert!(titan_plain > piece_plain);
        let titan_score = score_search_choice_selection(&state, PlayerId(0), &[titan], &wanted);
        let piece_score = score_search_choice_selection(&state, PlayerId(0), &[piece], &wanted);
        assert!(
            piece_score > titan_score,
            "piece={piece_score}, titan={titan_score}"
        );
    }

    /// With Heliod on the battlefield the static registry names Walking
    /// Ballista. A rehearsed want adds its own bonus without erasing the
    /// registry's, and a card both name takes the larger of the two.
    #[test]
    fn each_card_takes_the_larger_of_its_registry_and_rehearsed_bonus() {
        let mut state = GameState::new_two_player(42);
        let heliod = create_object(
            &mut state,
            CardId(100),
            PlayerId(0),
            "Heliod, Sun-Crowned".to_string(),
            Zone::Battlefield,
        );
        state
            .objects
            .get_mut(&heliod)
            .unwrap()
            .card_types
            .core_types
            .push(CoreType::Creature);
        let ballista = create_object(
            &mut state,
            CardId(201),
            PlayerId(0),
            "Walking Ballista".to_string(),
            Zone::Library,
        );
        let piece = create_object(
            &mut state,
            CardId(202),
            PlayerId(0),
            "Rehearsed Piece".to_string(),
            Zone::Library,
        );
        for id in [ballista, piece] {
            state
                .objects
                .get_mut(&id)
                .unwrap()
                .card_types
                .core_types
                .push(CoreType::Creature);
        }
        let nothing = HashMap::new();
        assert!(
            score_search_choice_selection(&state, PlayerId(0), &[ballista], &nothing)
                > score_search_choice_selection(&state, PlayerId(0), &[piece], &nothing),
            "reach guard: without a rehearsal the registry's piece wins"
        );
        let score = |card: ObjectId, wanted: &HashMap<String, f64>| {
            score_search_choice_selection(&state, PlayerId(0), &[card], wanted)
        };
        let wanted = HashMap::from([("rehearsed piece".to_string(), 1.0)]);
        assert!(score(piece, &wanted) > score(piece, &nothing));
        assert_eq!(
            score(ballista, &wanted),
            score(ballista, &nothing),
            "the registry's bonus stands beside a rehearsed want"
        );
        let half = HashMap::from([("walking ballista".to_string(), 0.5)]);
        assert_eq!(
            score(ballista, &half),
            score(ballista, &nothing),
            "the larger bonus, not the sum and not the rehearsed half"
        );
    }

    /// Two rehearsed combos share a card and each is missing two: the shared
    /// card is wanted more than either combo's own other half, and a search
    /// takes it.
    #[test]
    fn a_card_two_live_combos_share_is_wanted_most() {
        use crate::combo::plan::PursuitView;
        use crate::combo::{CatalogCombo, Rehearsal};
        use crate::session::AiSession;

        let mut state = GameState::new_two_player(42);
        let [shared, first, second] = [
            (CardId(400), "Shared Piece"),
            (CardId(401), "First Piece"),
            (CardId(402), "Second Piece"),
        ]
        .map(|(card_id, name)| {
            create_object(
                &mut state,
                card_id,
                PlayerId(0),
                name.to_string(),
                Zone::Library,
            )
        });
        crate::test_support::register_deck_lists(&mut state, None);
        let combo = |id: &str, other: &str| CatalogCombo {
            id: id.to_string(),
            cards: vec!["Shared Piece".to_string(), other.to_string()],
        };
        let wins = || Rehearsal::Wins {
            with: Vec::new(),
            cast: Vec::new(),
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        };
        let session = AiSession::from_game(&state)
            .with_combos(
                PlayerId(0),
                vec![combo("a", "First Piece"), combo("b", "Second Piece")],
            )
            .with_rehearsals(
                PlayerId(0),
                [("a".to_string(), wins()), ("b".to_string(), wins())],
            );
        let wanted = PursuitView::of(&session, PlayerId(0)).wanted(&state, PlayerId(0));
        assert_eq!(wanted.get("first piece"), Some(&0.5));
        assert_eq!(wanted.get("second piece"), Some(&0.5));
        assert!(wanted["shared piece"] > 0.5, "{wanted:?}");
        assert!(wanted["shared piece"] < 1.0, "still below a last piece");

        let shared_score = score_search_choice_selection(&state, PlayerId(0), &[shared], &wanted);
        for other in [first, second] {
            assert!(
                shared_score
                    > score_search_choice_selection(&state, PlayerId(0), &[other], &wanted)
            );
        }
    }

    /// A combo whose payoff is also one of its own pieces is still one combo
    /// missing that card: it is the last piece, not a half shared by two.
    #[test]
    fn a_card_a_combo_names_twice_is_counted_once() {
        use crate::combo::plan::PursuitView;
        use crate::combo::{CatalogCombo, Rehearsal};
        use crate::session::AiSession;

        let mut state = GameState::new_two_player(42);
        create_object(
            &mut state,
            CardId(410),
            PlayerId(0),
            "Engine Piece".to_string(),
            Zone::Battlefield,
        );
        // Two copies: `Reach::missing` lists the doubled name twice and asks
        // the library for both.
        for card_id in [CardId(411), CardId(412)] {
            create_object(
                &mut state,
                card_id,
                PlayerId(0),
                "Last Piece".to_string(),
                Zone::Library,
            );
        }
        crate::test_support::register_deck_lists(&mut state, None);
        let session = AiSession::from_game(&state)
            .with_combos(
                PlayerId(0),
                vec![CatalogCombo {
                    id: "c".to_string(),
                    cards: vec!["Engine Piece".to_string(), "Last Piece".to_string()],
                }],
            )
            .with_rehearsals(
                PlayerId(0),
                [(
                    "c".to_string(),
                    Rehearsal::Wins {
                        with: vec!["Last Piece".to_string()],
                        cast: Vec::new(),
                        setup: Vec::new(),
                        makes: Vec::new(),
                        finish: Vec::new(),
                    },
                )],
            );
        let wanted = PursuitView::of(&session, PlayerId(0)).wanted(&state, PlayerId(0));
        assert_eq!(wanted.get("last piece"), Some(&1.0), "{wanted:?}");
    }

    /// Vampiric Tutor's shape, parsed from its Oracle text, in the AI's hand at
    /// `phase` of `active`'s turn, with two Swamps and optionally a cantrip.
    fn top_tutor_board(
        phase: engine::types::phase::Phase,
        active: PlayerId,
        cantrip: bool,
    ) -> (GameState, ObjectId) {
        top_tutor_board_with(phase, active, cantrip, |_| {})
    }

    /// [`top_tutor_board`] with `stage` adding more to the scenario.
    fn top_tutor_board_with(
        phase: engine::types::phase::Phase,
        active: PlayerId,
        cantrip: bool,
        stage: impl FnOnce(&mut engine::game::scenario::GameScenario),
    ) -> (GameState, ObjectId) {
        top_tutor_board_in(
            engine::game::scenario::GameScenario::new(),
            phase,
            active,
            cantrip,
            stage,
        )
    }

    /// [`top_tutor_board_with`] in `scenario`'s game.
    fn top_tutor_board_in(
        mut scenario: engine::game::scenario::GameScenario,
        phase: engine::types::phase::Phase,
        active: PlayerId,
        cantrip: bool,
        stage: impl FnOnce(&mut engine::game::scenario::GameScenario),
    ) -> (GameState, ObjectId) {
        use engine::game::scenario::P0;
        use engine::types::mana::{ManaColor, ManaCostShard};

        scenario.at_phase(phase);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_basic_land(P0, ManaColor::Black);
        let tutor = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Top Tutor",
                true,
                "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Black],
                generic: 0,
            })
            .id();
        if cantrip {
            scenario
                .add_spell_to_hand_from_oracle(P0, "Cantrip", true, "Draw a card.")
                .with_mana_cost(ManaCost::Cost {
                    shards: Vec::new(),
                    generic: 1,
                });
        }
        stage(&mut scenario);
        let mut state = scenario.build().state().clone();
        state.active_player = active;
        state.priority_player = P0;
        (state, tutor)
    }

    /// Whether `tutor`'s instructions, read within the walk's cap, put the
    /// card it finds on top of the library.
    fn puts_card_on_top(state: &GameState, tutor: ObjectId) -> bool {
        in_tutor_context(state, tutor, |ctx| {
            spell_instructions_within(ctx, &state.objects[&tutor])
                .is_some_and(|instructions| search_puts_card_on_top(&instructions))
        })
    }

    fn tutor_verdict_kind(state: &GameState, tutor: ObjectId) -> &'static str {
        match tutor_verdict(state, tutor) {
            PolicyVerdict::Score { reason, .. } | PolicyVerdict::Reject { reason } => reason.kind,
        }
    }

    fn tutor_verdict(state: &GameState, tutor: ObjectId) -> PolicyVerdict {
        in_tutor_context(state, tutor, |ctx| TutorPolicy.verdict(ctx))
    }

    /// `read` of the AI's offer to cast `tutor` on `state`.
    fn in_tutor_context<R>(
        state: &GameState,
        tutor: ObjectId,
        read: impl FnOnce(&PolicyContext<'_>) -> R,
    ) -> R {
        in_tutor_context_by(state, tutor, engine::util::Deadline::none(), read)
    }

    /// [`in_tutor_context`] with the verdict's deadline.
    fn in_tutor_context_by<R>(
        state: &GameState,
        tutor: ObjectId,
        deadline: engine::util::Deadline,
        read: impl FnOnce(&PolicyContext<'_>) -> R,
    ) -> R {
        let candidate = CandidateAction {
            action: GameAction::CastSpell {
                object_id: tutor,
                card_id: state.objects[&tutor].card_id,
                targets: Vec::new(),
                payment_mode: CastPaymentMode::Auto,
            },
            metadata: ActionMetadata::for_actor(Some(PlayerId(0)), TacticalClass::Spell),
        };
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority {
                player: PlayerId(0),
            },
            candidates: Vec::new(),
        };
        let config = AiConfig::default();
        let mut context = crate::context::AiContext::empty(&config.weights);
        context.deadline = deadline;
        read(&PolicyContext {
            state,
            decision: &decision,
            candidate: &candidate,
            ai_player: PlayerId(0),
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        })
    }

    /// The own-turn hold is a rejection, so no credit another policy gives a
    /// tutor that finds a wanted card outweighs it. Where the found card can
    /// still be drawn this turn (a cantrip beside it), or at an opponent's end
    /// step, the tutor is scored as before.
    #[test]
    fn an_own_turn_top_of_library_tutor_whose_card_cannot_be_drawn_is_held_outright() {
        use engine::types::phase::Phase;

        let (state, tutor) = top_tutor_board(Phase::PreCombatMain, PlayerId(0), false);
        assert!(matches!(
            tutor_verdict(&state, tutor),
            PolicyVerdict::Reject { .. }
        ));
        let (state, tutor) = top_tutor_board(Phase::PreCombatMain, PlayerId(0), true);
        assert!(matches!(
            tutor_verdict(&state, tutor),
            PolicyVerdict::Score { .. }
        ));
        let (state, tutor) = top_tutor_board(Phase::End, PlayerId(1), false);
        assert!(matches!(
            tutor_verdict(&state, tutor),
            PolicyVerdict::Score { .. }
        ));
    }

    /// CR 101.2 + CR 601.3: an opponent's permanent that lets the AI cast
    /// only at sorcery speed or only during its own turn keeps the tutor from
    /// being cast at the end of the turn before the AI's, so it is not held.
    #[test]
    fn a_tutor_the_ai_could_not_cast_at_the_end_of_the_turn_is_not_held() {
        use engine::game::scenario::P1;
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::phase::Phase;

        let db = crate::test_support::shared_integration_card_db();
        for restriction in [
            "Teferi, Time Raveler",
            "Dosan the Falling Leaf",
            "City of Solitude",
        ] {
            let (state, tutor) =
                top_tutor_board_with(Phase::PreCombatMain, PlayerId(0), false, |scenario| {
                    scenario.add_real_card(P1, restriction, Zone::Battlefield, db);
                });
            assert!(
                matches!(tutor_verdict(&state, tutor), PolicyVerdict::Score { .. }),
                "{restriction}"
            );
        }
    }

    const DISCARD_AT_END: &str = "At the beginning of your end step, discard your hand.";

    /// CR 603.2b + CR 701.9a: a trigger at the beginning of the end step that
    /// discards the AI's hand would take the held tutor before it could be
    /// cast, so the tutor is not held: neither while the trigger waits on the
    /// battlefield nor once it is on the stack. One that gains life is no
    /// such risk.
    #[test]
    fn a_tutor_the_hand_may_lose_before_the_next_turn_is_not_held() {
        use engine::game::ability_utils::build_resolved_from_def;
        use engine::game::scenario::P0;
        use engine::types::game_state::{StackEntry, StackEntryKind};
        use engine::types::phase::Phase;

        let with_trigger = |phase: Phase, text: &'static str| {
            let mut skullcap = None;
            let (state, tutor) = top_tutor_board_with(phase, PlayerId(0), false, |scenario| {
                skullcap = Some(scenario.add_artifact_from_oracle(P0, "Skullcap", text).id());
            });
            (state, tutor, skullcap.expect("staged"))
        };

        let (state, tutor, _) = with_trigger(Phase::PreCombatMain, DISCARD_AT_END);
        assert!(matches!(
            tutor_verdict(&state, tutor),
            PolicyVerdict::Score { .. }
        ));
        let (state, tutor, _) = with_trigger(
            Phase::PreCombatMain,
            "At the beginning of your end step, you gain 1 life.",
        );
        assert!(
            matches!(tutor_verdict(&state, tutor), PolicyVerdict::Reject { .. }),
            "reach guard: a step trigger that keeps the hand changes nothing"
        );

        let (mut state, tutor, skullcap) = with_trigger(Phase::End, DISCARD_AT_END);
        let discard = state.objects[&skullcap].trigger_definitions[0]
            .definition
            .execute
            .as_deref()
            .cloned()
            .expect("the trigger has an effect");
        state.battlefield.retain(|id| *id != skullcap);
        let entry = ObjectId(state.next_object_id);
        state.next_object_id += 1;
        state.stack.push_back(StackEntry {
            id: entry,
            source_id: skullcap,
            controller: P0,
            kind: StackEntryKind::TriggeredAbility {
                source_id: skullcap,
                ability: Box::new(build_resolved_from_def(&discard, skullcap, P0)),
                condition: None,
                trigger_event: None,
                description: None,
                source_name: "Skullcap".to_string(),
                subject_match_count: None,
                damage_total: None,
                die_result: None,
                provenance: None,
            },
        });
        assert!(matches!(
            tutor_verdict(&state, tutor),
            PolicyVerdict::Score { .. }
        ));
    }

    /// `ability`, controlled by `controller` from `source`, as a delayed
    /// trigger at the next end step, which comes before the window the hold
    /// waits for.
    fn push_delayed_at_next_end_step(
        state: &mut GameState,
        source: ObjectId,
        controller: PlayerId,
        ability: ResolvedAbility,
    ) {
        use engine::types::ability::DelayedTriggerCondition;
        use engine::types::phase::Phase;

        state.delayed_triggers.push(DelayedTrigger::new(
            DelayedTriggerCondition::AtNextPhase { phase: Phase::End },
            Box::new(ability),
            controller,
            source,
            true,
        ));
    }

    /// `effect` resolved as an ability `controller` controls from the first
    /// permanent on the battlefield, aimed at `targets`.
    fn resolved(
        state: &GameState,
        effect: Effect,
        controller: PlayerId,
        targets: Vec<TargetRef>,
    ) -> (ObjectId, ResolvedAbility) {
        let source = state.battlefield[0];
        let mut ability = engine::game::ability_utils::build_resolved_from_def(
            &AbilityDefinition::new(AbilityKind::Spell, effect),
            source,
            controller,
        );
        ability.targets = targets;
        (source, ability)
    }

    /// CR 400.1 + CR 406.1: an opponent's delayed trigger before the window
    /// that exiles the cards in a targeted player's hand takes the held tutor
    /// when it targets the AI, whether it names the hand as the origin of the
    /// move or among the zones its filter reads (exiling from that player's
    /// hand and graveyard alike); aimed at the opponent's own hand, it does
    /// not.
    #[test]
    fn an_exile_from_the_ais_hand_before_the_window_is_not_held_through() {
        use engine::game::scenario::{P0, P1};
        use engine::types::phase::Phase;

        let verdict = |origin: Option<&str>, filter_zones: &[&str], target: PlayerId| {
            let (mut state, tutor) = top_tutor_board(Phase::PreCombatMain, P0, false);
            let properties: Vec<serde_json::Value> = if filter_zones.is_empty() {
                Vec::new()
            } else {
                vec![serde_json::json!({"type": "InAnyZone", "zones": filter_zones})]
            };
            let exile = effect(serde_json::json!({
                "type": "ChangeZoneAll",
                "origin": origin,
                "destination": "Exile",
                "target": {
                    "type": "Typed",
                    "type_filters": [],
                    "controller": "TargetPlayer",
                    "properties": properties,
                },
            }));
            let (source, ability) = resolved(&state, exile, P1, vec![TargetRef::Player(target)]);
            push_delayed_at_next_end_step(&mut state, source, P1, ability);
            tutor_verdict(&state, tutor)
        };
        for (origin, zones) in [(Some("Hand"), &[][..]), (None, &["Hand", "Graveyard"][..])] {
            assert!(
                matches!(verdict(origin, zones, P0), PolicyVerdict::Score { .. }),
                "{origin:?} {zones:?}"
            );
            assert!(
                matches!(verdict(origin, zones, P1), PolicyVerdict::Reject { .. }),
                "{origin:?} {zones:?}: the opponent's hand"
            );
        }
    }

    /// CR 103.1: four players with the turn order reversed take their turns
    /// P0, P3, P2, P1, so the turn before the AI's next is P1's, and P1's
    /// Grand Abolisher ("During your turn, your opponents can't cast
    /// spells...") keeps the tutor from being cast then: it is not held. In
    /// the usual order that turn is P3's, and the tutor is held.
    #[test]
    fn reversed_turn_order_reads_the_turn_before_the_ais_next_one() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::phase::{Phase, TurnDirection};

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |direction: TurnDirection| {
            let (mut state, tutor) = top_tutor_board_in(
                GameScenario::new_n_player(4, 7),
                Phase::PreCombatMain,
                P0,
                false,
                |scenario| {
                    scenario.add_real_card(PlayerId(1), "Grand Abolisher", Zone::Battlefield, db);
                },
            );
            state.turn_direction = direction;
            tutor_verdict(&state, tutor)
        };
        assert!(matches!(
            verdict(TurnDirection::Normal),
            PolicyVerdict::Reject { .. }
        ));
        assert!(matches!(
            verdict(TurnDirection::Reversed),
            PolicyVerdict::Score { .. }
        ));
    }

    /// CR 109.5 + CR 603.2b: a step trigger that discards its controller's
    /// hand takes the AI's only when the AI controls it, so the opponent's
    /// leaves the tutor held; and a delayed discard before the window aimed
    /// at the opponent leaves it held, where one aimed at the AI does not.
    #[test]
    fn a_hand_loss_that_is_not_the_ais_leaves_the_tutor_held() {
        use engine::game::scenario::{P0, P1};
        use engine::types::phase::Phase;

        let (state, tutor) = top_tutor_board_with(Phase::PreCombatMain, P0, false, |scenario| {
            scenario.add_artifact_from_oracle(P1, "Skullcap", DISCARD_AT_END);
        });
        assert!(matches!(
            tutor_verdict(&state, tutor),
            PolicyVerdict::Reject { .. }
        ));

        let discard_at = |target: PlayerId| {
            let (mut state, tutor) = top_tutor_board(Phase::PreCombatMain, P0, false);
            let discard = effect(serde_json::json!({
                "type": "Discard",
                "count": {"type": "Fixed", "value": 2},
                "target": {"type": "Player"},
                "random": true,
            }));
            let (source, ability) = resolved(&state, discard, P0, vec![TargetRef::Player(target)]);
            push_delayed_at_next_end_step(&mut state, source, P0, ability);
            tutor_verdict(&state, tutor)
        };
        assert!(matches!(discard_at(P1), PolicyVerdict::Reject { .. }));
        assert!(
            matches!(discard_at(P0), PolicyVerdict::Score { .. }),
            "reach guard: aimed at the AI"
        );
    }

    /// CR 603.7a: a delayed trigger that discards the AI's hand at the
    /// beginning of the AI's own next upkeep comes after the end step the hold
    /// waits for, so the tutor is held; one at the beginning of the next end
    /// step comes before it, and the tutor is cast now.
    #[test]
    fn a_delayed_hand_loss_after_the_window_leaves_the_tutor_held() {
        use engine::game::scenario::P0;
        use engine::types::ability::{DelayedTriggerCondition, TurnGate};
        use engine::types::phase::Phase;

        let verdict = |condition: DelayedTriggerCondition| {
            let (mut state, tutor) = top_tutor_board(Phase::PreCombatMain, P0, false);
            let discard = effect(serde_json::json!({
                "type": "Discard",
                "count": {"type": "Fixed", "value": 7},
                "target": {"type": "Controller"},
            }));
            let (source, ability) = resolved(&state, discard, P0, Vec::new());
            state.delayed_triggers.push(DelayedTrigger::new(
                condition,
                Box::new(ability),
                P0,
                source,
                true,
            ));
            tutor_verdict(&state, tutor)
        };
        assert!(matches!(
            verdict(DelayedTriggerCondition::AtNextPhaseForPlayer {
                phase: Phase::Upkeep,
                player: P0,
                gate: TurnGate::None,
                binding: Default::default(),
            }),
            PolicyVerdict::Reject { .. }
        ));
        assert!(matches!(
            verdict(DelayedTriggerCondition::AtNextPhase { phase: Phase::End }),
            PolicyVerdict::Score { .. }
        ));
    }

    /// CR 603.7a: a delayed hand loss at the AI's end step this turn whose
    /// turn floor is this turn waits for a later turn, past the window, so
    /// the tutor is held; with no floor it comes first, and it is cast now.
    #[test]
    fn a_delayed_hand_loss_floored_past_this_turn_leaves_the_tutor_held() {
        use engine::game::scenario::P0;
        use engine::types::ability::{DelayedTriggerCondition, TurnGate};
        use engine::types::phase::Phase;

        let verdict = |floored: bool| {
            let (mut state, tutor) = top_tutor_board(Phase::PreCombatMain, P0, false);
            let gate = if floored {
                TurnGate::After(state.turn_number)
            } else {
                TurnGate::None
            };
            let discard = effect(serde_json::json!({
                "type": "Discard",
                "count": {"type": "Fixed", "value": 7},
                "target": {"type": "Controller"},
            }));
            let (source, ability) = resolved(&state, discard, P0, Vec::new());
            state.delayed_triggers.push(DelayedTrigger::new(
                DelayedTriggerCondition::AtNextPhaseForPlayer {
                    phase: Phase::End,
                    player: P0,
                    gate,
                    binding: Default::default(),
                },
                Box::new(ability),
                P0,
                source,
                true,
            ));
            tutor_verdict(&state, tutor)
        };
        assert!(matches!(verdict(true), PolicyVerdict::Reject { .. }));
        assert!(matches!(verdict(false), PolicyVerdict::Score { .. }));
    }

    /// CR 603.2b: "that player" in a step trigger is the player whose turn
    /// it is. The AI's own each-upkeep discard comes next on the opponent's
    /// turn and takes the opponent's card, so the tutor is held; an each-end
    /// step one takes the AI's card this turn, and it is cast now.
    #[test]
    fn a_step_trigger_on_the_turns_player_reads_whose_turn_it_fires_in() {
        use engine::game::scenario::P0;
        use engine::types::phase::Phase;

        let verdict = |oracle: &'static str| {
            let (state, tutor) =
                top_tutor_board_with(Phase::PreCombatMain, P0, false, |scenario| {
                    scenario.add_enchantment_from_oracle(P0, "Pit", oracle);
                });
            tutor_verdict(&state, tutor)
        };
        assert!(matches!(
            verdict(
                "At the beginning of each player's upkeep, that player discards a card at random."
            ),
            PolicyVerdict::Reject { .. }
        ));
        assert!(matches!(
            verdict(
                "At the beginning of each player's end step, that player discards a card at random."
            ),
            PolicyVerdict::Score { .. }
        ));
    }

    /// Past the scan's node limit the hand is taken to be at risk, and every
    /// delayed trigger read counts toward it, those waiting past the window
    /// too. A 450-node chain in a delayed trigger at the next end step and 100
    /// such delayed triggers each fit the limit, and the tutor is held;
    /// together they pass it, and it is cast now.
    #[test]
    fn delayed_triggers_count_toward_the_hand_scan_limit() {
        use engine::game::scenario::P0;
        use engine::types::ability::{DelayedTriggerCondition, TurnGate};
        use engine::types::phase::Phase;

        let verdict = |chain: usize, delayed: usize| {
            let (mut state, tutor) = top_tutor_board(Phase::PreCombatMain, P0, false);
            let gain = effect(serde_json::json!({
                "type": "GainLife",
                "amount": {"type": "Fixed", "value": 1},
            }));
            let (source, leaf) = resolved(&state, gain, P0, Vec::new());
            if chain > 0 {
                let mut ability = leaf.clone();
                for _ in 1..chain {
                    let mut parent = leaf.clone();
                    parent.sub_ability = Some(Box::new(ability));
                    ability = parent;
                }
                push_delayed_at_next_end_step(&mut state, source, P0, ability);
            }
            for _ in 0..delayed {
                state.delayed_triggers.push(DelayedTrigger::new(
                    DelayedTriggerCondition::AtNextPhaseForPlayer {
                        phase: Phase::Upkeep,
                        player: P0,
                        gate: TurnGate::None,
                        binding: Default::default(),
                    },
                    Box::new(leaf.clone()),
                    P0,
                    source,
                    true,
                ));
            }
            tutor_verdict(&state, tutor)
        };
        assert!(matches!(verdict(450, 0), PolicyVerdict::Reject { .. }));
        assert!(matches!(verdict(0, 100), PolicyVerdict::Reject { .. }));
        assert!(matches!(verdict(450, 100), PolicyVerdict::Score { .. }));
    }

    /// Every battlefield trigger the hand scan reads counts toward its node
    /// limit, a step trigger no turn ahead sets off too. A permanent with
    /// 100 "at the beginning of your upkeep" triggers, read in the AI's main
    /// phase, fits the limit and the tutor is held; with 612 it passes the
    /// limit, and the tutor is cast now.
    #[test]
    fn skipped_step_triggers_count_toward_the_hand_scan_limit() {
        use engine::game::scenario::P0;
        use engine::types::phase::Phase;

        let verdict = |triggers: usize| {
            let mut gains = None;
            let (mut state, tutor) =
                top_tutor_board_with(Phase::PreCombatMain, P0, false, |scenario| {
                    gains = Some(
                        scenario
                            .add_enchantment_from_oracle(
                                P0,
                                "Upkeep Gains",
                                "At the beginning of your upkeep, you gain 1 life.",
                            )
                            .id(),
                    );
                });
            let gains = gains.unwrap();
            let object = state.objects.get_mut(&gains).unwrap();
            let entry = object
                .trigger_definitions
                .iter_unchecked()
                .next()
                .unwrap()
                .clone();
            assert_eq!(
                entry.definition.phase,
                Some(Phase::Upkeep),
                "reach guard: a step trigger"
            );
            for _ in 1..triggers {
                object.trigger_definitions.push(entry.clone());
            }
            tutor_verdict(&state, tutor)
        };
        assert!(matches!(verdict(100), PolicyVerdict::Reject { .. }));
        assert!(matches!(
            verdict(MAX_HAND_LOSS_SCAN_NODES + 100),
            PolicyVerdict::Score { .. }
        ));
    }

    /// CR 603.2: Guttersnipe's cast trigger deals damage when the tutor is
    /// cast, so Mystical Tutor is cast now rather than held. Birgi's only
    /// adds mana, which pays for nothing else here, so the tutor is held as
    /// it is alone.
    #[test]
    fn a_cast_trigger_beyond_mana_releases_the_tutor_hold() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;
        use engine::types::phase::Phase;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |payoff: Option<&str>| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            if let Some(payoff) = payoff {
                scenario.add_real_card(P0, payoff, Zone::Battlefield, db);
            }
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            tutor_verdict(&state, tutor)
        };
        assert!(
            matches!(verdict(None), PolicyVerdict::Reject { .. }),
            "reach guard: held alone"
        );
        assert!(matches!(
            verdict(Some("Guttersnipe")),
            PolicyVerdict::Score { .. }
        ));
        assert!(matches!(
            verdict(Some("Birgi, God of Storytelling")),
            PolicyVerdict::Reject { .. }
        ));
    }

    /// CR 603.2 + CR 106.4: Birgi's {R} on Mystical Tutor's cast pays for
    /// Faithless Looting, which then draws the found card, and the Treasure
    /// a cast trigger makes pays for Opt, so with one Island the tutor is
    /// cast now rather than held. Birgi or the Treasure maker with no draw
    /// in hand leaves it held, as does Opt with no mana trigger, which one
    /// Island cannot pay for beside the tutor. The same holds for an
    /// activated "{1}, {T}: draw a card" beside Birgi, or alone, and for
    /// "{R}, Discard a card: Draw a card" beside Birgi with a card to
    /// discard; without Birgi there is no {R}, and with only the tutor in
    /// hand there is nothing to discard once it is cast.
    #[test]
    fn cast_trigger_mana_for_a_draw_after_releases_the_tutor_hold() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;
        use engine::types::phase::Phase;

        const TREASURE_MAKER: &str =
            "Whenever you cast an instant or sorcery spell, create a Treasure token.";
        let db = crate::test_support::shared_integration_card_db();
        let verdict = |mana_trigger: &dyn Fn(&mut GameScenario), draw: Option<&str>| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            mana_trigger(&mut scenario);
            if let Some(draw) = draw {
                scenario.add_real_card(P0, draw, Zone::Hand, db);
            }
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            tutor_verdict(&state, tutor)
        };
        let birgi = |scenario: &mut GameScenario| {
            scenario.add_real_card(P0, "Birgi, God of Storytelling", Zone::Battlefield, db);
        };
        let treasure_maker = |scenario: &mut GameScenario| {
            scenario.add_creature_from_oracle(P0, "Treasure Maker", 1, 1, TREASURE_MAKER);
        };
        assert!(matches!(
            verdict(&birgi, Some("Faithless Looting")),
            PolicyVerdict::Score { .. }
        ));
        assert!(matches!(
            verdict(&treasure_maker, Some("Opt")),
            PolicyVerdict::Score { .. }
        ));
        assert!(
            matches!(verdict(&|_| {}, Some("Opt")), PolicyVerdict::Reject { .. }),
            "reach guard: the draw is unaffordable without the trigger's mana"
        );
        let lamp = |scenario: &mut GameScenario| {
            scenario.add_enchantment_from_oracle(P0, "Lamp", "{1}, {T}: Draw a card.");
        };
        assert!(matches!(
            verdict(
                &|scenario| {
                    birgi(scenario);
                    lamp(scenario);
                },
                None
            ),
            PolicyVerdict::Score { .. }
        ));
        // Every copy made, the engine's own included, was charged first.
        let copies_for = |mana_trigger: &dyn Fn(&mut GameScenario)| {
            let charged_before = super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get);
            let made_before = engine::game::perf_counters::take_cost_snapshot().state_copies;
            let verdict = verdict(mana_trigger, None);
            let made = engine::game::perf_counters::take_cost_snapshot().state_copies - made_before;
            let charged =
                super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get) - charged_before;
            assert!(
                made <= u64::from(charged),
                "{made} copies made, {charged} charged"
            );
            (verdict, charged)
        };
        let (lamp_alone, copies) = copies_for(&lamp);
        assert!(
            matches!(lamp_alone, PolicyVerdict::Reject { .. }),
            "reach guard: the activation is unaffordable without the trigger's mana"
        );
        assert_eq!(
            copies, 16,
            "the copy after the tutor, the engine's activation read, the auto-pay probe, the turn \
             projection, and the end-step copy with the engine's read of it"
        );
        let picker = |scenario: &mut GameScenario| {
            scenario.add_creature_from_oracle(
                P0,
                "Picker",
                1,
                1,
                "{R}, Discard a card: Draw a card.",
            );
        };
        let spare = |scenario: &mut GameScenario| {
            scenario.add_creature_to_hand(P0, "Spare Card", 2, 2);
        };
        let (funded, copies) = copies_for(&|scenario| {
            birgi(scenario);
            picker(scenario);
            spare(scenario);
        });
        assert!(matches!(funded, PolicyVerdict::Score { .. }));
        assert_eq!(
            copies, 5,
            "the funded copy and the engine's activation read"
        );
        let (unfunded, copies) = copies_for(&|scenario| {
            picker(scenario);
            spare(scenario);
        });
        assert!(
            matches!(unfunded, PolicyVerdict::Reject { .. }),
            "no {{R}} without the trigger"
        );
        assert_eq!(
            copies, 15,
            "the copy after the tutor, the engine's activation read, the turn projection, and the \
             end-step copy with the engine's read of it"
        );
        let (no_discard, copies) = copies_for(&|scenario| {
            birgi(scenario);
            picker(scenario);
        });
        assert!(
            matches!(no_discard, PolicyVerdict::Reject { .. }),
            "no card to discard once the tutor has left the hand"
        );
        assert_eq!(
            copies, 15,
            "the funded copy, the engine's activation read, the turn projection, and the end-step \
             copy with the engine's read of it"
        );
        assert!(matches!(
            verdict(&birgi, None),
            PolicyVerdict::Reject { .. }
        ));
        assert!(matches!(
            verdict(&treasure_maker, None),
            PolicyVerdict::Reject { .. }
        ));
    }

    /// CR 601.2i + CR 602.5: once Mystical Tutor has been cast, an artifact's
    /// "{2}, {T}: Draw a card. Activate only if you've cast a noncreature
    /// spell this turn." can be activated, and with Birgi's {R} on the
    /// tutor's cast it can be paid for, so the tutor is cast now. Without
    /// Birgi, three lands pay for both and the tutor is cast now; an Island
    /// and one other land can't, and the tutor is held.
    #[test]
    fn a_draw_gated_on_a_spell_cast_this_turn_reads_the_tutors_cast() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;
        use engine::types::phase::Phase;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |birgi: bool, third_land: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            scenario.add_basic_land(P0, ManaColor::Black);
            if third_land {
                scenario.add_basic_land(P0, ManaColor::Green);
            }
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let gated = scenario
                .add_artifact_from_oracle(
                    P0,
                    "Gated Draw",
                    "{2}, {T}: Draw a card. Activate only if you've cast a noncreature spell this turn.",
                )
                .id();
            if birgi {
                scenario.add_real_card(P0, "Birgi, God of Storytelling", Zone::Battlefield, db);
            }
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            assert!(
                !can_activate_ability_now(&state, P0, gated, 0),
                "reach guard: no noncreature spell has been cast yet"
            );
            tutor_verdict(&state, tutor)
        };
        assert!(matches!(verdict(true, false), PolicyVerdict::Score { .. }));
        assert!(matches!(verdict(false, true), PolicyVerdict::Score { .. }));
        assert!(matches!(
            verdict(false, false),
            PolicyVerdict::Reject { .. }
        ));
    }

    /// CR 601.2b + CR 601.2h: with Birgi's {R} on Mystical Tutor's cast, or
    /// with three lands to pay for both, Tormenting Voice's additional cost
    /// of discarding a card is read once the tutor has left the hand: with no
    /// other card there the found card can't be drawn this turn and the tutor
    /// is held; with a spare card it can, and the tutor is cast now.
    #[test]
    fn a_draw_spells_discard_cost_is_read_after_the_tutor() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;
        use engine::types::phase::Phase;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |birgi: bool, spare: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            if birgi {
                scenario.add_real_card(P0, "Birgi, God of Storytelling", Zone::Battlefield, db);
            } else {
                scenario.add_basic_land(P0, ManaColor::Red);
                scenario.add_basic_land(P0, ManaColor::Red);
            }
            scenario.add_real_card(P0, "Tormenting Voice", Zone::Hand, db);
            if spare {
                scenario.add_creature_to_hand(P0, "Spare Card", 2, 2);
            }
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            tutor_verdict(&state, tutor)
        };
        for birgi in [true, false] {
            assert!(matches!(
                verdict(birgi, false),
                PolicyVerdict::Reject { .. }
            ));
            assert!(matches!(verdict(birgi, true), PolicyVerdict::Score { .. }));
        }
    }

    /// The hold's scan of the AI's castable cards copies no state it has not
    /// charged for: under an opponent's "Target player can't cast creature
    /// spells this turn." (CR 101.2), asking the engine which cards may be
    /// cast copies the state to tell whether Bonecrusher Giant's Adventure
    /// still may be (CR 601.3a), though neither of its faces draws. Faithless
    /// Looting in the graveyard draws, so the engine is asked whether it can
    /// be cast and to list its casts from there, each charged first, and the
    /// engine makes no more copies than were charged: the copy after the
    /// tutor, the castability read's sixteen (four for each of the printed
    /// cast, a retry, and the two ways to cast it from the graveyard: from
    /// there, and by flashback, CR 702.34a), and the listing's two.
    #[test]
    fn the_castable_scan_copies_only_what_the_hold_charges() {
        use engine::game::perf_counters::take_cost_snapshot;
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::{
            GameRestriction, ProhibitedActivity, RestrictionExpiry, RestrictionPlayerScope,
            TypedFilter,
        };
        use engine::types::mana::ManaColor;
        use engine::types::phase::Phase;

        let db = crate::test_support::shared_integration_card_db();
        let board = |looting: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            scenario.add_real_card(P0, "Bonecrusher Giant", Zone::Hand, db);
            if looting {
                scenario.add_real_card(P0, "Faithless Looting", Zone::Graveyard, db);
            }
            let source = scenario.add_creature(P1, "Ban Source", 1, 1).id();
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            state.restrictions.push(GameRestriction::ProhibitActivity {
                source,
                affected_players: RestrictionPlayerScope::SpecificPlayer(P0),
                expiry: RestrictionExpiry::EndOfTurn,
                activity: ProhibitedActivity::CastSpells {
                    spell_filter: Some(TargetFilter::Typed(TypedFilter::creature())),
                },
            });
            (state, tutor)
        };
        let scan = |state: &GameState, tutor: ObjectId| {
            in_tutor_context(state, tutor, |ctx| {
                let charged_before =
                    super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get);
                let made_before = take_cost_snapshot().state_copies;
                let draws = can_draw_this_turn(
                    ctx,
                    &state.objects[&tutor],
                    TutorCastMana::None,
                    &CloneBudget::new(MAX_TUTOR_STATE_CLONES),
                );
                let charged = super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get)
                    - charged_before;
                (
                    draws,
                    take_cost_snapshot().state_copies - made_before,
                    charged,
                )
            })
        };
        let (state, tutor) = board(false);
        let listing_before = take_cost_snapshot().state_copies;
        engine::game::casting::spell_objects_available_to_cast(&state, P0);
        assert!(
            take_cost_snapshot().state_copies > listing_before,
            "reach guard: the engine's listing copies the state"
        );
        assert_eq!(scan(&state, tutor), (false, 0, 0));
        assert!(matches!(
            tutor_verdict(&state, tutor),
            PolicyVerdict::Reject { .. }
        ));
        let (state, tutor) = board(true);
        let (draws, made, charged) = scan(&state, tutor);
        assert!(
            !draws,
            "reach guard: one Island can't pay for the flashback"
        );
        assert!(made > 0, "reach guard: the engine copies the state");
        assert_eq!(charged, 19);
        assert!(
            made <= u64::from(charged),
            "{made} copies made, {charged} charged"
        );
    }

    /// CR 702.180a: the engine checks a harmonize cast's payment once for
    /// each creature that may be tapped for it, copying the state four times
    /// for each. With a harmonize draw in the graveyard beside forty
    /// untapped creatures that would come to more copies than the hold has,
    /// so the engine is not asked and the card is taken to be castable; its
    /// cost still can't be paid beside the tutor, so the tutor is held. The
    /// verdict makes no more copies than it charged, within the hold's. The
    /// same holds when harmonize is printed and when an effect grants it to
    /// the card in the graveyard until end of turn (CR 613.1f), as Songcrafter
    /// Mage does.
    #[test]
    fn a_wide_harmonize_read_is_not_made_past_the_budget() {
        use engine::game::perf_counters::take_cost_snapshot;
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::{ContinuousModification, Duration, QuantityExpr};
        use engine::types::mana::{ManaColor, ManaCostShard};
        use engine::types::phase::Phase;

        let db = crate::test_support::shared_integration_card_db();
        let harmonize = Keyword::Harmonize(ManaCost::Cost {
            shards: vec![ManaCostShard::Blue],
            generic: 5,
        });
        let verdict = |creatures: usize, granted: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let mut whisper = scenario.add_spell_to_graveyard(P0, "Whisper", false);
            whisper
                .with_ability(Effect::Draw {
                    count: QuantityExpr::Fixed { value: 1 },
                    target: TargetFilter::Controller,
                })
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Blue],
                    generic: 1,
                });
            if !granted {
                whisper.with_keyword(harmonize.clone());
            }
            let whisper = whisper.id();
            for index in 0..creatures {
                scenario.add_creature(P0, &format!("Bear {index}"), 1, 1);
            }
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            if granted {
                state.add_transient_continuous_effect(
                    whisper,
                    P0,
                    Duration::UntilEndOfTurn,
                    TargetFilter::SpecificObject { id: whisper },
                    vec![ContinuousModification::AddKeyword {
                        keyword: harmonize.clone(),
                    }],
                    None,
                );
            }
            assert!(
                object_has_effective_keyword_kind(&state, whisper, KeywordKind::Harmonize),
                "reach guard: the card has harmonize"
            );
            let unbounded_before = take_cost_snapshot().state_copies;
            can_cast_object_now(&state, P0, whisper);
            let unbounded = take_cost_snapshot().state_copies - unbounded_before;
            let charged_before = super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get);
            let made_before = take_cost_snapshot().state_copies;
            let verdict = tutor_verdict(&state, tutor);
            let made = take_cost_snapshot().state_copies - made_before;
            let charged =
                super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get) - charged_before;
            (verdict, unbounded, made, charged)
        };
        for (creatures, granted) in [(1, false), (40, false), (1, true), (40, true)] {
            let (verdict, unbounded, made, charged) = verdict(creatures, granted);
            assert!(matches!(verdict, PolicyVerdict::Reject { .. }));
            assert!(
                made <= u64::from(charged),
                "{made} copies made, {charged} charged"
            );
            assert!(charged <= MAX_TUTOR_STATE_CLONES);
            if creatures == 40 {
                assert!(
                    unbounded > u64::from(MAX_TUTOR_STATE_CLONES),
                    "reach guard: the engine's read alone would copy the state {unbounded} times"
                );
                assert!(made < unbounded);
            }
        }
    }

    /// CR 514.2: High Tide's extra {U} ends with this turn, so at an
    /// opponent's end step one Island no longer pays for Mystical Tutor and
    /// Thalia, Guardian of Thraben's {1} together, and the tutor is cast now.
    /// Two Islands still pay for both, so it is held.
    #[test]
    fn an_end_of_turn_mana_effect_has_ended_by_the_tutor_window() {
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;
        use engine::types::phase::Phase;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |untapped_islands: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            for _ in 0..untapped_islands + 2 {
                scenario.add_basic_land(P0, ManaColor::Blue);
            }
            let tide = scenario.add_real_card(P0, "High Tide", Zone::Hand, db);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            scenario.add_real_card(P1, "Thalia, Guardian of Thraben", Zone::Battlefield, db);
            let mut runner = scenario.build();
            runner
                .act(GameAction::CastSpell {
                    object_id: tide,
                    card_id: runner.state().objects[&tide].card_id,
                    targets: Vec::new(),
                    payment_mode: CastPaymentMode::Auto,
                })
                .expect("reach guard: High Tide is cast");
            runner.resolve_top();
            let mut state = runner.state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            state.waiting_for = WaitingFor::Priority { player: P0 };
            let untapped = state
                .battlefield
                .iter()
                .map(|id| &state.objects[id])
                .filter(|obj| obj.controller == P0 && !obj.tapped)
                .count();
            assert_eq!(
                untapped, untapped_islands,
                "reach guard: High Tide was paid"
            );
            assert!(
                can_cast_object_now(&state, P0, tutor),
                "reach guard: High Tide's {{U}} pays for the tutor this turn"
            );
            tutor_verdict(&state, tutor)
        };
        assert!(matches!(verdict(1), PolicyVerdict::Score { .. }));
        assert!(matches!(verdict(2), PolicyVerdict::Reject { .. }));
    }

    /// CR 114.4 + CR 603.7a: an emblem's "whenever you cast a spell" damage
    /// trigger, or a delayed trigger of the AI's that deals the same damage,
    /// fires on Mystical Tutor's cast, so the tutor is cast now rather than
    /// held, as does a card in the command zone that is no emblem whose
    /// trigger is stated to function there (CR 113.6b). An emblem whose
    /// trigger only adds mana, or fires only on creature spells, and a card
    /// in the command zone that is no emblem and whose trigger functions only
    /// on the battlefield, leave it held; so does a delayed trigger that only
    /// adds mana.
    #[test]
    fn an_emblem_or_delayed_cast_trigger_releases_the_tutor_hold() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::DelayedTriggerCondition;
        use engine::types::mana::ManaColor;
        use engine::types::phase::Phase;

        #[derive(Clone, Copy)]
        enum Place {
            Emblem,
            CommandZoneCard,
            FunctioningCommandZoneCard,
            Delayed,
        }
        const DAMAGE: &str = "Whenever you cast a spell, Payoff deals 5 damage to any target.";
        let db = crate::test_support::shared_integration_card_db();
        let verdict = |oracle: &str, place: Place| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let payoff = scenario
                .add_enchantment_from_oracle(P0, "Payoff", oracle)
                .id();
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            let trigger = state.objects[&payoff]
                .trigger_definitions
                .get(0)
                .expect("reach guard: the trigger parses")
                .definition
                .clone();
            match place {
                Place::Emblem | Place::CommandZoneCard | Place::FunctioningCommandZoneCard => {
                    state.battlefield.retain(|id| *id != payoff);
                    state.command_zone.push_back(payoff);
                    let obj = state.objects.get_mut(&payoff).unwrap();
                    obj.zone = Zone::Command;
                    obj.is_emblem = matches!(place, Place::Emblem);
                    if let Place::FunctioningCommandZoneCard = place {
                        obj.trigger_definitions
                            .get_mut(0)
                            .unwrap()
                            .definition
                            .trigger_zones = vec![Zone::Command];
                    }
                }
                Place::Delayed => {
                    let execute = trigger.execute.as_deref().unwrap().clone();
                    let resolved =
                        engine::game::ability_utils::build_resolved_from_def(&execute, payoff, P0);
                    state.delayed_triggers.push(DelayedTrigger::new(
                        DelayedTriggerCondition::WheneverEvent {
                            trigger: Box::new(trigger),
                            expiry: Default::default(),
                        },
                        Box::new(resolved),
                        P0,
                        payoff,
                        false,
                    ));
                    state
                        .objects
                        .get_mut(&payoff)
                        .unwrap()
                        .trigger_definitions
                        .clear();
                }
            }
            tutor_verdict(&state, tutor)
        };
        let held = |oracle: &str, place: Place| {
            matches!(verdict(oracle, place), PolicyVerdict::Reject { .. })
        };
        assert!(matches!(
            verdict(DAMAGE, Place::Emblem),
            PolicyVerdict::Score { .. }
        ));
        assert!(matches!(
            verdict(DAMAGE, Place::Delayed),
            PolicyVerdict::Score { .. }
        ));
        assert!(held(DAMAGE, Place::CommandZoneCard));
        assert!(matches!(
            verdict(DAMAGE, Place::FunctioningCommandZoneCard),
            PolicyVerdict::Score { .. }
        ));
        assert!(held("Whenever you cast a spell, add {R}.", Place::Emblem));
        assert!(held("Whenever you cast a spell, add {R}.", Place::Delayed));
        assert!(held(
            "Whenever you cast a creature spell, Payoff deals 5 damage to any target.",
            Place::Emblem
        ));
    }

    /// The hold weighs an empty stack only. Mystical Tutor beside a Tropical
    /// Island is held with nothing on the stack, or with Memnite resolved
    /// onto the opponent's battlefield; it is cast in response to an
    /// opponent's Opposition Agent or Silence on the stack, to Karmic Guide's
    /// trigger returning Opposition Agent, and to Wasteland's ability aimed
    /// at the Tropical Island.
    #[test]
    fn anything_on_the_stack_releases_the_tutor_hold() {
        use engine::game::ability_utils::build_resolved_from_def;
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::game_state::{StackEntry, StackEntryKind};
        use engine::types::phase::Phase;

        #[derive(Clone, Copy)]
        enum Pending {
            Nothing,
            ResolvedMemnite,
            Spell(&'static str),
            ReturningTrigger,
            LandDestruction,
        }
        let db = crate::test_support::shared_integration_card_db();
        let verdict = |pending: Pending| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            let island = scenario.add_real_card(P0, "Tropical Island", Zone::Battlefield, db);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let staged = match pending {
                Pending::Nothing => None,
                Pending::ResolvedMemnite => {
                    scenario.add_real_card(P1, "Memnite", Zone::Battlefield, db);
                    None
                }
                Pending::Spell(name) => {
                    Some((scenario.add_real_card(P1, name, Zone::Hand, db), None))
                }
                Pending::ReturningTrigger => Some((
                    scenario.add_real_card(P1, "Karmic Guide", Zone::Battlefield, db),
                    Some(scenario.add_real_card(P1, "Opposition Agent", Zone::Graveyard, db)),
                )),
                Pending::LandDestruction => Some((
                    scenario.add_real_card(P1, "Wasteland", Zone::Battlefield, db),
                    Some(island),
                )),
            };
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            let entry_kind = |state: &GameState, source: ObjectId, target: Option<ObjectId>| {
                let obj = &state.objects[&source];
                let targets = target
                    .map(TargetRef::Object)
                    .into_iter()
                    .collect::<Vec<_>>();
                if let Pending::LandDestruction = pending {
                    let ability = obj
                        .abilities
                        .iter()
                        .find(|ability| ability.kind == AbilityKind::Activated)
                        .expect("reach guard: an activated ability");
                    let mut resolved = build_resolved_from_def(ability, source, P1);
                    resolved.targets = targets;
                    return StackEntryKind::ActivatedAbility {
                        source_id: source,
                        ability: Box::new(resolved),
                    };
                }
                let execute = obj
                    .trigger_definitions
                    .iter_unchecked()
                    .find_map(|entry| entry.definition.execute.as_deref())
                    .expect("reach guard: a triggered ability");
                let mut resolved = build_resolved_from_def(execute, source, P1);
                resolved.targets = targets;
                StackEntryKind::TriggeredAbility {
                    source_id: source,
                    ability: Box::new(resolved),
                    condition: None,
                    trigger_event: None,
                    description: None,
                    source_name: obj.name.clone(),
                    subject_match_count: None,
                    damage_total: None,
                    die_result: None,
                    provenance: None,
                }
            };
            if let Some((source, target)) = staged {
                let (id, kind) = if let Pending::Spell(_) = pending {
                    state.players[1].hand.retain(|id| *id != source);
                    let object = state.objects.get_mut(&source).unwrap();
                    object.zone = Zone::Stack;
                    let kind = StackEntryKind::Spell {
                        card_id: object.card_id,
                        ability: None,
                        casting_variant: Default::default(),
                        actual_mana_spent: 0,
                    };
                    (source, kind)
                } else {
                    let id = ObjectId(state.next_object_id);
                    state.next_object_id += 1;
                    (id, entry_kind(&state, source, target))
                };
                state.stack.push_back(StackEntry {
                    id,
                    source_id: source,
                    controller: P1,
                    kind,
                });
            }
            tutor_verdict(&state, tutor)
        };
        let held = |pending: Pending| matches!(verdict(pending), PolicyVerdict::Reject { .. });
        assert!(
            held(Pending::Nothing),
            "reach guard: held on an empty stack"
        );
        assert!(held(Pending::ResolvedMemnite));
        assert!(!held(Pending::Spell("Opposition Agent")));
        assert!(!held(Pending::Spell("Silence")));
        assert!(!held(Pending::ReturningTrigger));
        assert!(!held(Pending::LandDestruction));
    }

    /// CR 601.2i + CR 603.2: the tutor is the turn's first spell, so a
    /// zero-cost spell cast after it is the second and sets off a
    /// second-spell draw: the found card is drawn this turn and the tutor is
    /// cast now. Without that spell nothing draws it, and it is held.
    #[test]
    fn a_second_spell_draw_counts_the_tutor_as_the_first() {
        use engine::game::scenario::P0;
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::phase::Phase;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |follow_up: bool| {
            let (mut state, tutor) =
                top_tutor_board_with(Phase::PreCombatMain, P0, false, |scenario| {
                    scenario.add_creature_from_oracle(
                        P0,
                        "Diver",
                        1,
                        3,
                        "Whenever you cast your second spell each turn, draw a card.",
                    );
                    if follow_up {
                        scenario.add_real_card(P0, "Memnite", Zone::Hand, db);
                    }
                });
            let swamp = state
                .battlefield
                .iter()
                .copied()
                .find(|id| {
                    state.objects[id]
                        .card_types
                        .core_types
                        .contains(&CoreType::Land)
                })
                .unwrap();
            state.objects.get_mut(&swamp).unwrap().tapped = true;
            tutor_verdict(&state, tutor)
        };
        assert!(matches!(verdict(true), PolicyVerdict::Score { .. }));
        assert!(matches!(verdict(false), PolicyVerdict::Reject { .. }));
    }

    /// CR 106.4 + CR 500.5: mana in the AI's pool now has emptied by the end
    /// step the hold waits for. With both Swamps tapped and `{B}` floating,
    /// the tutor could not be paid for then, so it is cast now.
    #[test]
    fn a_tutor_only_floating_mana_pays_for_is_not_held() {
        use engine::game::scenario::P0;
        use engine::types::mana::{ManaType, ManaUnit};
        use engine::types::phase::Phase;

        let (mut state, tutor) = top_tutor_board(Phase::PreCombatMain, P0, false);
        for id in state.battlefield.clone() {
            state.objects.get_mut(&id).unwrap().tapped = true;
        }
        state.players[0]
            .mana_pool
            .add(ManaUnit::new(ManaType::Black, ObjectId(0), false, vec![]));
        assert!(matches!(
            tutor_verdict(&state, tutor),
            PolicyVerdict::Score { .. }
        ));
    }

    /// CR 601.3 + CR 611.2a: the same tutor exiled with a permission to cast it
    /// until end of turn is not held, since the permission ends before the turn
    /// the hold waits for; in hand it is held.
    #[test]
    fn a_top_of_library_tutor_cast_from_exile_until_end_of_turn_is_not_held() {
        use engine::types::ability::PlayFromExileProvenance;
        use engine::types::ability::{CardPlayMode, CastingPermission, Duration};
        use engine::types::phase::Phase;
        use engine::types::statics::CastFrequency;
        use engine::types::zones::EtbTapState;

        let (state, tutor) = top_tutor_board(Phase::PreCombatMain, PlayerId(0), false);
        assert!(matches!(
            tutor_verdict(&state, tutor),
            PolicyVerdict::Reject { .. }
        ));

        let mut state = state;
        engine::game::zones::move_to_zone(&mut state, tutor, Zone::Exile, &mut Vec::new());
        let exiled = state
            .objects
            .get_mut(&tutor)
            .expect("the tutor keeps its id");
        assert_eq!(exiled.zone, Zone::Exile, "reach guard");
        exiled
            .casting_permissions
            .push(CastingPermission::PlayFromExile {
                graveyard_replacement: None,
                provenance: PlayFromExileProvenance::Impulse,
                mode: CardPlayMode::Cast,
                duration: Duration::UntilEndOfTurn,
                granted_to: PlayerId(0),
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
        assert!(matches!(
            tutor_verdict(&state, tutor),
            PolicyVerdict::Score { .. }
        ));
    }

    /// An instant top-of-library tutor in the AI's own main phase waits; the
    /// same card at an opponent's end step, in the AI's own upkeep, or with a
    /// cantrip to draw the card now is cast.
    #[test]
    fn instant_top_of_library_tutor_waits_for_the_turn_before_its_draw() {
        use engine::types::phase::Phase;

        let (state, tutor) = top_tutor_board(Phase::PreCombatMain, PlayerId(0), false);
        assert!(puts_card_on_top(&state, tutor));
        assert_eq!(
            tutor_verdict_kind(&state, tutor),
            "tutor_hold_for_next_draw"
        );

        let (state, tutor) = top_tutor_board(Phase::End, PlayerId(1), false);
        assert_eq!(tutor_verdict_kind(&state, tutor), "tutor_score");

        let (state, tutor) = top_tutor_board(Phase::Upkeep, PlayerId(0), false);
        assert_eq!(tutor_verdict_kind(&state, tutor), "tutor_score");

        let (state, tutor) = top_tutor_board(Phase::PreCombatMain, PlayerId(0), true);
        assert_eq!(tutor_verdict_kind(&state, tutor), "tutor_score");
    }

    /// CR 601.2f: a {2}{U} draw sorcery beside the tutor on a Swamp and two
    /// Islands. A {1} instant-and-sorcery reducer makes it {1}{U}, castable
    /// with the two lands the tutor leaves, so the hold is released. Without
    /// the reducer it costs three and the tutor waits.
    #[test]
    fn a_reduced_draw_spell_in_hand_releases_the_hold() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::types::mana::{ManaColor, ManaCostShard};
        use engine::types::phase::Phase;

        let with_reducer = |reducer: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            scenario.add_basic_land(P0, ManaColor::Blue);
            scenario.add_basic_land(P0, ManaColor::Blue);
            if reducer {
                scenario.add_creature_from_oracle(
                    P0,
                    "Reducer",
                    2,
                    2,
                    "Instant and sorcery spells you cast cost {1} less to cast.",
                );
            }
            let tutor = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Top Tutor",
                    true,
                    "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
                )
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Black],
                    generic: 0,
                })
                .id();
            scenario
                .add_spell_to_hand_from_oracle(P0, "Draw Sorcery", false, "Draw two cards.")
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Blue],
                    generic: 2,
                });
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(with_reducer(true), "tutor_score");
        assert_eq!(with_reducer(false), "tutor_hold_for_next_draw");
    }

    /// A Swamp, an Island, and a rock that taps for {C}{C} make four mana
    /// from three sources: the {B} tutor and a {2}{U} draw sorcery are paid
    /// together, so the hold is released. With a rock that taps for {C} they
    /// cost more than the board makes, and with two {C}{C} rocks and no
    /// Island the {U} is missing, so the tutor waits.
    #[test]
    fn a_draw_spell_paid_by_a_multi_mana_source_releases_the_hold() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::types::mana::{ManaColor, ManaCostShard};
        use engine::types::phase::Phase;

        let verdict = |second_land: ManaColor, rocks: &[&str]| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            scenario.add_basic_land(P0, second_land);
            for (index, rock) in rocks.iter().enumerate() {
                scenario.add_artifact_from_oracle(P0, &format!("Rock {index}"), rock);
            }
            let tutor = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Top Tutor",
                    true,
                    "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
                )
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Black],
                    generic: 0,
                })
                .id();
            scenario
                .add_spell_to_hand_from_oracle(P0, "Draw Sorcery", false, "Draw two cards.")
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Blue],
                    generic: 2,
                });
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(
            verdict(ManaColor::Blue, &["{T}: Add {C}{C}."]),
            "tutor_score"
        );
        assert_eq!(
            verdict(ManaColor::Blue, &["{T}: Add {C}."]),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            verdict(ManaColor::Black, &["{T}: Add {C}{C}.", "{T}: Add {C}{C}."]),
            "tutor_hold_for_next_draw"
        );
    }

    /// The AI's main phase with a Swamp, the top-of-library tutor, and
    /// `extra` built onto the board. Returns the tutor's verdict.
    fn top_access_verdict(
        lands: &[engine::types::mana::ManaColor],
        extra: impl FnOnce(&mut engine::game::scenario::GameScenario),
        life: i32,
    ) -> &'static str {
        use engine::game::scenario::{GameScenario, P0};
        use engine::types::mana::ManaCostShard;
        use engine::types::phase::Phase;

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for colour in lands {
            scenario.add_basic_land(P0, *colour);
        }
        let tutor = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Top Tutor",
                true,
                "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Black],
                generic: 0,
            })
            .id();
        extra(&mut scenario);
        let mut state = scenario.build().state().clone();
        state.active_player = P0;
        state.priority_player = P0;
        state.players[0].life = life;
        tutor_verdict_kind(&state, tutor)
    }

    /// CR 603.7a: a permanent with "Pay 1 life: Exile the top card of your
    /// library face down. Put that card into your hand at the beginning of
    /// your next end step." gets the tutored card this turn, so the hold is
    /// released. It is kept when the exiled card never comes back, and when
    /// the AI hasn't the life to pay (CR 118.3 + CR 119.4: 3 life at 2).
    #[test]
    fn a_payable_exile_that_returns_the_top_card_releases_the_hold() {
        use engine::game::scenario::P0;
        use engine::types::mana::ManaColor;

        const RETURNING: &str = "Pay 1 life: Exile the top card of your library face down. Put that card into your hand at the beginning of your next end step.";
        const RETURNING_FOR_3: &str = "Pay 3 life: Exile the top card of your library face down. Put that card into your hand at the beginning of your next end step.";
        let with_permanent = |text: &'static str, life: i32| {
            top_access_verdict(
                &[ManaColor::Black],
                |scenario| {
                    scenario.add_creature_from_oracle(P0, "Exiler", 1, 1, text);
                },
                life,
            )
        };
        assert_eq!(with_permanent(RETURNING, 20), "tutor_score");
        assert_eq!(
            with_permanent("Pay 1 life: Exile the top card of your library.", 20),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(with_permanent(RETURNING_FOR_3, 20), "tutor_score");
        assert_eq!(
            with_permanent(RETURNING_FOR_3, 2),
            "tutor_hold_for_next_draw"
        );
    }

    /// An impulse draw ("Exile the top card of your library. You may play that
    /// card this turn.") or a look that keeps a card in hand, castable beside
    /// the tutor, releases the hold. An exile that grants nothing keeps it,
    /// and so does an impulse draw or a look the lands cannot pay beside the
    /// tutor.
    #[test]
    fn a_castable_impulse_draw_or_dig_releases_the_hold() {
        use engine::game::scenario::P0;
        use engine::types::mana::{ManaColor, ManaCostShard};

        let with_spell = |second_land: ManaColor, text: &'static str| {
            top_access_verdict(
                &[ManaColor::Black, second_land],
                |scenario| {
                    scenario
                        .add_spell_to_hand_from_oracle(P0, "Access", true, text)
                        .with_mana_cost(ManaCost::Cost {
                            shards: vec![ManaCostShard::Red],
                            generic: 0,
                        });
                },
                20,
            )
        };
        const IMPULSE: &str =
            "Exile the top card of your library. You may play that card this turn.";
        const DIG: &str = "Look at the top two cards of your library. Put one of them into your hand and the other on the bottom of your library.";
        assert_eq!(with_spell(ManaColor::Red, IMPULSE), "tutor_score");
        assert_eq!(with_spell(ManaColor::Red, DIG), "tutor_score");
        assert_eq!(
            with_spell(ManaColor::Red, "Exile the top card of your library."),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            with_spell(ManaColor::Black, IMPULSE),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            with_spell(ManaColor::Black, DIG),
            "tutor_hold_for_next_draw"
        );
    }

    /// Vampiric Tutor's shape beside a split card whose `{1}{R}` front deals
    /// damage and whose `{1}{U}` back half, of `back_type`, has
    /// `back_effect`, on `lands`, at `phase` of the AI's turn.
    fn split_card_verdict(
        lands: &[engine::types::mana::ManaColor],
        phase: engine::types::phase::Phase,
        back_type: CoreType,
        back_effect: Effect,
    ) -> &'static str {
        use engine::game::game_object::BackFaceData;
        use engine::game::scenario::{GameScenario, P0};
        use engine::types::card::LayoutKind;
        use engine::types::mana::ManaCostShard;

        let mut scenario = GameScenario::new();
        scenario.at_phase(phase);
        for &color in lands {
            scenario.add_basic_land(P0, color);
        }
        let tutor = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Top Tutor",
                true,
                "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Black],
                generic: 0,
            })
            .id();
        let split = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Front Half",
                true,
                "~ deals 2 damage to any target.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Red],
                generic: 1,
            })
            .id();
        let mut state = scenario.build().state().clone();
        let mut back = BackFaceData {
            name: "Back Half".to_string(),
            mana_cost: ManaCost::Cost {
                shards: vec![ManaCostShard::Blue],
                generic: 1,
            },
            layout_kind: Some(LayoutKind::Split),
            abilities: vec![AbilityDefinition::new(AbilityKind::Spell, back_effect)],
            ..BackFaceData::default()
        };
        back.card_types.core_types.push(back_type);
        state.objects.get_mut(&split).unwrap().back_face = Some(back);
        state.active_player = P0;
        state.priority_player = P0;
        tutor_verdict_kind(&state, tutor)
    }

    /// CR 709.3b: a split card is cast as either half, with that half's
    /// characteristics alone. With a `{1}{U}` instant draw half on a Swamp,
    /// an Island and a Mountain, the tutor and the draw are paid together,
    /// so the hold is released. Without the Island the draw half can't be
    /// paid; a sorcery draw half can't be cast in the AI's end step; and a
    /// back half that gains life reaches nothing; each keeps the hold.
    #[test]
    fn a_split_card_draw_half_releases_the_hold() {
        use engine::types::mana::ManaColor::{Black, Blue, Red};
        use engine::types::phase::Phase;

        let draw = || Effect::Draw {
            count: QuantityExpr::Fixed { value: 1 },
            target: TargetFilter::Controller,
        };
        let main = Phase::PreCombatMain;
        assert_eq!(
            split_card_verdict(&[Black, Blue, Red], main, CoreType::Instant, draw()),
            "tutor_score"
        );
        assert_eq!(
            split_card_verdict(&[Black, Red, Red], main, CoreType::Instant, draw()),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            split_card_verdict(&[Black, Blue, Red], main, CoreType::Sorcery, draw()),
            "tutor_score"
        );
        assert_eq!(
            split_card_verdict(&[Black, Blue, Red], Phase::End, CoreType::Sorcery, draw()),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            split_card_verdict(&[Black, Blue, Red], Phase::End, CoreType::Instant, draw()),
            "tutor_score"
        );
        assert_eq!(
            split_card_verdict(
                &[Black, Blue, Red],
                main,
                CoreType::Instant,
                Effect::GainLife {
                    amount: QuantityExpr::Fixed { value: 3 },
                    player: TargetFilter::Controller,
                },
            ),
            "tutor_hold_for_next_draw"
        );
    }

    /// The tutor beside a creature card with `text` costing `cost`, on
    /// `lands`, in the AI's main phase: the verdict and the creature.
    fn creature_card_verdict(
        lands: &[engine::types::mana::ManaColor],
        cost: ManaCost,
        text: &str,
    ) -> (&'static str, GameState, ObjectId) {
        use engine::game::scenario::{GameScenario, P0};
        use engine::types::mana::ManaCostShard;
        use engine::types::phase::Phase;

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for &color in lands {
            scenario.add_basic_land(P0, color);
        }
        let tutor = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Top Tutor",
                true,
                "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Black],
                generic: 0,
            })
            .id();
        let creature = scenario
            .add_creature_to_hand_from_oracle(P0, "Entering Drawer", 1, 1, text)
            .with_mana_cost(cost)
            .id();
        let mut state = scenario.build().state().clone();
        state.active_player = P0;
        state.priority_player = P0;
        (tutor_verdict_kind(&state, tutor), state, creature)
    }

    /// CR 603.6a: a `{1}{U}` creature with "When this creature enters, draw a
    /// card." gets the top card when it resolves. On a Swamp, an Island and
    /// a Mountain it is paid beside the tutor, so the hold is released; on a
    /// Swamp and an Island it isn't, so the tutor waits. An enters trigger
    /// that gains life, or one for another creature entering, reaches
    /// nothing, so it keeps the hold.
    #[test]
    fn a_castable_creature_that_draws_on_entering_releases_the_hold() {
        use engine::types::mana::ManaColor::{Black, Blue, Red};
        use engine::types::mana::ManaCostShard;

        let verdict = |lands: &[engine::types::mana::ManaColor], text: &str| {
            let cost = ManaCost::Cost {
                shards: vec![ManaCostShard::Blue],
                generic: 1,
            };
            creature_card_verdict(lands, cost, text).0
        };
        const DRAWS: &str = "When this creature enters, draw a card.";
        assert_eq!(verdict(&[Black, Blue, Red], DRAWS), "tutor_score");
        assert_eq!(verdict(&[Black, Blue], DRAWS), "tutor_hold_for_next_draw");
        assert_eq!(
            verdict(
                &[Black, Blue, Red],
                "When this creature enters, you gain 2 life."
            ),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            verdict(
                &[Black, Blue, Red],
                "Whenever another creature you control enters, draw a card."
            ),
            "tutor_hold_for_next_draw"
        );
    }

    /// Whether `cost` and the tutor's `{B}` can be paid together.
    fn payable_beside_tutor(state: &GameState, card: ObjectId, cost: &ManaCost) -> bool {
        use engine::types::mana::ManaCostShard;

        let tutor = ManaCost::Cost {
            shards: vec![ManaCostShard::Black],
            generic: 0,
        };
        can_pay_cost_after_auto_tap(state, PlayerId(0), card, &sum_mana_costs([&tutor, cost]))
    }

    /// Whether the engine lists an alternative cast of `card` costing `cost`.
    fn alternative_listed(state: &GameState, card: ObjectId, cost: &ManaCost) -> bool {
        engine::game::casting::display_alternative_spell_casts(state, PlayerId(0), card)
            .iter()
            .any(|alt| alt.mana_cost == *cost)
    }

    /// `{4}{U}`, the creature's own cost in these tests.
    fn four_and_blue() -> ManaCost {
        ManaCost::Cost {
            shards: vec![engine::types::mana::ManaCostShard::Blue],
            generic: 4,
        }
    }

    /// CR 702.37b + CR 702.37c + CR 708.2: a face-down spell is a 2/2
    /// creature with no text, so it has no enters trigger. A `{4}{U}` creature
    /// with morph `{3}` and "When this creature enters, draw a card." on a
    /// Swamp and three Islands can be cast face down for `{3}` beside the
    /// tutor but not face up, so the tutor waits.
    #[test]
    fn a_face_down_cast_does_not_draw_on_entering() {
        use engine::types::mana::ManaColor::{Black, Blue};

        let (kind, state, creature) = creature_card_verdict(
            &[Black, Blue, Blue, Blue],
            four_and_blue(),
            "Morph {3}\nWhen this creature enters, draw a card.",
        );
        let face_down = ManaCost::generic(3);
        assert!(alternative_listed(&state, creature, &face_down));
        assert!(payable_beside_tutor(&state, creature, &face_down));
        assert!(!payable_beside_tutor(&state, creature, &four_and_blue()));
        assert_eq!(kind, "tutor_hold_for_next_draw");
    }

    /// CR 702.74a: an evoked creature is cast face up, so its enters trigger
    /// draws. A `{4}{U}` creature with evoke `{2}{U}` and "When this creature
    /// enters, draw two cards." on a Swamp and three Islands is paid beside
    /// the tutor only evoked, which releases the hold. On a Swamp and two
    /// Islands it can't be, so the tutor waits.
    #[test]
    fn an_evoked_creature_draws_on_entering() {
        use engine::types::mana::ManaColor::{Black, Blue};
        use engine::types::mana::ManaCostShard;

        const TEXT: &str = "Evoke {2}{U}\nWhen this creature enters, draw two cards.";
        let evoke = ManaCost::Cost {
            shards: vec![ManaCostShard::Blue],
            generic: 2,
        };
        let (kind, state, creature) =
            creature_card_verdict(&[Black, Blue, Blue, Blue], four_and_blue(), TEXT);
        assert!(alternative_listed(&state, creature, &evoke));
        assert!(payable_beside_tutor(&state, creature, &evoke));
        assert!(!payable_beside_tutor(&state, creature, &four_and_blue()));
        assert_eq!(kind, "tutor_score");
        let (kind, _, _) = creature_card_verdict(&[Black, Blue, Blue], four_and_blue(), TEXT);
        assert_eq!(kind, "tutor_hold_for_next_draw");
    }

    /// A card with morph `{3}` and evoke `{3}{U}` is credited for its evoked
    /// cast and not its face-down one (CR 702.37c + CR 702.74a). On a Swamp
    /// and three Islands only the face-down cast is paid beside the tutor, so
    /// the tutor waits; with a fourth Island the evoked cast is, so the hold
    /// is released.
    #[test]
    fn a_morph_card_is_credited_for_its_face_up_alternative_only() {
        use engine::types::mana::ManaColor::{Black, Blue};
        use engine::types::mana::ManaCostShard;

        const TEXT: &str = "Morph {3}\nEvoke {3}{U}\nWhen this creature enters, draw a card.";
        let evoke = ManaCost::Cost {
            shards: vec![ManaCostShard::Blue],
            generic: 3,
        };
        let (kind, state, creature) =
            creature_card_verdict(&[Black, Blue, Blue, Blue], four_and_blue(), TEXT);
        assert!(alternative_listed(&state, creature, &ManaCost::generic(3)));
        assert!(alternative_listed(&state, creature, &evoke));
        assert!(!payable_beside_tutor(&state, creature, &evoke));
        assert_eq!(kind, "tutor_hold_for_next_draw");
        let (kind, state, creature) =
            creature_card_verdict(&[Black, Blue, Blue, Blue, Blue], four_and_blue(), TEXT);
        assert!(payable_beside_tutor(&state, creature, &evoke));
        assert!(!payable_beside_tutor(&state, creature, &four_and_blue()));
        assert_eq!(kind, "tutor_score");
    }

    /// CR 701.57a: discover exiles from the top of the discovering player's
    /// own library, so a castable spell that has the AI discover releases the
    /// hold, and one that has an opponent discover does not.
    #[test]
    fn only_the_ais_own_discover_releases_the_hold() {
        use engine::game::scenario::P0;
        use engine::types::ability::QuantityExpr;
        use engine::types::mana::{ManaColor, ManaCostShard};

        let with_discover = |player: TargetFilter| {
            top_access_verdict(
                &[ManaColor::Black, ManaColor::Red],
                |scenario| {
                    scenario
                        .add_spell_to_hand(P0, "Discoverer", true)
                        .with_ability(Effect::Discover {
                            mana_value_limit: QuantityExpr::Fixed { value: 3 },
                            player,
                        })
                        .with_mana_cost(ManaCost::Cost {
                            shards: vec![ManaCostShard::Red],
                            generic: 0,
                        });
                },
                20,
            )
        };
        assert_eq!(with_discover(TargetFilter::Controller), "tutor_score");
        assert_eq!(
            with_discover(TargetFilter::Opponent),
            "tutor_hold_for_next_draw"
        );
    }

    /// CR 602.2b + CR 601.2g: a permanent whose draw ability taps it ("{1},
    /// {T}, Sacrifice this artifact: Draw a card.") cannot tap for that
    /// ability's own {1}. Beside a Swamp that pays the {B} tutor, the hold is
    /// kept; with an Island for the {1} too, it is released.
    #[test]
    fn a_draw_that_taps_its_source_is_not_paid_by_that_source() {
        use engine::game::scenario::P0;
        use engine::types::mana::ManaColor;

        let with_stone = |lands: &[ManaColor]| {
            top_access_verdict(
                lands,
                |scenario| {
                    scenario.add_artifact_from_oracle(
                        P0,
                        "Stone",
                        "{T}: Add {C}.\n{1}, {T}, Sacrifice this artifact: Draw a card.",
                    );
                },
                20,
            )
        };
        assert_eq!(with_stone(&[ManaColor::Black]), "tutor_hold_for_next_draw");
        assert_eq!(
            with_stone(&[ManaColor::Black, ManaColor::Blue]),
            "tutor_score"
        );
    }

    /// CR 602.2 + CR 113.8: a draw on an opponent's permanent that the AI may
    /// activate draws for the AI, so beside a tutor both lands pay for it
    /// releases the hold. One Swamp pays only the tutor; a draw only its
    /// controller may activate, or one beside an ability the AI may activate
    /// that draws nothing, isn't the AI's to use; and the AI can't sacrifice
    /// an opponent's permanent to draw (CR 701.21a): each keeps the hold.
    #[test]
    fn an_opponent_s_draw_the_ai_may_activate_releases_the_hold() {
        use engine::game::scenario::P1;
        use engine::types::mana::ManaColor;

        const GOAT: &str = "{1}: Draw a card. Gain control of this creature and put a -1/-1 counter on it. Only your opponents may activate this ability and only as a sorcery.";
        let with_opposing = |lands: &[ManaColor], creature: bool, text: &'static str| {
            top_access_verdict(
                lands,
                |scenario| {
                    if creature {
                        scenario.add_creature_from_oracle(P1, "Oft-Nabbed Goat", 1, 1, text);
                    } else {
                        scenario.add_artifact_from_oracle(P1, "Shared Relic", text);
                    }
                },
                20,
            )
        };
        let both = [ManaColor::Black, ManaColor::Red];
        assert_eq!(with_opposing(&both, true, GOAT), "tutor_score");
        assert_eq!(
            with_opposing(&[ManaColor::Black], true, GOAT),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            with_opposing(&both, false, "{1}: Draw a card."),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            with_opposing(
                &both,
                false,
                "{1}: Draw a card.\n{1}: You gain 1 life. Any player may activate this ability."
            ),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            with_opposing(
                &both,
                false,
                "{1}: You gain 1 life. Any player may activate this ability.\n{1}: Draw a card. Any player may activate this ability."
            ),
            "tutor_score"
        );
        assert_eq!(
            with_opposing(
                &both,
                false,
                "{1}, Sacrifice this artifact: Draw a card. Any player may activate this ability."
            ),
            "tutor_hold_for_next_draw"
        );
    }

    /// A draw reaches the AI's top card when it draws the AI a card, whoever
    /// controls it: its own draw spell, an opponent's "each player draws", an
    /// opponent's draw aimed at it. The AI's own draw aimed at an opponent
    /// does not. On the stack, each releases the hold: the stack is a window
    /// to answer.
    #[test]
    fn a_draw_reaches_the_top_card_only_when_the_ai_draws() {
        use engine::types::ability::{PlayerFilter, QuantityExpr, ResolvedAbility, TargetFilter};
        use engine::types::game_state::{StackEntry, StackEntryKind};
        use engine::types::phase::Phase;

        let with_draw = |controller: PlayerId,
                         target: TargetFilter,
                         scope: Option<PlayerFilter>,
                         targets: Vec<TargetRef>| {
            let (mut state, tutor) = top_tutor_board(Phase::PreCombatMain, PlayerId(0), false);
            let spell = create_object(
                &mut state,
                CardId(500),
                controller,
                "Draw Spell".to_string(),
                Zone::Stack,
            );
            let mut ability = ResolvedAbility::new(
                Effect::Draw {
                    count: QuantityExpr::Fixed { value: 2 },
                    target,
                },
                targets,
                spell,
                controller,
            );
            ability.player_scope = scope;
            let reaches = in_tutor_context(&state, tutor, |ctx| {
                resolved_reaches_top_card(ctx, &ability, controller, PlayerId(0))
            });
            state.stack.push_back(StackEntry {
                id: spell,
                source_id: spell,
                controller,
                kind: StackEntryKind::Spell {
                    ability: Some(Box::new(ability)),
                    card_id: CardId(500),
                    casting_variant: Default::default(),
                    actual_mana_spent: 0,
                },
            });
            assert_eq!(tutor_verdict_kind(&state, tutor), "tutor_score");
            if reaches {
                "reaches"
            } else {
                "misses"
            }
        };
        let (ai, opponent) = (PlayerId(0), PlayerId(1));
        assert_eq!(
            with_draw(ai, TargetFilter::Controller, None, Vec::new()),
            "reaches",
            "the AI's own draw spell"
        );
        assert_eq!(
            with_draw(
                opponent,
                TargetFilter::Controller,
                Some(PlayerFilter::All),
                Vec::new()
            ),
            "reaches",
            "an opponent's each-player draw"
        );
        assert_eq!(
            with_draw(
                opponent,
                TargetFilter::Player,
                None,
                vec![TargetRef::Player(ai)]
            ),
            "reaches",
            "an opponent's draw aimed at the AI"
        );
        assert_eq!(
            with_draw(opponent, TargetFilter::Controller, None, Vec::new()),
            "misses",
            "an opponent drawing for themself"
        );
        assert_eq!(
            with_draw(
                ai,
                TargetFilter::Player,
                None,
                vec![TargetRef::Player(opponent)]
            ),
            "misses",
            "the AI's draw aimed at an opponent"
        );
    }

    /// A draw trigger reads its recipient from the scope it
    /// resolves for: a "that player draws" trigger on the AI's draw step
    /// (Howling Mine's shape) draws for the scoped player, and an
    /// opponent-relative scope never includes the AI that controls it.
    #[test]
    fn a_draw_trigger_reads_its_scoped_recipient() {
        use engine::types::ability::{PlayerFilter, QuantityExpr, ResolvedAbility, TargetFilter};
        use engine::types::game_state::{StackEntry, StackEntryKind};
        use engine::types::phase::Phase;

        let (ai, opponent) = (PlayerId(0), PlayerId(1));
        let with_trigger = |controller: PlayerId,
                            target: TargetFilter,
                            scoped_player: Option<PlayerId>,
                            scope: Option<PlayerFilter>| {
            let (mut state, tutor) = top_tutor_board(Phase::Draw, ai, false);
            let source = create_object(
                &mut state,
                CardId(500),
                controller,
                "Draw Engine".to_string(),
                Zone::Battlefield,
            );
            let mut ability = ResolvedAbility::new(
                Effect::Draw {
                    count: QuantityExpr::Fixed { value: 1 },
                    target,
                },
                Vec::new(),
                source,
                controller,
            );
            ability.scoped_player = scoped_player;
            ability.player_scope = scope;
            let reaches = in_tutor_context(&state, tutor, |ctx| {
                resolved_reaches_top_card(ctx, &ability, controller, ai)
            });
            let id = ObjectId(state.next_object_id);
            state.next_object_id += 1;
            state.stack.push_back(StackEntry {
                id,
                source_id: source,
                controller,
                kind: StackEntryKind::TriggeredAbility {
                    source_id: source,
                    ability: Box::new(ability),
                    condition: None,
                    trigger_event: None,
                    description: None,
                    source_name: "Draw Engine".to_string(),
                    subject_match_count: None,
                    damage_total: None,
                    die_result: None,
                    provenance: None,
                },
            });
            assert_eq!(tutor_verdict_kind(&state, tutor), "tutor_score");
            if reaches {
                "reaches"
            } else {
                "misses"
            }
        };
        assert_eq!(
            with_trigger(opponent, TargetFilter::ScopedPlayer, Some(ai), None),
            "reaches",
            "an opponent's trigger that draws for the AI on its draw step"
        );
        assert_eq!(
            with_trigger(opponent, TargetFilter::ScopedPlayer, Some(opponent), None),
            "misses",
            "an opponent's trigger that draws for its controller"
        );
        assert_eq!(
            with_trigger(
                ai,
                TargetFilter::Controller,
                None,
                Some(PlayerFilter::OpponentLostLife)
            ),
            "misses",
            "the AI's trigger that draws for opponents"
        );
    }

    /// Other ways the card on top is drawn or cast this turn also release the
    /// hold: a cycling card in hand, a permission to cast from the top of the
    /// library, and a draw trigger still to come this turn. A trigger whose
    /// step has passed does not.
    #[test]
    fn top_of_library_tutor_is_cast_when_the_card_can_be_reached_this_turn() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::types::phase::Phase;

        let with_permanent = |phase: Phase, build: &dyn Fn(&mut GameScenario)| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(phase);
            scenario.add_basic_land(P0, engine::types::mana::ManaColor::Black);
            let tutor = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Top Tutor",
                    true,
                    "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
                )
                .with_mana_cost(ManaCost::generic(1))
                .id();
            build(&mut scenario);
            let state = scenario.build().state().clone();
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(
            with_permanent(Phase::PreCombatMain, &|_| {}),
            "tutor_hold_for_next_draw",
            "reach guard: nothing else reaches the top card"
        );
        assert_eq!(
            with_permanent(Phase::PreCombatMain, &|scenario| {
                scenario
                    .add_creature_to_hand_from_oracle(P0, "Cycler", 2, 2, "Cycling {2}")
                    .with_mana_cost(ManaCost::generic(5));
            }),
            "tutor_score",
            "a cycling card in hand"
        );
        assert_eq!(
            with_permanent(Phase::PreCombatMain, &|scenario| {
                scenario.add_enchantment_from_oracle(
                    P0,
                    "Top Caster",
                    "You may cast spells from the top of your library.",
                );
            }),
            "tutor_score",
            "a permission to cast from the top"
        );
        let end_step_drawer = |scenario: &mut GameScenario| {
            scenario.add_enchantment_from_oracle(
                P0,
                "End Step Drawer",
                "At the beginning of your end step, draw a card.",
            );
        };
        assert_eq!(
            with_permanent(Phase::PreCombatMain, &end_step_drawer),
            "tutor_score",
            "an end-step draw trigger still to come"
        );
        let combat_drawer = |scenario: &mut GameScenario| {
            scenario.add_enchantment_from_oracle(
                P0,
                "Combat Drawer",
                "At the beginning of combat on your turn, draw a card.",
            );
        };
        assert_eq!(
            with_permanent(Phase::PreCombatMain, &combat_drawer),
            "tutor_score",
            "reach guard: a beginning-of-combat draw trigger before combat"
        );
        assert_eq!(
            with_permanent(Phase::PostCombatMain, &combat_drawer),
            "tutor_hold_for_next_draw",
            "the beginning of combat has passed"
        );
    }

    /// CR 702.170a + CR 702.170f: a permission to plot nonland cards from the
    /// top of the library, as on Fblthp, Lost on the Range, reaches the
    /// tutored card in the AI's own main phase, so Vampiric Tutor's shape is
    /// cast there. In the AI's own end step no main phase is left, and in an
    /// opponent's main phase whose decisions the AI makes the plot is not the
    /// AI's own, so the hold stands in both.
    #[test]
    fn a_top_of_library_plot_permission_releases_the_hold_in_the_ais_main_phase() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::types::phase::Phase;

        let verdict = |phase: Phase, active: PlayerId, plotter: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(phase);
            scenario.add_basic_land(P0, engine::types::mana::ManaColor::Black);
            let tutor = scenario
                .add_spell_to_hand_from_oracle(
                    P0,
                    "Vampiric Tutor",
                    true,
                    "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
                )
                .with_mana_cost(ManaCost::generic(1))
                .id();
            if plotter {
                scenario.add_creature_from_oracle(
                    P0,
                    "Fblthp, Lost on the Range",
                    1,
                    1,
                    "The top card of your library has plot. The plot cost is equal to its mana cost.\nYou may plot nonland cards from the top of your library.",
                );
            }
            let mut state = scenario.build().state().clone();
            assert_eq!(
                state
                    .battlefield
                    .iter()
                    .filter_map(|id| state.objects.get(id))
                    .flat_map(|obj| obj.static_definitions.iter_unchecked())
                    .any(|definition| matches!(
                        definition.mode,
                        StaticMode::TopOfLibraryPlotPermission
                    )),
                plotter,
                "the permission parses"
            );
            state.active_player = active;
            state.turn_decision_controller = Some(P0);
            state.priority_player = P0;
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(
            verdict(Phase::PreCombatMain, PlayerId(0), false),
            "tutor_hold_for_next_draw",
            "reach guard: nothing else reaches the top card"
        );
        assert_eq!(
            verdict(Phase::PreCombatMain, PlayerId(0), true),
            "tutor_score"
        );
        assert_eq!(
            verdict(Phase::End, PlayerId(0), true),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            verdict(Phase::PreCombatMain, PlayerId(1), true),
            "tutor_hold_for_next_draw"
        );
    }

    /// CR 601.3 + CR 702.34a: a draw sorcery in the graveyard with
    /// "Flashback—{1}{U}, Pay 3 life" is castable from there at its flashback
    /// cost (CR 601.2f), so beside a Swamp for the {B} tutor and two Islands
    /// for the {1}{U} it releases the hold. It is kept with one Island, at 2
    /// life (CR 118.3 + CR 119.4: 3 life can't be paid), and when the card has
    /// no flashback.
    #[test]
    fn a_flashback_draw_in_the_graveyard_releases_the_hold() {
        use engine::game::scenario::P0;
        use engine::types::ability::{AbilityCost, QuantityExpr};
        use engine::types::keywords::FlashbackCost;
        use engine::types::mana::{ManaColor, ManaCostShard};

        let with_draw_in_graveyard = |islands: usize, life: i32, flashback: bool| {
            let mut lands = vec![ManaColor::Black];
            lands.extend(std::iter::repeat_n(ManaColor::Blue, islands));
            top_access_verdict(
                &lands,
                |scenario| {
                    let mut card = scenario.add_spell_to_graveyard(P0, "Recall", false);
                    card.with_ability(Effect::Draw {
                        count: QuantityExpr::Fixed { value: 2 },
                        target: TargetFilter::Controller,
                    })
                    .with_mana_cost(ManaCost::Cost {
                        shards: vec![ManaCostShard::Blue],
                        generic: 3,
                    });
                    if flashback {
                        card.with_keyword(Keyword::Flashback(FlashbackCost::NonMana(
                            AbilityCost::Composite {
                                costs: vec![
                                    AbilityCost::Mana {
                                        cost: ManaCost::Cost {
                                            shards: vec![ManaCostShard::Blue],
                                            generic: 1,
                                        },
                                    },
                                    AbilityCost::PayLife {
                                        amount: QuantityExpr::Fixed { value: 3 },
                                    },
                                ],
                            },
                        )));
                    }
                },
                life,
            )
        };
        assert_eq!(with_draw_in_graveyard(2, 20, true), "tutor_score");
        assert_eq!(
            with_draw_in_graveyard(1, 20, true),
            "tutor_hold_for_next_draw",
            "one Island can't pay the {{1}}{{U}} flashback beside the tutor"
        );
        assert_eq!(
            with_draw_in_graveyard(2, 2, true),
            "tutor_hold_for_next_draw",
            "2 life can't pay the flashback's 3 life"
        );
        assert_eq!(
            with_draw_in_graveyard(2, 20, false),
            "tutor_hold_for_next_draw",
            "without flashback the card can't be cast from the graveyard"
        );
    }

    /// The top tutor on a Swamp in `phase` of the AI's turn, beside a 3/3
    /// creature with `oracle`, the state then changed by `adjust` (given the
    /// creature).
    fn creature_board_verdict(
        phase: engine::types::phase::Phase,
        oracle: &str,
        adjust: impl FnOnce(&mut GameState, ObjectId),
    ) -> &'static str {
        use engine::game::scenario::{GameScenario, P0};
        use engine::types::mana::{ManaColor, ManaCostShard};

        let mut scenario = GameScenario::new();
        scenario.at_phase(phase);
        scenario.add_basic_land(P0, ManaColor::Black);
        let tutor = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Top Tutor",
                true,
                "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Black],
                generic: 0,
            })
            .id();
        let raider = scenario
            .add_creature_from_oracle(P0, "Raider", 3, 3, oracle)
            .id();
        let mut state = scenario.build().state().clone();
        state.active_player = P0;
        state.priority_player = P0;
        adjust(&mut state, raider);
        tutor_verdict_kind(&state, tutor)
    }

    /// CR 508.3a + CR 608.2c: "whenever this creature attacks, exile the top
    /// card of each player's library, then you may cast any number of spells
    /// from among those cards" exiles the AI's own top card too and casts it
    /// while the trigger resolves, so before combat, with the creature ready
    /// to attack, it reaches the tutored card and the hold is released. It is
    /// kept after combat (CR 508.1), when the creature is tapped or arrived
    /// this turn without haste (CR 508.1a + CR 302.6), and when only each
    /// opponent's library is exiled.
    #[test]
    fn an_attack_trigger_that_casts_the_exiled_top_card_releases_the_hold() {
        use engine::types::phase::Phase;

        const EACH_PLAYER: &str = "Whenever this creature attacks, exile the top card of each player's library, then you may cast any number of spells from among those cards without paying their mana costs.";
        const EACH_OPPONENT: &str = "Whenever this creature attacks, exile the top card of each opponent's library, then you may cast any number of spells from among those cards without paying their mana costs.";
        assert_eq!(
            creature_board_verdict(Phase::PreCombatMain, EACH_PLAYER, |_, _| {}),
            "tutor_score"
        );
        assert_eq!(
            creature_board_verdict(Phase::PostCombatMain, EACH_PLAYER, |_, _| {}),
            "tutor_hold_for_next_draw",
            "attackers have been declared"
        );
        assert_eq!(
            creature_board_verdict(Phase::PreCombatMain, EACH_PLAYER, |state, raider| {
                state.objects.get_mut(&raider).unwrap().tapped = true;
            }),
            "tutor_hold_for_next_draw",
            "a tapped creature can't attack"
        );
        assert_eq!(
            creature_board_verdict(Phase::PreCombatMain, EACH_PLAYER, |state, raider| {
                state.objects.get_mut(&raider).unwrap().summoning_sick = true;
            }),
            "tutor_hold_for_next_draw",
            "a creature that arrived this turn can't attack"
        );
        assert_eq!(
            creature_board_verdict(Phase::PreCombatMain, EACH_OPPONENT, |_, _| {}),
            "tutor_hold_for_next_draw",
            "only the opponents' libraries are exiled"
        );
    }

    /// CR 500.8 + CR 508.1: an extra combat phase still to come this turn
    /// lets the creature attack after the first combat, so the hold is
    /// released in the postcombat main phase. "Whenever this creature
    /// attacks" reads the creature itself: tapped, it keeps the hold beside
    /// another creature of the AI's that could attack. "Whenever a creature
    /// you control attacks" reads that other creature, so the same board
    /// releases the hold.
    #[test]
    fn an_attack_trigger_reads_extra_combats_and_its_own_creature() {
        use engine::types::game_state::ExtraPhase;
        use engine::types::identifiers::ExtraPhaseId;
        use engine::types::phase::{Phase, PhaseGroup, TurnSegment};

        const EACH_PLAYER: &str = "Whenever this creature attacks, exile the top card of each player's library, then you may cast any number of spells from among those cards without paying their mana costs.";
        const ANY_ATTACKER: &str = "Whenever a creature you control attacks, exile the top card of each player's library, then you may cast any number of spells from among those cards without paying their mana costs.";
        let tapped_beside_a_ready_creature = |state: &mut GameState, raider: ObjectId| {
            state.objects.get_mut(&raider).unwrap().tapped = true;
            let other = create_object(
                state,
                CardId(900),
                PlayerId(0),
                "Other".to_string(),
                Zone::Battlefield,
            );
            let other = state.objects.get_mut(&other).unwrap();
            other.card_types.core_types.push(CoreType::Creature);
            other.summoning_sick = false;
        };
        assert_eq!(
            creature_board_verdict(Phase::PostCombatMain, EACH_PLAYER, |state, _| {
                state.extra_phases.push(ExtraPhase {
                    anchor: Phase::PostCombatMain,
                    segment: TurnSegment::Phase(PhaseGroup::Combat),
                    attacker_restriction: None,
                    attacker_restriction_source: None,
                    id: ExtraPhaseId::default(),
                });
            }),
            "tutor_score"
        );
        assert_eq!(
            creature_board_verdict(
                Phase::PreCombatMain,
                EACH_PLAYER,
                tapped_beside_a_ready_creature
            ),
            "tutor_hold_for_next_draw",
            "the attacking creature is tapped"
        );
        assert_eq!(
            creature_board_verdict(
                Phase::PreCombatMain,
                ANY_ATTACKER,
                tapped_beside_a_ready_creature
            ),
            "tutor_score",
            "another creature of the AI's can attack"
        );
    }

    /// A postcombat board the hold otherwise keeps is not scanned when more
    /// than 256 permanents are on the battlefield, or more than 1024 objects
    /// in the game: the hold stands down.
    #[test]
    fn a_state_too_large_to_scan_stands_the_hold_down() {
        use engine::types::phase::Phase;

        const EACH_PLAYER: &str = "Whenever this creature attacks, exile the top card of each player's library, then you may cast any number of spells from among those cards without paying their mana costs.";
        let crowded = |zone: Zone, count: u64| {
            move |state: &mut GameState, _: ObjectId| {
                for index in 0..count {
                    create_object(
                        state,
                        CardId(10_000 + index),
                        PlayerId(1),
                        format!("Filler {index}"),
                        zone,
                    );
                }
            }
        };
        assert_eq!(
            creature_board_verdict(
                Phase::PostCombatMain,
                EACH_PLAYER,
                crowded(Zone::Battlefield, 200)
            ),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            creature_board_verdict(
                Phase::PostCombatMain,
                EACH_PLAYER,
                crowded(Zone::Battlefield, 260)
            ),
            "tutor_score"
        );
        assert_eq!(
            creature_board_verdict(
                Phase::PostCombatMain,
                EACH_PLAYER,
                crowded(Zone::Graveyard, 1100)
            ),
            "tutor_score"
        );
    }

    /// The top tutor on a Swamp in the AI's precombat main phase beside
    /// `count` `{U}` instants that draw a card, none payable beside it. Each
    /// is probed for payment; past sixteen probes the hold stands down.
    fn unpayable_draws_verdict(count: usize) -> &'static str {
        use engine::game::scenario::{GameScenario, P0};
        use engine::types::mana::{ManaColor, ManaCostShard};
        use engine::types::phase::Phase;

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        scenario.add_basic_land(P0, ManaColor::Black);
        // CR 402.2: no discard to hand size at cleanup.
        scenario.add_enchantment_from_oracle(P0, "Open Hand", "You have no maximum hand size.");
        let tutor = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Top Tutor",
                true,
                "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Black],
                generic: 0,
            })
            .id();
        for index in 0..count {
            scenario
                .add_spell_to_hand_from_oracle(P0, &format!("Draw {index}"), true, "Draw a card.")
                .with_mana_cost(ManaCost::Cost {
                    shards: vec![ManaCostShard::Blue],
                    generic: 0,
                });
        }
        let mut state = scenario.build().state().clone();
        state.active_player = P0;
        state.priority_player = P0;
        let started = std::time::Instant::now();
        let kind = tutor_verdict_kind(&state, tutor);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "bounded: {:?}",
            started.elapsed()
        );
        kind
    }

    /// CR 601.2h: ten `{U}` draw instants on two Swamps are each probed and
    /// none pays, so the hold stands; forty, within the scan limit, run past
    /// the probe budget, and the hold stands down.
    #[test]
    fn unpayable_draws_are_probed_within_a_budget() {
        assert_eq!(unpayable_draws_verdict(10), "tutor_hold_for_next_draw");
        assert_eq!(unpayable_draws_verdict(40), "tutor_score");
    }

    /// The top tutor on a Swamp in the AI's precombat main phase, with the
    /// morph cards `add` puts in hand, read with `offers` copies of its own
    /// cast offered, and how many state copies the verdict made.
    fn crowded_hand_verdict(
        add: impl FnOnce(&mut engine::game::scenario::GameScenario) -> Vec<ObjectId>,
        offers: usize,
    ) -> (&'static str, u32) {
        crowded_hand_verdict_after(add, offers, |_| {})
    }

    /// [`crowded_hand_verdict`] with `adjust` applied to the built state.
    fn crowded_hand_verdict_after(
        add: impl FnOnce(&mut engine::game::scenario::GameScenario) -> Vec<ObjectId>,
        offers: usize,
        adjust: impl FnOnce(&mut GameState),
    ) -> (&'static str, u32) {
        use engine::game::scenario::{GameScenario, P0};
        use engine::types::mana::{ManaColor, ManaCostShard};
        use engine::types::phase::Phase;

        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Black);
        // CR 402.2: no discard to hand size at cleanup.
        scenario.add_enchantment_from_oracle(P0, "Open Hand", "You have no maximum hand size.");
        let tutor = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Top Tutor",
                true,
                "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Black],
                generic: 0,
            })
            .id();
        let morphs = add(&mut scenario);
        let mut state = scenario.build().state().clone();
        state.active_player = P0;
        state.priority_player = P0;
        adjust(&mut state);
        assert!(
            morphs
                .iter()
                .all(|id| state.objects[id].has_keyword_kind(KeywordKind::Morph)),
            "reach guard: morph parses"
        );
        let action = GameAction::CastSpell {
            object_id: tutor,
            card_id: state.objects[&tutor].card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Auto,
        };
        let candidate = CandidateAction {
            action: action.clone(),
            metadata: ActionMetadata::for_actor(Some(PlayerId(0)), TacticalClass::Spell),
        };
        let decision = AiDecisionContext {
            waiting_for: WaitingFor::Priority {
                player: PlayerId(0),
            },
            candidates: vec![candidate.clone(); offers],
        };
        let config = AiConfig::default();
        let context = crate::context::AiContext::empty(&config.weights);
        let before = super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get);
        let started = std::time::Instant::now();
        let verdict = TutorPolicy.verdict(&PolicyContext {
            state: &state,
            decision: &decision,
            candidate: &candidate,
            ai_player: PlayerId(0),
            config: &config,
            context: &context,
            cast_facts: None,
            search_depth: crate::policies::context::SearchDepth::Root,
        });
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "bounded: {:?}",
            started.elapsed()
        );
        let copies = super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get) - before;
        let kind = match verdict {
            PolicyVerdict::Score { reason, .. } | PolicyVerdict::Reject { reason } => reason.kind,
        };
        (kind, copies)
    }

    /// Forty morph creatures in hand with no way to reach the top card (an
    /// enters trigger that gains life) are
    /// passed over before their casts are asked for, so the hold stands on
    /// ten state copies: the turn projection, and the end-step position the
    /// tutor is cast in with the eight the engine may make reading it. Ten
    /// morph creatures that draw on entering, the lands paying for none of
    /// them, need copies each to tell their face-down cast from a face-up
    /// one; past the hold's copies it stands down. More
    /// than 128 cards to scan, or more than 256 offers, stand it down with no
    /// copy.
    #[test]
    fn a_crowded_hand_is_weighed_within_bounds() {
        use engine::game::scenario::P0;

        const GAIN: &str = "Morph {3}\nWhen this creature enters, you gain 1 life.";
        let morphs = |count: usize, oracle: &'static str| {
            move |scenario: &mut engine::game::scenario::GameScenario| {
                (0..count)
                    .map(|index| {
                        scenario
                            .add_creature_to_hand_from_oracle(
                                P0,
                                &format!("Morph {index}"),
                                2,
                                2,
                                oracle,
                            )
                            .with_mana_cost(ManaCost::generic(9))
                            .id()
                    })
                    .collect()
            }
        };
        assert_eq!(
            crowded_hand_verdict(morphs(40, GAIN), 1),
            ("tutor_hold_for_next_draw", 10)
        );
        let (kind, copies) = crowded_hand_verdict(
            morphs(10, "Morph {3}\nWhen this creature enters, draw a card."),
            1,
        );
        assert_eq!(kind, "tutor_score");
        assert!(copies <= MAX_TUTOR_STATE_CLONES);
        assert_eq!(
            crowded_hand_verdict(morphs(130, GAIN), 1),
            ("tutor_score", 0)
        );
        assert_eq!(
            crowded_hand_verdict(morphs(2, GAIN), MAX_TUTOR_HOLD_CANDIDATES + 1),
            ("tutor_score", 0)
        );
    }

    /// The ten morph creatures that draw on entering need state copies, but
    /// beside more than 256 delayed triggers, with few objects in the game,
    /// the state is too large to scan or copy, and the hold stands down
    /// with no copy.
    #[test]
    fn a_state_with_too_many_delayed_triggers_stands_the_hold_down_uncopied() {
        use engine::game::scenario::P0;
        use engine::types::ability::{DelayedTriggerCondition, QuantityExpr};
        use engine::types::phase::Phase;

        let morphs = |scenario: &mut engine::game::scenario::GameScenario| {
            (0..10)
                .map(|index| {
                    scenario
                        .add_creature_to_hand_from_oracle(
                            P0,
                            &format!("Morph {index}"),
                            2,
                            2,
                            "Morph {3}\nWhen this creature enters, draw a card.",
                        )
                        .with_mana_cost(ManaCost::generic(9))
                        .id()
                })
                .collect()
        };
        let crowd_delayed_triggers = |state: &mut GameState| {
            let source = state.battlefield[0];
            let draw = AbilityDefinition::new(
                AbilityKind::Spell,
                Effect::Draw {
                    count: QuantityExpr::Fixed { value: 1 },
                    target: TargetFilter::Controller,
                },
            );
            for _ in 0..=super::super::ritual_sink::MAX_DELAYED_TRIGGER_SCAN {
                let resolved =
                    engine::game::ability_utils::build_resolved_from_def(&draw, source, P0);
                state.delayed_triggers.push(DelayedTrigger::new(
                    DelayedTriggerCondition::AtNextPhase { phase: Phase::End },
                    Box::new(resolved),
                    P0,
                    source,
                    false,
                ));
            }
            assert!(state.objects.len() < 64, "few objects");
        };
        assert_eq!(
            crowded_hand_verdict_after(morphs, 1, crowd_delayed_triggers),
            ("tutor_score", 0)
        );
    }

    /// CR 603.6a + CR 701.20a: a `{G}{U}` creature with "When this creature
    /// enters, reveal the top card of your library. If it's a land card, put
    /// it onto the battlefield. Otherwise, put that card into your hand."
    /// gets the top card either way. On a Swamp, a Forest and an Island it is
    /// paid beside the tutor, so the hold is released; on a Swamp and a
    /// Forest it isn't, so the tutor waits.
    #[test]
    fn a_castable_creature_that_reveals_and_keeps_the_top_card_releases_the_hold() {
        use engine::types::mana::ManaColor::{Black, Blue, Green};
        use engine::types::mana::ManaCostShard;

        const REVEALS: &str = "When this creature enters, reveal the top card of your library. If it's a land card, put it onto the battlefield. Otherwise, put that card into your hand.";
        let verdict = |lands: &[engine::types::mana::ManaColor]| {
            let cost = ManaCost::Cost {
                shards: vec![ManaCostShard::Green, ManaCostShard::Blue],
                generic: 0,
            };
            creature_card_verdict(lands, cost, REVEALS).0
        };
        assert_eq!(verdict(&[Black, Green, Blue]), "tutor_score");
        assert_eq!(verdict(&[Black, Green]), "tutor_hold_for_next_draw");
    }

    /// An effect from its JSON form, as the card data writes it.
    fn effect(json: serde_json::Value) -> Effect {
        serde_json::from_value(json).expect("reach guard: an effect")
    }

    /// A spell ability doing `first`, then `then` in its chain.
    fn chain(first: Effect, then: Option<AbilityDefinition>) -> AbilityDefinition {
        let mut ability = AbilityDefinition::new(AbilityKind::Spell, first);
        ability.sub_ability = then.map(Box::new);
        ability
    }

    fn reveal_top(player: &str) -> Effect {
        effect(serde_json::json!({"type": "RevealTop", "player": {"type": player}, "count": 1}))
    }

    fn move_shown_card(origin: Option<&str>, destination: &str) -> AbilityDefinition {
        AbilityDefinition::new(
            AbilityKind::Spell,
            effect(serde_json::json!({
                "type": "ChangeZone",
                "origin": origin,
                "destination": destination,
                "target": {"type": "ParentTarget"},
            })),
        )
    }

    fn reaches(ability: &AbilityDefinition) -> bool {
        ability_reaches_top_card(ability, PlayerId(0))
    }

    /// CR 701.20a + CR 608.2c: a reveal of the AI's top card that a later
    /// instruction, or its "otherwise" branch, puts into hand or onto the
    /// battlefield reaches it. A reveal alone, one the chain puts on the
    /// bottom or that mills a card, and a reveal of another player's library
    /// don't.
    #[test]
    fn a_reveal_reaches_the_top_card_only_when_the_chain_keeps_it() {
        assert!(reaches(&chain(
            reveal_top("Controller"),
            Some(move_shown_card(None, "Hand"))
        )));
        let mut branches = move_shown_card(None, "Graveyard");
        branches.else_ability = Some(Box::new(move_shown_card(None, "Hand")));
        assert!(reaches(&chain(reveal_top("Controller"), Some(branches))));

        assert!(!reaches(&chain(reveal_top("Controller"), None)));
        assert!(!reaches(&chain(
            reveal_top("Controller"),
            Some(move_shown_card(Some("Library"), "Library"))
        )));
        let mill = AbilityDefinition::new(
            AbilityKind::Spell,
            effect(serde_json::json!({
                "type": "Mill",
                "count": {"type": "Fixed", "value": 1},
                "target": {"type": "Controller"},
                "destination": "Graveyard",
            })),
        );
        assert!(!reaches(&chain(reveal_top("Controller"), Some(mill))));
        assert!(!reaches(&chain(
            reveal_top("Opponent"),
            Some(move_shown_card(None, "Hand"))
        )));
    }

    fn dig(destination: Option<&str>, keep: u32) -> Effect {
        effect(serde_json::json!({
            "type": "Dig",
            "player": {"type": "Controller"},
            "count": {"type": "Fixed", "value": 2},
            "destination": destination,
            "keep_count": keep,
        }))
    }

    /// A look at the top cards with no destination reaches the top card when
    /// the chain puts what it shows into hand or onto the battlefield: one
    /// that keeps some leaves them in place for the chain to move, and one
    /// that keeps none, a look or reveal whose count may vary, leaves every
    /// card it shows for the chain to place. A look alone doesn't, and
    /// neither does one that puts what it keeps into hand and keeps none.
    #[test]
    fn a_look_reaches_the_top_card_when_its_kept_cards_are_moved() {
        assert!(reaches(&chain(
            dig(None, 1),
            Some(move_shown_card(None, "Battlefield"))
        )));
        assert!(!reaches(&chain(dig(None, 1), None)));
        assert!(reaches(&chain(
            dig(None, 0),
            Some(move_shown_card(None, "Hand"))
        )));
        assert!(!reaches(&chain(dig(None, 0), None)));
        assert!(reaches(&chain(dig(Some("Hand"), 1), None)));
        assert!(!reaches(&chain(dig(Some("Hand"), 0), None)));
    }

    /// CR 701.40a + CR 701.62a + CR 701.58a: manifesting, manifesting dread
    /// or cloaking the top card of the AI's library puts it onto the
    /// battlefield. Manifesting another card, or another player's top card,
    /// doesn't reach the AI's.
    #[test]
    fn manifesting_or_cloaking_the_top_card_reaches_it() {
        let face_down = |kind: &str, target: &str, object_source: Option<serde_json::Value>| {
            chain(
                effect(serde_json::json!({
                    "type": kind,
                    "target": {"type": target},
                    "count": {"type": "Fixed", "value": 1},
                    "object_source": object_source,
                })),
                None,
            )
        };
        assert!(reaches(&face_down("Manifest", "Controller", None)));
        assert!(reaches(&face_down("Cloak", "Controller", None)));
        assert!(reaches(&chain(
            effect(serde_json::json!({"type": "ManifestDread"})),
            None
        )));
        assert!(!reaches(&face_down("Manifest", "Opponent", None)));
        assert!(!reaches(&face_down(
            "Cloak",
            "Controller",
            Some(serde_json::json!({"type": "SelfRef"}))
        )));
    }

    /// A move from the AI's library into its hand reaches the top card; the
    /// same move after a search of the library is a tutor's and doesn't.
    #[test]
    fn a_move_from_the_library_reaches_the_top_card_unless_it_follows_a_search() {
        let take = move_shown_card(Some("Library"), "Hand");
        assert!(reaches(&chain(
            effect(serde_json::json!({
                "type": "ChangeZone",
                "origin": "Library",
                "destination": "Hand",
                "target": {"type": "Any"},
            })),
            None
        )));
        let search = effect(serde_json::json!({
            "type": "SearchLibrary",
            "filter": {"type": "Any"},
        }));
        assert!(!reaches(&chain(search, Some(take))));
    }

    const GLIMPSE_OF_NATURE_TEXT: &str =
        "Whenever you cast a creature spell this turn, draw a card.";

    /// The tutor verdict for Vampiric Tutor's shape, `{B}`, on one Swamp at
    /// `phase` of the AI's turn, beside the cards `build` adds, once
    /// `adjust` has changed the built state.
    fn one_swamp_tutor_verdict(
        phase: engine::types::phase::Phase,
        build: impl FnOnce(&mut engine::game::scenario::GameScenario),
        adjust: impl FnOnce(&mut GameState),
    ) -> &'static str {
        use engine::game::scenario::{GameScenario, P0};
        use engine::types::mana::{ManaColor, ManaCostShard};

        let mut scenario = GameScenario::new();
        scenario.at_phase(phase);
        scenario.add_basic_land(P0, ManaColor::Black);
        let tutor = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Vampiric Tutor",
                true,
                "Search your library for a card, then shuffle and put that card on top. You lose 2 life.",
            )
            .with_mana_cost(ManaCost::Cost {
                shards: vec![ManaCostShard::Black],
                generic: 0,
            })
            .id();
        build(&mut scenario);
        let mut state = scenario.build().state().clone();
        adjust(&mut state);
        tutor_verdict_kind(&state, tutor)
    }

    /// Installs, as the AI's, a delayed trigger waiting on `condition` that
    /// resolves `source`'s first ability, or, with no condition, the delayed
    /// trigger that ability creates.
    fn install_delayed_trigger(
        state: &mut GameState,
        source: ObjectId,
        condition: Option<DelayedTriggerCondition>,
    ) {
        let ability = state.objects[&source].abilities[0].clone();
        let (condition, effect) = match (condition, ability.effect.as_ref()) {
            (Some(condition), _) => (condition, Box::new(ability)),
            (
                None,
                Effect::CreateDelayedTrigger {
                    condition, effect, ..
                },
            ) => (condition.clone(), effect.clone()),
            (None, _) => panic!("reach guard: the spell creates a delayed trigger"),
        };
        let resolved =
            engine::game::ability_utils::build_resolved_from_def(&effect, source, PlayerId(0));
        state.delayed_triggers.push(DelayedTrigger::new(
            condition,
            Box::new(resolved),
            PlayerId(0),
            source,
            false,
        ));
    }

    /// The verdict with Glimpse of Nature's delayed trigger installed for
    /// the AI, beside the creature cards `creatures` adds to its hand.
    fn glimpse_verdict(
        creatures: impl FnOnce(&mut engine::game::scenario::GameScenario),
    ) -> &'static str {
        use engine::game::scenario::P0;
        use engine::types::phase::Phase;

        let glimpse = std::cell::Cell::new(None);
        one_swamp_tutor_verdict(
            Phase::PreCombatMain,
            |scenario| {
                glimpse.set(Some(
                    scenario
                        .add_spell_to_graveyard(P0, "Glimpse of Nature", false)
                        .from_oracle_text(GLIMPSE_OF_NATURE_TEXT)
                        .id(),
                ));
                creatures(scenario);
            },
            |state| install_delayed_trigger(state, glimpse.get().unwrap(), None),
        )
    }

    /// CR 603.7a + CR 601.2i: Glimpse of Nature's delayed trigger draws on
    /// each creature spell the AI casts this turn. Memnite, `{0}`, is cast
    /// beside the tutor on one Swamp, so the tutored card is drawn and the
    /// hold is released. With no creature spell, or only a `{1}` one the
    /// Swamp can't pay beside the tutor, nothing sets it off and the tutor
    /// waits; its own cast is no creature spell.
    #[test]
    fn a_delayed_cast_draw_releases_the_hold_only_with_a_castable_spell() {
        use engine::game::scenario::P0;

        assert_eq!(
            glimpse_verdict(|scenario| {
                scenario
                    .add_creature_to_hand_from_oracle(P0, "Memnite", 1, 1, "")
                    .with_mana_cost(ManaCost::generic(0));
            }),
            "tutor_score"
        );
        assert_eq!(glimpse_verdict(|_| {}), "tutor_hold_for_next_draw");
        assert_eq!(
            glimpse_verdict(|scenario| {
                scenario
                    .add_creature_to_hand_from_oracle(P0, "Bear Cub", 2, 2, "")
                    .with_mana_cost(ManaCost::generic(1));
            }),
            "tutor_hold_for_next_draw"
        );
    }

    /// CR 603.2 + CR 603.3: a creature-spell draw trigger on the battlefield
    /// is set off the same way: by Memnite, and not by the tutor alone.
    #[test]
    fn a_cast_draw_trigger_needs_another_castable_spell() {
        use engine::game::scenario::P0;
        use engine::types::phase::Phase;

        let verdict = |memnite: bool| {
            one_swamp_tutor_verdict(
                Phase::PreCombatMain,
                |scenario| {
                    scenario.add_enchantment_from_oracle(
                        P0,
                        "Creature Drawer",
                        "Whenever you cast a creature spell, draw a card.",
                    );
                    if memnite {
                        scenario
                            .add_creature_to_hand_from_oracle(P0, "Memnite", 1, 1, "")
                            .with_mana_cost(ManaCost::generic(0));
                    }
                },
                |_| {},
            )
        };
        assert_eq!(verdict(true), "tutor_score");
        assert_eq!(verdict(false), "tutor_hold_for_next_draw");
    }

    /// CR 603.7a + CR 500.1: a delayed draw at the next end step releases
    /// the hold before the end step and not during it; a delayed life gain
    /// there gets no card and keeps it.
    #[test]
    fn a_delayed_end_step_draw_releases_the_hold_before_the_end_step() {
        use engine::game::scenario::P0;
        use engine::types::phase::Phase;

        let verdict = |phase: Phase, text: &str| {
            let drawer = std::cell::Cell::new(None);
            one_swamp_tutor_verdict(
                phase,
                |scenario| {
                    drawer.set(Some(
                        scenario
                            .add_spell_to_graveyard(P0, "Later Effect", false)
                            .from_oracle_text(text)
                            .id(),
                    ));
                },
                |state| {
                    install_delayed_trigger(
                        state,
                        drawer.get().unwrap(),
                        Some(DelayedTriggerCondition::AtNextPhase { phase: Phase::End }),
                    )
                },
            )
        };
        assert_eq!(verdict(Phase::PreCombatMain, "Draw a card."), "tutor_score");
        assert_eq!(
            verdict(Phase::End, "Draw a card."),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            verdict(Phase::PreCombatMain, "You gain 1 life."),
            "tutor_hold_for_next_draw"
        );
    }

    /// The verdict with a permanent of `controller`'s with `text` moved to
    /// the command zone, an emblem when `is_emblem`.
    fn command_zone_verdict(controller: PlayerId, is_emblem: bool, text: &str) -> &'static str {
        use engine::types::phase::Phase;

        let moved = std::cell::Cell::new(None);
        one_swamp_tutor_verdict(
            Phase::PreCombatMain,
            |scenario| {
                moved.set(Some(
                    scenario
                        .add_enchantment_from_oracle(controller, "Lasting Boon", text)
                        .id(),
                ));
            },
            |state| {
                let moved = moved.get().unwrap();
                state.battlefield.retain(|id| *id != moved);
                state.command_zone.push_back(moved);
                let obj = state.objects.get_mut(&moved).unwrap();
                obj.zone = Zone::Command;
                obj.is_emblem = is_emblem;
            },
        )
    }

    /// CR 114.4: an emblem of the AI's with a draw trigger still to come
    /// this turn, or a permission to cast from the top of the library,
    /// releases the hold. Another player's emblem, or an object of the AI's
    /// there that is no emblem and states no command-zone function
    /// (CR 113.6b), doesn't.
    #[test]
    fn an_emblem_that_reaches_the_top_card_releases_the_hold() {
        const END_STEP_DRAW: &str = "At the beginning of your end step, draw a card.";
        const TOP_CASTS: &str = "You may cast spells from the top of your library.";
        assert_eq!(
            command_zone_verdict(PlayerId(0), true, END_STEP_DRAW),
            "tutor_score"
        );
        assert_eq!(
            command_zone_verdict(PlayerId(0), true, TOP_CASTS),
            "tutor_score"
        );
        assert_eq!(
            command_zone_verdict(PlayerId(1), true, END_STEP_DRAW),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            command_zone_verdict(PlayerId(0), false, END_STEP_DRAW),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            command_zone_verdict(PlayerId(0), false, TOP_CASTS),
            "tutor_hold_for_next_draw"
        );
    }

    /// CR 603.2 + CR 603.2b: an opponent's Fevered Visions draws for each
    /// player at their own end step, so the AI draws the tutored card this
    /// turn and Mystical Tutor is cast now. An opponent's "At the beginning
    /// of your end step, draw a card." draws only on that opponent's turn,
    /// and the tutor is held.
    #[test]
    fn an_opponents_draw_trigger_for_each_player_releases_the_hold() {
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |stage: &dyn Fn(&mut GameScenario)| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            stage(&mut scenario);
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(
            verdict(&|scenario| {
                scenario.add_real_card(P1, "Fevered Visions", Zone::Battlefield, db);
            }),
            "tutor_score"
        );
        assert_eq!(
            verdict(&|scenario| {
                scenario.add_enchantment_from_oracle(
                    P1,
                    "Own End Step Drawer",
                    "At the beginning of your end step, draw a card.",
                );
            }),
            "tutor_hold_for_next_draw"
        );
    }

    /// CR 601.3: Maralen, Fae Ascendant's permission (here without the
    /// trigger that exiles, so the pile is recorded by hand) lets the AI cast
    /// an opponent's card exiled with it this turn, so an exiled Opt draws
    /// the tutored card and Mystical Tutor is cast now. An exiled card that
    /// draws nothing leaves the tutor held.
    #[test]
    fn an_opponents_card_under_an_exile_cast_permission_is_read() {
        use engine::game::casting::can_cast_object_now;
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |exiled_name: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let permission = scenario
                .add_creature(P0, "Exile Caster", 4, 5)
                .with_subtypes(vec!["Elf", "Faerie"])
                .from_oracle_text(
                    "Once each turn, you may cast a spell with mana value less than or equal to the number of Elves and Faeries you control from among cards exiled with Exile Caster this turn without paying its mana cost.",
                )
                .id();
            let exiled = scenario.add_real_card(P1, exiled_name, Zone::Exile, db);
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            state
                .cards_exiled_with_source_this_turn
                .insert(permission, vec![exiled]);
            assert!(
                can_cast_object_now(&state, P0, exiled),
                "reach guard: the exiled card can be cast"
            );
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(verdict("Opt"), "tutor_score");
        assert_eq!(verdict("Giant Growth"), "tutor_hold_for_next_draw");
    }

    /// CR 514.2 + CR 613.1: Maro's toughness is the number of cards in the
    /// AI's hand. Its until-end-of-turn +3/+3 ends at cleanup, but the held
    /// tutor keeps a card in hand, so Maro survives and its Paradise Mantle
    /// still makes the {U} for Mystical Tutor at the next window: the tutor
    /// is held.
    #[test]
    fn a_creature_sized_by_the_hand_survives_the_cleanup_projection() {
        use engine::game::effects::attach::attach_to;
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::{ContinuousModification, Duration};

        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
        let maro = scenario.add_real_card(P0, "Maro", Zone::Battlefield, db);
        let mantle = scenario.add_real_card(P0, "Paradise Mantle", Zone::Battlefield, db);
        let mut state = scenario.build().state().clone();
        state.active_player = P0;
        state.priority_player = P0;
        attach_to(&mut state, mantle, maro);
        state.add_transient_continuous_effect(
            maro,
            P0,
            Duration::UntilEndOfTurn,
            TargetFilter::SpecificObject { id: maro },
            vec![
                ContinuousModification::AddPower { value: 3 },
                ContinuousModification::AddToughness { value: 3 },
            ],
            None,
        );
        engine::game::layers::flush_layers(&mut state);
        assert_eq!(
            state.objects[&maro].toughness,
            Some(4),
            "reach guard: the pump is on Maro"
        );
        assert_eq!(
            tutor_verdict_kind(&state, tutor),
            "tutor_hold_for_next_draw"
        );
    }

    /// CR 514.1: with more than seven cards in hand the AI's cleanup step
    /// pauses for a discard, which the projection doesn't choose, so Mystical
    /// Tutor is cast now. With seven, cleanup runs through and the tutor is
    /// held for the next window.
    #[test]
    fn a_cleanup_discard_casts_the_tutor_now() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |hand_size: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            for index in 1..hand_size {
                scenario.add_card_to_hand(P0, &format!("Spare Card {index}"));
            }
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(verdict(9), "tutor_score");
        assert_eq!(verdict(7), "tutor_hold_for_next_draw");
    }

    /// CR 117.1d + CR 601.2g: Graven Cairns' "{B/R}, {T}" mana ability costs
    /// mana, so when a cost can't be paid automatically the engine tries
    /// paying it through each other mana source activating it, a state copy
    /// for each route and each choice along it. An unpayable flashback draw
    /// beside twelve Swamps and four Cairns would copy the state past the
    /// hold's budget, so no engine read is made and Mystical Tutor is cast
    /// now. Without the Cairns the draw is read, can't be paid, and the tutor
    /// is held.
    #[test]
    fn a_mana_ability_that_costs_mana_stands_the_hold_down_before_any_read() {
        use engine::game::perf_counters::take_cost_snapshot;
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::QuantityExpr;
        use engine::types::keywords::FlashbackCost;
        use engine::types::mana::{ManaColor, ManaCostShard};

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |cairns: usize| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            for _ in 0..12 {
                scenario.add_basic_land(P0, ManaColor::Black);
            }
            for _ in 0..cairns {
                scenario.add_real_card(P0, "Graven Cairns", Zone::Battlefield, db);
            }
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let blue_draw = ManaCost::Cost {
                shards: vec![ManaCostShard::Blue, ManaCostShard::Blue],
                generic: 2,
            };
            let draw = scenario
                .add_spell_to_graveyard(P0, "Unpayable Draw", true)
                .with_ability(Effect::Draw {
                    count: QuantityExpr::Fixed { value: 1 },
                    target: TargetFilter::Controller,
                })
                .with_mana_cost(blue_draw.clone())
                .with_keyword(Keyword::Flashback(FlashbackCost::Mana(blue_draw)))
                .id();
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            let unbounded_before = take_cost_snapshot().state_copies;
            assert!(
                !can_cast_object_now(&state, P0, draw),
                "reach guard: one Island can't pay for the flashback"
            );
            let unbounded = take_cost_snapshot().state_copies - unbounded_before;
            let charged_before = super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get);
            let made_before = take_cost_snapshot().state_copies;
            let kind = tutor_verdict_kind(&state, tutor);
            let made = take_cost_snapshot().state_copies - made_before;
            let charged =
                super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get) - charged_before;
            (kind, unbounded, made, charged)
        };
        let (kind, _, made, charged) = verdict(0);
        assert_eq!(kind, "tutor_hold_for_next_draw");
        assert!(made <= u64::from(charged), "{made} made, {charged} charged");
        let (kind, unbounded, made, charged) = verdict(4);
        assert_eq!(kind, "tutor_score");
        assert!(
            unbounded > u64::from(MAX_TUTOR_STATE_CLONES),
            "reach guard: the engine's read alone would copy the state {unbounded} times"
        );
        assert!(made <= u64::from(charged), "{made} made, {charged} charged");
        assert!(made < unbounded);
    }

    /// CR 702.132a + CR 613.1f: with assist granted to Mystical Tutor in hand
    /// until the AI's next turn, the engine's read of whether it can be cast at the
    /// window would probe each player who may help pay, which the hold
    /// doesn't bound, so it isn't asked and the tutor is cast now. Without
    /// the grant the tutor is held.
    #[test]
    fn a_granted_assist_is_not_read() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::{ContinuousModification, Duration, PlayerScope};
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |granted: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            if granted {
                state.add_transient_continuous_effect(
                    tutor,
                    P0,
                    Duration::UntilNextTurnOf {
                        player: PlayerScope::Controller,
                    },
                    TargetFilter::SpecificObject { id: tutor },
                    vec![ContinuousModification::AddKeyword {
                        keyword: Keyword::Assist,
                    }],
                    None,
                );
                assert!(
                    object_has_effective_keyword_kind(&state, tutor, KeywordKind::Assist),
                    "reach guard: the tutor has assist"
                );
            }
            assert_eq!(
                cast_read_copies(&state, P0, &state.objects[&tutor]).is_none(),
                granted,
                "an engine read of a card with assist is not bounded"
            );
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(verdict(false), "tutor_hold_for_next_draw");
        assert_eq!(verdict(true), "tutor_score");
    }

    /// CR 608.2c + CR 700.2: an opponent's end-step trigger whose modes only
    /// gain life is read mode by mode, each counted as it is queued. With a
    /// few modes none draws and the tutor is held; with more modes than the
    /// scan reads, the walk stops at the cap and the trigger is taken to
    /// draw, so the tutor is cast now.
    #[test]
    fn a_wide_modal_opponent_trigger_stops_at_the_scan_cap() {
        use engine::game::scenario::{P0, P1};

        let verdict = |modes: usize| {
            let mut gains = None;
            let (mut state, tutor) = top_tutor_board_with(Phase::PreCombatMain, P0, false, |s| {
                gains = Some(
                    s.add_enchantment_from_oracle(
                        P1,
                        "End Step Gains",
                        "At the beginning of each end step, you gain 1 life.",
                    )
                    .id(),
                );
            });
            let gains = gains.expect("staged");
            let triggers = std::sync::Arc::make_mut(
                &mut state.objects.get_mut(&gains).unwrap().trigger_definitions.0,
            );
            let execute = triggers[0]
                .definition
                .execute
                .as_deref_mut()
                .expect("the trigger has an effect");
            let mode = execute.clone();
            execute.mode_abilities = std::iter::repeat_n(mode, modes).collect();
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(verdict(4), "tutor_hold_for_next_draw");
        assert_eq!(verdict(MAX_DRAW_SCAN_OBJECTS + 1), "tutor_score");
    }

    /// CR 514.3a: a 0/0 creature of the AI's alive only through an
    /// until-end-of-turn +1/+1 dies to a state-based action in this turn's
    /// cleanup step, so players get priority in it. The hold doesn't play
    /// that out, and Mystical Tutor is cast now. A 1/1 with the same pump
    /// leaves cleanup quiet, and the tutor is held.
    #[test]
    fn a_cleanup_state_based_action_casts_the_tutor_now() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::{ContinuousModification, Duration};
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |toughness: i32| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let creature = scenario
                .add_creature(P0, "Pumped", toughness, toughness)
                .id();
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            state.add_transient_continuous_effect(
                creature,
                P0,
                Duration::UntilEndOfTurn,
                TargetFilter::SpecificObject { id: creature },
                vec![
                    ContinuousModification::AddPower { value: 1 },
                    ContinuousModification::AddToughness { value: 1 },
                ],
                None,
            );
            engine::game::layers::flush_layers(&mut state);
            assert_eq!(
                state.objects[&creature].toughness,
                Some(toughness + 1),
                "reach guard: the pump is on the creature"
            );
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(verdict(0), "tutor_score");
        assert_eq!(verdict(1), "tutor_hold_for_next_draw");
    }

    /// CR 601.3 + CR 611.2a: The Great Work's third chapter lets its
    /// controller cast instant and sorcery spells from any graveyard until
    /// end of turn, a grant to the player rather than a static in play. With
    /// it, an opponent's Opt in their graveyard draws the tutored card and
    /// Mystical Tutor is cast now; Giant Growth draws nothing and the tutor
    /// is held.
    #[test]
    fn a_granted_any_graveyard_permission_reads_other_graveyards() {
        use engine::game::casting::can_cast_object_now;
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::{ContinuousModification, Duration};
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let grant = db
            .get_face_by_name("The Great Work")
            .expect("in the fixture")
            .triggers
            .iter()
            .filter_map(|trigger| trigger.execute.as_deref())
            .find_map(|ability| match &*ability.effect {
                Effect::GenericEffect {
                    static_abilities, ..
                } => static_abilities
                    .iter()
                    .flat_map(|definition| definition.modifications.iter())
                    .find(|modification| {
                        matches!(
                            modification,
                            ContinuousModification::GrantStaticAbility { .. }
                        )
                    })
                    .cloned(),
                _ => None,
            })
            .expect("the third chapter grants a static");
        let verdict = |name: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            // A Forest and a creature for Giant Growth.
            scenario.add_basic_land(P0, ManaColor::Green);
            scenario.add_creature(P0, "Bear", 2, 2);
            let card = scenario.add_real_card(P1, name, Zone::Graveyard, db);
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            state.add_transient_continuous_effect(
                tutor,
                P0,
                Duration::UntilEndOfTurn,
                TargetFilter::SpecificPlayer { id: P0 },
                vec![grant.clone()],
                None,
            );
            assert!(
                can_cast_object_now(&state, P0, card),
                "reach guard: the opponent's card can be cast"
            );
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(verdict("Opt"), "tutor_score");
        assert_eq!(verdict("Giant Growth"), "tutor_hold_for_next_draw");
    }

    /// CR 508.3b + CR 603.2: an opponent's Curse of Verbosity on themself
    /// makes each opponent attacking them draw (its trigger, on an
    /// enchantment of theirs attached to them). In the AI's precombat main
    /// phase with a creature that can attack, the AI may draw the tutored
    /// card this turn, so Mystical Tutor is cast now. After combat, or with
    /// no creature to attack with, it is held.
    #[test]
    fn an_opponents_attack_draw_trigger_releases_the_hold() {
        use engine::game::effects::attach::attach_to_player;
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |phase: Phase, attacker: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(phase);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            // Its trigger, on an enchantment attached to its controller once
            // in play, so no attachment choice is asked on entering.
            let curse = scenario
                .add_enchantment_from_oracle(
                    P1,
                    "Curse of Verbosity",
                    "Whenever enchanted player is attacked, you draw a card. Each opponent attacking that player does the same.",
                )
                .id();
            let bear = attacker.then(|| scenario.add_creature(P0, "Bear", 2, 2).id());
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            attach_to_player(&mut state, curse, P1);
            if let Some(bear) = bear {
                assert_eq!(
                    attacker_declaration_pending_for(&state, bear),
                    phase == Phase::PreCombatMain,
                    "reach guard: the creature can attack only before combat"
                );
            }
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(verdict(Phase::PreCombatMain, true), "tutor_score");
        assert_eq!(
            verdict(Phase::PostCombatMain, true),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(
            verdict(Phase::PreCombatMain, false),
            "tutor_hold_for_next_draw"
        );
    }

    /// CR 305.7 + CR 514.2: Graven Cairns made Islands until end of turn have
    /// only the Island's mana ability now, so the board passes the hold's
    /// filter-land read, and Mystical Tutor is paid from one of them. In the
    /// window, after this turn's cleanup, they are filter lands again, and the
    /// engine's read of the tutor there would try paying it through them,
    /// past the hold's charge. So the window's board is read again before the
    /// engine is asked: the tutor is cast now, and the engine makes no more
    /// copies than the hold charged.
    #[test]
    fn a_filter_ability_returning_at_cleanup_is_read_before_the_window() {
        use engine::game::perf_counters::take_cost_snapshot;
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::{BasicLandType, ContinuousModification, Duration};
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for _ in 0..12 {
            scenario.add_basic_land(P0, ManaColor::Black);
        }
        let cairns: Vec<ObjectId> = (0..4)
            .map(|_| scenario.add_real_card(P0, "Graven Cairns", Zone::Battlefield, db))
            .collect();
        let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
        let mut state = scenario.build().state().clone();
        state.active_player = P0;
        state.priority_player = P0;
        for &land in &cairns {
            state.add_transient_continuous_effect(
                land,
                P0,
                Duration::UntilEndOfTurn,
                TargetFilter::SpecificObject { id: land },
                vec![ContinuousModification::SetBasicLandType {
                    land_type: BasicLandType::Island,
                }],
                None,
            );
        }
        engine::game::layers::flush_layers(&mut state);
        assert!(
            !controls_mana_paid_mana_ability(&state, P0),
            "reach guard: as Islands the lands have no filter ability now"
        );
        assert!(
            can_cast_object_now(&state, P0, tutor),
            "reach guard: an Island pays for the tutor now"
        );
        let mut after_cleanup = state.clone();
        assert!(end_this_turn(&mut after_cleanup));
        assert!(
            controls_mana_paid_mana_ability(&after_cleanup, P0),
            "reach guard: after cleanup the filter abilities are back"
        );
        after_cleanup.phase = Phase::End;
        let unbounded_before = take_cost_snapshot().state_copies;
        let _ = can_cast_object_now(&after_cleanup, P0, tutor);
        let unbounded = take_cost_snapshot().state_copies - unbounded_before;
        assert!(
            unbounded > u64::from(MAX_TUTOR_STATE_CLONES),
            "reach guard: the engine's read after cleanup copies the state {unbounded} times"
        );

        let charged_before = super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get);
        let made_before = take_cost_snapshot().state_copies;
        let kind = tutor_verdict_kind(&state, tutor);
        let made = take_cost_snapshot().state_copies - made_before;
        let charged =
            super::super::ritual_sink::STATE_COPIES.with(std::cell::Cell::get) - charged_before;
        assert_eq!(kind, "tutor_score");
        assert!(made <= u64::from(charged), "{made} made, {charged} charged");
        assert!(made < unbounded);
    }

    /// CR 508.3d + CR 508.3f + CR 603.2: an opponent's Coveted Jewel ("one or
    /// more creatures an opponent controls attack you and aren't blocked,
    /// that player draws three cards") makes the AI draw when it attacks. In
    /// the AI's precombat main phase with a creature that can attack,
    /// Mystical Tutor is cast now; after combat or with no creature to attack
    /// with, it is held. A trigger the engine scopes to its controller's own
    /// turn can't fire in the AI's, so it holds too.
    ///
    /// Firemane Commando ("whenever another player attacks with two or more
    /// creatures, they draw a card if none of those creatures attacked you")
    /// makes the AI draw only when it attacks with two creatures and none of
    /// them attacks the Commando's controller: with a third player to attack,
    /// two creatures that can attack cast the tutor now, and one holds it. In
    /// a two-player game every attacker attacks the Commando's controller, so
    /// it holds, unless the AI controls a Siege the opponent protects: the AI
    /// can attack that battle (CR 310.9b), so the tutor is cast now.
    #[test]
    fn an_opponents_you_attack_draw_trigger_releases_the_hold() {
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::{ChosenAttribute, TriggerConstraint};
        use engine::types::mana::ManaColor;

        #[derive(Clone, Copy)]
        struct Board {
            players: u8,
            phase: Phase,
            attackers: usize,
            own_turn_only: bool,
            siege: bool,
        }
        const BOARD: Board = Board {
            players: 2,
            phase: Phase::PreCombatMain,
            attackers: 1,
            own_turn_only: false,
            siege: false,
        };
        let db = crate::test_support::shared_integration_card_db();
        let verdict = |card: &str, board: Board| {
            let mut scenario = GameScenario::new_n_player(board.players, 42);
            scenario.at_phase(board.phase);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let source = scenario.add_real_card(P1, card, Zone::Battlefield, db);
            let battle = board
                .siege
                .then(|| scenario.add_real_card(P0, "Invasion of Zendikar", Zone::Battlefield, db));
            let bears: Vec<ObjectId> = (0..board.attackers)
                .map(|_| scenario.add_creature(P0, "Bear", 2, 2).id())
                .collect();
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            let obj = state.objects.get_mut(&source).unwrap();
            assert!(
                obj.trigger_definitions
                    .iter_unchecked()
                    .any(|entry| matches!(
                        entry.definition.mode,
                        TriggerMode::YouAttack | TriggerMode::YouAttackUnblocked
                    )),
                "reach guard: {card} has an attack trigger"
            );
            if board.own_turn_only {
                for entry in std::sync::Arc::make_mut(&mut obj.trigger_definitions.0) {
                    entry.definition.constraint = Some(TriggerConstraint::OnlyDuringYourTurn);
                }
            }
            for &bear in &bears {
                assert_eq!(
                    attacker_declaration_pending_for(&state, bear),
                    board.phase == Phase::PreCombatMain,
                    "reach guard: the creature can attack only before combat"
                );
            }
            if let Some(battle) = battle {
                let obj = state.objects.get_mut(&battle).unwrap();
                obj.chosen_attributes
                    .retain(|attribute| !matches!(attribute, ChosenAttribute::Player(_)));
                obj.chosen_attributes.push(ChosenAttribute::Player(P1));
                assert_eq!(
                    get_valid_attack_targets(&state),
                    [AttackTarget::Player(P1), AttackTarget::Battle(battle)],
                    "reach guard: the AI can attack its own Siege"
                );
            }
            tutor_verdict_kind(&state, tutor)
        };
        const SCORE: &str = "tutor_score";
        const HOLD: &str = "tutor_hold_for_next_draw";
        let jewel = "Coveted Jewel";
        assert_eq!(verdict(jewel, BOARD), SCORE);
        let after_combat = Board {
            phase: Phase::PostCombatMain,
            ..BOARD
        };
        assert_eq!(verdict(jewel, after_combat), HOLD);
        assert_eq!(
            verdict(
                jewel,
                Board {
                    attackers: 0,
                    ..BOARD
                }
            ),
            HOLD
        );
        let own_turn_only = Board {
            own_turn_only: true,
            ..BOARD
        };
        assert_eq!(verdict(jewel, own_turn_only), HOLD);

        let commando = "Firemane Commando";
        let three_players = Board {
            players: 3,
            attackers: 2,
            ..BOARD
        };
        assert_eq!(verdict(commando, three_players), SCORE);
        assert_eq!(
            verdict(
                commando,
                Board {
                    attackers: 1,
                    ..three_players
                }
            ),
            HOLD
        );
        assert_eq!(
            verdict(
                commando,
                Board {
                    phase: Phase::PostCombatMain,
                    ..three_players
                }
            ),
            HOLD
        );
        assert_eq!(
            verdict(
                commando,
                Board {
                    own_turn_only: true,
                    ..three_players
                }
            ),
            HOLD
        );
        let two_players = Board {
            attackers: 2,
            ..BOARD
        };
        assert_eq!(verdict(commando, two_players), HOLD);
        assert_eq!(
            verdict(
                commando,
                Board {
                    siege: true,
                    ..two_players
                }
            ),
            SCORE
        );
    }

    /// CR 509.1a + CR 603.2: an opponent's Howling Golem ("whenever this
    /// creature attacks or blocks, each player draws a card") can block a
    /// creature the AI attacks with, and the AI then draws. In the AI's
    /// precombat main phase with a creature that can attack, Mystical Tutor
    /// is cast now; after combat, or with nothing to attack with, it is held.
    /// A tapped Golem of the opponent's can't block (CR 509.1a), so it holds.
    /// The AI's own Golem only attacks in the AI's turn: it casts the tutor
    /// now while it can attack, and holds it once it is tapped.
    #[test]
    fn an_opponents_block_draw_trigger_releases_the_hold() {
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;

        const GOLEM: &str = "Whenever this creature attacks or blocks, each player draws a card.";
        let db = crate::test_support::shared_integration_card_db();
        let verdict = |golem_owner: PlayerId, phase: Phase, attacker: bool, golem_tapped: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(phase);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let golem = scenario
                .add_creature_from_oracle(golem_owner, "Howling Golem", 2, 2, GOLEM)
                .id();
            if attacker {
                scenario.add_creature(P0, "Bear", 2, 2);
            }
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            state.objects.get_mut(&golem).unwrap().tapped = golem_tapped;
            assert!(
                state.objects[&golem]
                    .trigger_definitions
                    .iter_unchecked()
                    .any(|entry| entry.definition.mode == TriggerMode::AttacksOrBlocks),
                "reach guard: an attacks-or-blocks trigger"
            );
            tutor_verdict_kind(&state, tutor)
        };
        const SCORE: &str = "tutor_score";
        const HOLD: &str = "tutor_hold_for_next_draw";
        assert_eq!(verdict(P1, Phase::PreCombatMain, true, false), SCORE);
        assert_eq!(verdict(P1, Phase::PostCombatMain, true, false), HOLD);
        assert_eq!(verdict(P1, Phase::PreCombatMain, false, false), HOLD);
        assert_eq!(verdict(P1, Phase::PreCombatMain, true, true), HOLD);
        assert_eq!(verdict(P0, Phase::PreCombatMain, false, false), SCORE);
        assert_eq!(verdict(P0, Phase::PreCombatMain, true, true), HOLD);
    }

    /// CR 510.1d + CR 603.2: an opponent's Diviner Spirit ("whenever this
    /// creature deals combat damage to a player, you and that player each
    /// draw that many cards") can deal combat damage in the AI's turn only by
    /// blocking, and then only to an attacking creature, so its trigger
    /// can't make the AI draw this turn: Mystical Tutor is held beside a
    /// creature of the AI's that can attack. So it is when the recipient is
    /// an opponent or a stated player. The same trigger set off by combat
    /// damage to anything could fire as it blocks, so it releases the hold
    /// while the AI can attack, and not when the Spirit is tapped and can't
    /// block (CR 509.1a).
    #[test]
    fn an_opponents_creature_dealing_combat_damage_to_a_player_holds_in_the_ais_turn() {
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |recipient: Option<TargetFilter>, attacker: bool, tapped: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let spirit = scenario.add_real_card(P1, "Diviner Spirit", Zone::Battlefield, db);
            if attacker {
                scenario.add_creature(P0, "Bear", 2, 2);
            }
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            let obj = state.objects.get_mut(&spirit).unwrap();
            obj.tapped = tapped;
            for entry in std::sync::Arc::make_mut(&mut obj.trigger_definitions.0) {
                assert!(
                    entry.definition.mode == TriggerMode::DamageDone
                        && matches!(entry.definition.valid_source, Some(TargetFilter::SelfRef))
                        && matches!(entry.definition.valid_target, Some(TargetFilter::Player)),
                    "reach guard: its own combat damage to a player"
                );
                entry.definition.valid_target = recipient.clone();
            }
            tutor_verdict_kind(&state, tutor)
        };
        const SCORE: &str = "tutor_score";
        const HOLD: &str = "tutor_hold_for_next_draw";
        assert_eq!(verdict(Some(TargetFilter::Player), true, false), HOLD);
        assert_eq!(verdict(Some(TargetFilter::Opponent), true, false), HOLD);
        assert_eq!(
            verdict(Some(TargetFilter::SpecificPlayer { id: P0 }), true, false),
            HOLD
        );
        assert_eq!(verdict(None, true, false), SCORE);
        assert_eq!(verdict(None, false, false), HOLD);
        assert_eq!(verdict(None, true, true), HOLD);
    }

    /// CR 507.1 + CR 509.1a: in the beginning of combat step the engine has
    /// begun an empty combat, with no attackers and so no defending player
    /// yet. An opponent's untapped Howling Golem can still block a creature
    /// the AI attacks with, so Mystical Tutor is cast now; a tapped one
    /// can't, so it is held. So is one that "can't block" or "can't attack
    /// or block" (CR 509.1b), or that is detained (CR 701.35a). Reading the
    /// Golem as a blocker copies no state.
    #[test]
    fn a_blocker_is_read_before_attackers_in_the_beginning_of_combat() {
        use engine::game::combat::CombatState;
        use engine::game::perf_counters::take_cost_snapshot;
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Golem {
            Free,
            Tapped,
            CantBlock,
            CantAttackOrBlock,
            Detained,
        }
        const GOLEM: &str = "Whenever this creature attacks or blocks, each player draws a card.";
        let db = crate::test_support::shared_integration_card_db();
        let verdict = |golem_kind: Golem| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::BeginCombat);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let text = match golem_kind {
                Golem::CantBlock => format!("This creature can't block.\n{GOLEM}"),
                Golem::CantAttackOrBlock => {
                    format!("This creature can't attack or block.\n{GOLEM}")
                }
                Golem::Free | Golem::Tapped | Golem::Detained => GOLEM.to_string(),
            };
            let golem = scenario
                .add_creature_from_oracle(P1, "Howling Golem", 2, 2, &text)
                .id();
            let bear = scenario.add_creature(P0, "Bear", 2, 2).id();
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            state.combat = Some(CombatState::default());
            let obj = state.objects.get_mut(&golem).unwrap();
            obj.tapped = golem_kind == Golem::Tapped;
            if golem_kind == Golem::Detained {
                obj.detained_by.insert(P0);
            }
            assert!(
                attacker_declaration_pending_for(&state, bear),
                "reach guard: the Bear can still attack"
            );
            assert!(
                get_valid_blocker_ids(&state).is_empty(),
                "reach guard: the engine lists no blocker before attackers are declared"
            );
            let restricted = matches!(
                blocker_constraints_for_player(&state, P1, &HashMap::new()).get(&golem),
                Some(CombatRequirement::CantBlock { .. })
            );
            assert_eq!(
                restricted,
                matches!(golem_kind, Golem::CantBlock | Golem::CantAttackOrBlock),
                "reach guard: the engine's can't-block restriction"
            );
            let copies_before = take_cost_snapshot().state_copies;
            let can_block = in_tutor_context(&state, tutor, |ctx| {
                LaterThisTurn::new(ctx).can_block(golem)
            });
            assert_eq!(
                take_cost_snapshot().state_copies,
                copies_before,
                "the blocker read copies no state"
            );
            assert_eq!(can_block, golem_kind == Golem::Free);
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(verdict(Golem::Free), "tutor_score");
        for golem in [
            Golem::Tapped,
            Golem::CantBlock,
            Golem::CantAttackOrBlock,
            Golem::Detained,
        ] {
            assert_eq!(verdict(golem), "tutor_hold_for_next_draw", "{golem:?}");
        }
    }

    /// CR 608.2c: a top-of-library tutor's instructions are read through its
    /// "otherwise" branches and its modes too. One that makes an opponent
    /// lose life there, or puts a card on the bottom of the library beside
    /// the top, does more than its search, so it is cast now; the plain
    /// tutor is held. The walk counts each instruction before it is queued:
    /// padded with inert shuffles to 512 it is still read and held, and a
    /// mode or follow-up past that leaves it unread, so it is cast now.
    #[test]
    fn a_tutors_branches_and_modes_are_read_within_the_cap() {
        use engine::types::phase::Phase;

        #[derive(Clone, Copy, Debug)]
        enum Change {
            None,
            ElseDrain,
            ModeDrain,
            BottomPut,
            WideModes(usize),
            DeepChain(usize),
        }
        let verdict = |change: Change| {
            let (mut state, tutor) = top_tutor_board(Phase::PreCombatMain, PlayerId(0), false);
            let abilities = Arc::make_mut(&mut state.objects.get_mut(&tutor).unwrap().abilities);
            let root = &mut abilities[0];
            let mut chain = Vec::new();
            let mut node = Some(&*root);
            while let Some(current) = node {
                chain.push((*current.effect).clone());
                node = current.sub_ability.as_deref();
            }
            let shuffle = chain
                .iter()
                .find(|effect| matches!(effect, Effect::Shuffle { .. }))
                .expect("reach guard: the tutor shuffles")
                .clone();
            let put = chain
                .iter()
                .find(|effect| matches!(effect, Effect::PutAtLibraryPosition { .. }))
                .expect("reach guard: the tutor puts the card on top")
                .clone();
            let spell = |effect: Effect| AbilityDefinition::new(AbilityKind::Spell, effect);
            let drain = Effect::LoseLife {
                amount: QuantityExpr::Fixed { value: 1 },
                target: Some(TargetFilter::Opponent),
            };
            match change {
                Change::None => {}
                Change::ElseDrain => root.else_ability = Some(Box::new(spell(drain))),
                Change::ModeDrain => root.mode_abilities.push(spell(drain)),
                Change::BottomPut => {
                    let mut bottom = put;
                    if let Effect::PutAtLibraryPosition { position, .. } = &mut bottom {
                        *position = LibraryPosition::Bottom;
                    }
                    root.else_ability = Some(Box::new(spell(bottom)));
                }
                Change::WideModes(modes) => {
                    root.mode_abilities = vec![spell(shuffle); modes];
                }
                Change::DeepChain(depth) => {
                    let mut tail: Option<Box<AbilityDefinition>> = None;
                    for _ in 0..depth {
                        let mut next = spell(shuffle.clone());
                        next.sub_ability = tail;
                        tail = Some(Box::new(next));
                    }
                    root.else_ability = tail;
                }
            }
            let read = in_tutor_context(&state, tutor, |ctx| {
                spell_instructions_within(ctx, &state.objects[&tutor]).map(|i| i.len())
            });
            (read, tutor_verdict_kind(&state, tutor))
        };
        const SCORE: &str = "tutor_score";
        const HOLD: &str = "tutor_hold_for_next_draw";
        let (read, plain) = verdict(Change::None);
        let nodes = read.expect("the plain tutor is read");
        assert_eq!(plain, HOLD);
        assert_eq!(verdict(Change::ElseDrain).1, SCORE);
        assert_eq!(verdict(Change::ModeDrain).1, SCORE);
        assert_eq!(verdict(Change::BottomPut).1, SCORE);
        let room = MAX_RESOLVED_DRAW_NODES - nodes;
        assert_eq!(
            verdict(Change::WideModes(room)),
            (Some(MAX_RESOLVED_DRAW_NODES), HOLD)
        );
        assert_eq!(verdict(Change::WideModes(room + 1)), (None, SCORE));
        // Cloning and dropping a chain this deep recurses once per node, more
        // than a test thread's default stack holds in a debug build.
        let deep = |depth: usize| {
            std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .stack_size(256 << 20)
                    .spawn_scoped(scope, || verdict(Change::DeepChain(depth)))
                    .expect("spawns")
                    .join()
                    .expect("joins")
            })
        };
        assert_eq!(deep(room), (Some(MAX_RESOLVED_DRAW_NODES), HOLD));
        assert_eq!(deep(room + 1), (None, SCORE));
    }

    /// The life-loss read spends one unit per object, definition and node it
    /// reads, up to [`MAX_LIFE_READ_NODES`]: a hundred creatures of the AI's
    /// with two statics that read no life are read through (no payoff), two
    /// hundred are past it and taken to pay off. Out of time, it is taken to
    /// pay off as well. Condition and quantity trees are read within the
    /// budget too ([`assert_condition_trees_are_read_within_the_budget`]).
    #[test]
    fn the_life_loss_read_stands_down_past_its_budget_or_out_of_time() {
        use engine::game::scenario::P0;
        use engine::types::phase::Phase;

        const TEXT: &str = "This creature can't block.\nThis creature can't be blocked.";
        let board = |creatures: usize| {
            top_tutor_board_with(Phase::PreCombatMain, P0, false, |scenario| {
                for _ in 0..creatures {
                    scenario.add_creature_from_oracle(P0, "Wall", 0, 4, TEXT);
                }
            })
        };
        let (state, tutor) = board(100);
        let statics = state
            .battlefield
            .iter()
            .map(|id| {
                state.objects[id]
                    .static_definitions
                    .iter_unchecked()
                    .count()
            })
            .max();
        assert_eq!(statics, Some(2), "reach guard: two statics each");
        assert!(!in_tutor_context(&state, tutor, life_loss_pays_off));
        assert!(in_tutor_context_by(
            &state,
            tutor,
            engine::util::Deadline::after(0),
            life_loss_pays_off
        ));
        let (state, tutor) = board(200);
        assert!(in_tutor_context(&state, tutor, life_loss_pays_off));
        assert_condition_trees_are_read_within_the_budget(&state, tutor);
    }

    /// Condition and quantity trees with no life read: `nodes` nodes in all,
    /// one combinator over leaves (`wide`), or wrappers around one leaf.
    fn trigger_tree(nodes: usize, wide: bool) -> TriggerCondition {
        let leaf = TriggerCondition::AttackedThisTurn;
        if wide {
            return TriggerCondition::And {
                conditions: vec![leaf; nodes - 1],
            };
        }
        (1..nodes).fold(leaf, |inner, depth| match depth % 3 {
            0 => TriggerCondition::Not {
                condition: Box::new(inner),
            },
            1 => TriggerCondition::EventTime {
                condition: Box::new(inner),
            },
            _ => TriggerCondition::Or {
                conditions: vec![inner],
            },
        })
    }

    fn ability_tree(nodes: usize, wide: bool) -> AbilityCondition {
        let leaf = AbilityCondition::IsYourTurn;
        if wide {
            return AbilityCondition::Or {
                conditions: vec![leaf; nodes - 1],
            };
        }
        (1..nodes).fold(leaf, |inner, depth| match depth % 3 {
            0 => AbilityCondition::Not {
                condition: Box::new(inner),
            },
            1 => AbilityCondition::ConditionInstead {
                inner: Box::new(inner),
            },
            _ => AbilityCondition::And {
                conditions: vec![inner],
            },
        })
    }

    fn static_tree(nodes: usize, wide: bool) -> StaticCondition {
        let leaf = StaticCondition::SourceIsAttacking;
        if wide {
            return StaticCondition::And {
                conditions: vec![leaf; nodes - 1],
            };
        }
        (1..nodes).fold(leaf, |inner, depth| match depth % 2 {
            0 => StaticCondition::Not {
                condition: Box::new(inner),
            },
            _ => StaticCondition::Or {
                conditions: vec![inner],
            },
        })
    }

    fn quantity_tree(nodes: usize, wide: bool) -> QuantityExpr {
        let leaf = QuantityExpr::Fixed { value: 1 };
        if wide {
            return QuantityExpr::Sum {
                exprs: vec![leaf; nodes - 1],
            };
        }
        (1..nodes).fold(leaf, |inner, depth| {
            let inner = Box::new(inner);
            match depth % 6 {
                0 => QuantityExpr::Offset { inner, offset: 1 },
                1 => QuantityExpr::ClampMin { inner, minimum: 0 },
                2 => QuantityExpr::Multiply { factor: 2, inner },
                3 => QuantityExpr::UpTo { max: inner },
                4 => QuantityExpr::Power {
                    base: 2,
                    exponent: inner,
                },
                _ => QuantityExpr::Max {
                    exprs: vec![*inner],
                },
            }
        })
    }

    /// Every node of a condition or quantity tree takes a unit of the life
    /// read's budget, combinators, wrappers and fixed operands included: a
    /// tree of [`MAX_LIFE_READ_NODES`] nodes with no life read is read
    /// through, one node more is taken to read life. So is one read out of
    /// time. A life read at the far end of a tree within the budget is
    /// found. A trigger, activated ability or static carrying a tree past
    /// the budget is taken to read life; with a small one it is not.
    fn assert_condition_trees_are_read_within_the_budget(state: &GameState, tutor: ObjectId) {
        let reads = |node: LifeReadNode<'_>| {
            in_tutor_context(state, tutor, |ctx| {
                tree_reads_life(node, &LifeReadBudget::new(ctx))
            })
        };
        for wide in [true, false] {
            for nodes in [MAX_LIFE_READ_NODES, MAX_LIFE_READ_NODES + 1] {
                let past = nodes > MAX_LIFE_READ_NODES;
                let trigger = trigger_tree(nodes, wide);
                let ability = ability_tree(nodes, wide);
                let condition = static_tree(nodes, wide);
                let quantity = quantity_tree(nodes, wide);
                for (kind, node) in [
                    ("trigger", LifeReadNode::Trigger(&trigger)),
                    ("ability", LifeReadNode::Ability(&ability)),
                    ("static", LifeReadNode::Static(&condition)),
                    ("quantity", LifeReadNode::Quantity(&quantity)),
                ] {
                    assert_eq!(reads(node), past, "{kind}, wide {wide}, {nodes} nodes");
                }
            }
        }
        let small = quantity_tree(8, false);
        assert!(in_tutor_context_by(
            state,
            tutor,
            engine::util::Deadline::after(0),
            |ctx| tree_reads_life(LifeReadNode::Quantity(&small), &LifeReadBudget::new(ctx))
        ));
        let mut life = quantity_tree(MAX_LIFE_READ_NODES, true);
        if let QuantityExpr::Sum { exprs } = &mut life {
            exprs[0] = QuantityExpr::Ref {
                qty: QuantityRef::LifeAboveStarting,
            };
        }
        assert!(reads(LifeReadNode::Quantity(&life)));

        let definitions_read = |nodes: usize| {
            let mut trigger = TriggerDefinition::new(TriggerMode::ChangesZone);
            trigger.condition = Some(trigger_tree(nodes, false));
            let mut activated = AbilityDefinition::new(
                AbilityKind::Activated,
                Effect::Shuffle {
                    target: TargetFilter::Controller,
                },
            );
            activated.condition = Some(ability_tree(nodes, false));
            let mut power = StaticDefinition::new(StaticMode::Continuous);
            power.modifications = vec![ContinuousModification::AddDynamicPower {
                value: quantity_tree(nodes, false),
            }];
            let mut conditional = StaticDefinition::new(StaticMode::Continuous);
            conditional.condition = Some(static_tree(nodes, false));
            in_tutor_context(state, tutor, |ctx| {
                let fresh = || LifeReadBudget::new(ctx);
                [
                    trigger_reads_life(state, &trigger, ctx.ai_player, &fresh()),
                    activation_reads_life(&activated, &fresh()),
                    static_reads_life(&power, &fresh()),
                    static_reads_life(&conditional, &fresh()),
                ]
            })
        };
        assert_eq!(definitions_read(8), [false; 4]);
        assert_eq!(definitions_read(600), [true; 4]);
    }

    /// CR 119.3 + CR 608.2c: Vampiric Tutor's "you lose 2 life" pays off
    /// beside a permanent of the AI's that reads its life total (Death's
    /// Shadow, "gets -X/-X, where X is your life total", CR 613.4c) or a
    /// trigger on its losing life (Vilis, Broker of Blood), so the tutor is
    /// cast now; beside a plain creature it is held. So it is beside
    /// Exquisite Blood, whose trigger is set off only by an opponent losing
    /// life (CR 102.3). A top-of-library tutor with another instruction
    /// (gaining life) is cast now too.
    #[test]
    fn a_tutor_that_pays_off_as_it_resolves_is_not_held() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::{ManaColor, ManaCostShard};

        #[derive(Clone, Copy, Debug)]
        enum Tutor {
            Vampiric,
            GainingLife,
        }
        let db = crate::test_support::shared_integration_card_db();
        let verdict = |tutor_kind: Tutor, permanent: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Black);
            let tutor = match tutor_kind {
                Tutor::Vampiric => scenario.add_real_card(P0, "Vampiric Tutor", Zone::Hand, db),
                Tutor::GainingLife => scenario
                    .add_spell_to_hand_from_oracle(
                        P0,
                        "Healing Tutor",
                        true,
                        "Search your library for a card, then shuffle and put that card on top. You gain 2 life.",
                    )
                    .with_mana_cost(ManaCost::Cost {
                        shards: vec![ManaCostShard::Black],
                        generic: 0,
                    })
                    .id(),
            };
            let creature = if permanent == "Bear" {
                scenario.add_creature(P0, "Bear", 2, 2).id()
            } else {
                scenario.add_real_card(P0, permanent, Zone::Battlefield, db)
            };
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            for player in &mut state.players {
                player.life = if player.id == P0 { 3 } else { 12 };
            }
            assert!(
                puts_card_on_top(&state, tutor),
                "reach guard: a top-of-library tutor"
            );
            let obj = &state.objects[&creature];
            let (life_trigger, reads_life) = in_tutor_context(&state, tutor, |ctx| {
                let budget = LifeReadBudget::new(ctx);
                let triggers = || obj.trigger_definitions.iter_unchecked();
                (
                    triggers().any(|entry| entry.definition.mode == TriggerMode::LifeLost),
                    obj.static_definitions
                        .iter_unchecked()
                        .any(|definition| static_reads_life(definition, &budget))
                        || triggers().any(|entry| {
                            trigger_reads_life(&state, &entry.definition, P0, &budget)
                        }),
                )
            });
            assert_eq!(
                life_trigger,
                matches!(permanent, "Vilis, Broker of Blood" | "Exquisite Blood"),
                "reach guard: {permanent}'s life-loss trigger"
            );
            assert_eq!(
                reads_life,
                matches!(permanent, "Death's Shadow" | "Vilis, Broker of Blood"),
                "{permanent} reads the AI's life"
            );
            tutor_verdict_kind(&state, tutor)
        };
        const SCORE: &str = "tutor_score";
        const HOLD: &str = "tutor_hold_for_next_draw";
        assert_eq!(verdict(Tutor::Vampiric, "Death's Shadow"), SCORE);
        assert_eq!(verdict(Tutor::Vampiric, "Vilis, Broker of Blood"), SCORE);
        assert_eq!(verdict(Tutor::Vampiric, "Bear"), HOLD);
        assert_eq!(verdict(Tutor::Vampiric, "Exquisite Blood"), HOLD);
        assert_eq!(verdict(Tutor::GainingLife, "Bear"), SCORE);
    }

    /// CR 509.1g + CR 510.1d: once blockers are declared, an opponent's
    /// Diviner Spirit, its recipient opened to anything, deals combat damage
    /// only while it blocks an attacking creature. Blocking the AI's
    /// attacking Bear, Mystical Tutor is cast now. Not blocking, or a
    /// blocker whose attacker has left combat, it is held.
    #[test]
    fn a_blocking_creatures_combat_damage_trigger_needs_an_attacker_to_block() {
        use engine::game::combat::{AttackerInfo, CombatState};
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;

        #[derive(Clone, Copy, Debug)]
        enum Blocks {
            TheBear,
            Nothing,
            ARemovedAttacker,
        }
        let db = crate::test_support::shared_integration_card_db();
        let verdict = |blocks: Blocks| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::DeclareBlockers);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let spirit = scenario.add_real_card(P1, "Diviner Spirit", Zone::Battlefield, db);
            let bear = scenario.add_creature(P0, "Bear", 2, 2).id();
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            state.objects.get_mut(&bear).unwrap().tapped = true;
            let obj = state.objects.get_mut(&spirit).unwrap();
            for entry in std::sync::Arc::make_mut(&mut obj.trigger_definitions.0) {
                assert!(
                    entry.definition.mode == TriggerMode::DamageDone
                        && matches!(entry.definition.valid_source, Some(TargetFilter::SelfRef)),
                    "reach guard: its own combat damage"
                );
                entry.definition.valid_target = None;
            }
            let mut combat = CombatState::default();
            let mut attacker = AttackerInfo::attacking_player(bear, P1);
            attacker.blocked = !matches!(blocks, Blocks::Nothing);
            combat.attackers.push(attacker);
            combat.blockers_declared_by.push(P1);
            match blocks {
                Blocks::TheBear => {
                    combat.blocker_assignments.insert(bear, vec![spirit]);
                    combat.blocker_to_attacker.insert(spirit, vec![bear]);
                }
                Blocks::Nothing => {}
                Blocks::ARemovedAttacker => {
                    combat.blocker_to_attacker.insert(spirit, Vec::new());
                }
            }
            state.combat = Some(combat);
            assert!(
                !attacker_declaration_pending_for(&state, bear),
                "reach guard: no creature of the AI's is left to attack"
            );
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(verdict(Blocks::TheBear), "tutor_score");
        assert_eq!(verdict(Blocks::Nothing), "tutor_hold_for_next_draw");
        assert_eq!(
            verdict(Blocks::ARemovedAttacker),
            "tutor_hold_for_next_draw"
        );
    }

    /// CR 305.1 + CR 305.2a + CR 603.2: Horn of Greed ("whenever a player
    /// plays a land, that player draws a card"), the opponent's or the AI's,
    /// makes the AI draw this turn when it can still play a land: Mystical
    /// Tutor is cast now. With its land play already made, or no land to
    /// play, it is held.
    ///
    /// * CR 712.12: a modal double-faced card whose back face is a land
    ///   (Valakut Awakening) is a land to play; CR 712.8a: a transforming
    ///   card whose back face is a land (Dowsing Dagger) is not.
    /// * CR 305.2: Exploration's additional land play is a play left.
    /// * CR 604.2: an Island in the AI's graveyard is a land to play beside
    ///   Crucible of Worlds, and not without it. The engine lists it without
    ///   copying the state.
    #[test]
    fn a_land_play_draw_trigger_releases_the_hold_only_with_a_land_to_play() {
        use engine::game::perf_counters::take_cost_snapshot;
        use engine::game::scenario::{GameScenario, P0, P1};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;

        #[derive(Clone, Copy, Debug)]
        enum Land {
            NoneToPlay,
            InHand(&'static str),
            InGraveyard,
        }
        let db = crate::test_support::shared_integration_card_db();
        let verdict =
            |horn_owner: PlayerId, land: Land, lands_played: u8, permanent: Option<&str>| {
                let mut scenario = GameScenario::new();
                scenario.at_phase(Phase::PreCombatMain);
                scenario.add_basic_land(P0, ManaColor::Blue);
                let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
                scenario.add_real_card(horn_owner, "Horn of Greed", Zone::Battlefield, db);
                if let Some(name) = permanent {
                    scenario.add_real_card(P0, name, Zone::Battlefield, db);
                }
                let card = match land {
                    Land::NoneToPlay => None,
                    Land::InHand("Island") => Some(scenario.add_land_to_hand(P0, "Island").id()),
                    Land::InHand(name) => Some(scenario.add_real_card(P0, name, Zone::Hand, db)),
                    Land::InGraveyard => Some(scenario.add_land_to_graveyard(P0, "Island").id()),
                };
                let mut state = scenario.build().state().clone();
                state.active_player = P0;
                state.priority_player = P0;
                state.lands_played_this_turn = lands_played;
                if let (Land::InHand(name), Some(card)) = (land, card) {
                    if name != "Island" {
                        let back = state.objects[&card].back_face.as_ref().unwrap();
                        assert!(
                            back.card_types.core_types.contains(&CoreType::Land),
                            "reach guard: {name}'s back face is a land"
                        );
                    }
                }
                let copies_before = take_cost_snapshot().state_copies;
                let from_graveyard = graveyard_lands_playable_by_permission(&state, P0);
                assert_eq!(
                    take_cost_snapshot().state_copies,
                    copies_before,
                    "the engine lists playable graveyard lands without a state copy"
                );
                assert_eq!(
                    !from_graveyard.is_empty(),
                    matches!(land, Land::InGraveyard) && permanent == Some("Crucible of Worlds"),
                    "reach guard: the engine's graveyard land plays"
                );
                tutor_verdict_kind(&state, tutor)
            };
        const SCORE: &str = "tutor_score";
        const HOLD: &str = "tutor_hold_for_next_draw";
        let island = Land::InHand("Island");
        for owner in [P1, P0] {
            assert_eq!(verdict(owner, island, 0, None), SCORE, "{owner:?}");
            assert_eq!(verdict(owner, island, 1, None), HOLD, "{owner:?}");
            assert_eq!(verdict(owner, Land::NoneToPlay, 0, None), HOLD, "{owner:?}");
        }
        let modal = Land::InHand("Valakut Awakening");
        assert_eq!(verdict(P1, modal, 0, None), SCORE);
        assert_eq!(verdict(P1, modal, 1, None), HOLD);
        assert_eq!(verdict(P1, Land::InHand("Dowsing Dagger"), 0, None), HOLD);
        assert_eq!(verdict(P1, island, 1, Some("Exploration")), SCORE);
        let crucible = Some("Crucible of Worlds");
        assert_eq!(verdict(P1, Land::InGraveyard, 0, crucible), SCORE);
        assert_eq!(verdict(P1, Land::InGraveyard, 1, crucible), HOLD);
        assert_eq!(verdict(P1, Land::InGraveyard, 0, None), HOLD);
        assert_eq!(verdict(P1, Land::NoneToPlay, 0, crucible), HOLD);
    }

    /// CR 305.1: out of time, the land-play read takes a land to be playable
    /// before its scan, the stand-down direction; in time, a hand with no
    /// land and an unused land play reads none.
    #[test]
    fn the_land_play_read_stands_down_out_of_time() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.add_basic_land(P0, ManaColor::Blue);
        let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
        let mut state = scenario.build().state().clone();
        state.active_player = P0;
        state.priority_player = P0;
        let can_play_land = |deadline| {
            in_tutor_context_by(&state, tutor, deadline, |ctx| {
                (
                    ctx.deadline_expired(),
                    LaterThisTurn::new(ctx).can_play_land(),
                )
            })
        };
        assert_eq!(
            can_play_land(engine::util::Deadline::none()),
            (false, false)
        );
        let expired = engine::util::Deadline::after(0);
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_eq!(can_play_land(expired), (true, true));
    }

    /// CR 603.2: a cast trigger of the AI's the engine scopes to an
    /// opponent's turn can't fire in the AI's own, so it is passed over
    /// before the AI's castable cards are scanned for a spell that sets it
    /// off. With seventy cards in the AI's graveyard, a scan of them for that
    /// trigger would pass the scan limit and cast Mystical Tutor now; the
    /// tutor is held, as it is without the trigger.
    #[test]
    fn a_wrong_turn_own_cast_trigger_is_passed_over_before_the_scan() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::ability::TriggerConstraint;
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |trigger: Option<Option<TriggerConstraint>>| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            for _ in 0..70 {
                scenario.add_creature_to_graveyard(P0, "Bear", 2, 2);
            }
            let source = trigger.is_some().then(|| {
                scenario
                    .add_enchantment_from_oracle(
                        P0,
                        "Spell Reader",
                        "Whenever you cast a spell, draw a card.",
                    )
                    .id()
            });
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            if let (Some(constraint), Some(source)) = (trigger, source) {
                let obj = state.objects.get_mut(&source).unwrap();
                for entry in std::sync::Arc::make_mut(&mut obj.trigger_definitions.0) {
                    assert!(
                        is_cast_trigger_mode(&entry.definition.mode),
                        "reach guard: a cast trigger"
                    );
                    entry.definition.constraint = constraint.clone();
                }
            }
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(verdict(None), "tutor_hold_for_next_draw");
        assert_eq!(
            verdict(Some(Some(TriggerConstraint::OnlyDuringOpponentsTurn))),
            "tutor_hold_for_next_draw"
        );
        assert_eq!(verdict(Some(None)), "tutor_score");
    }

    /// CR 509.1h + CR 603.2: the AI's Eternal of Harsh Truths ("whenever this
    /// creature attacks and isn't blocked, draw a card") draws only as it
    /// attacks itself. Untapped in the AI's precombat main phase, Mystical
    /// Tutor is cast now; tapped, it can't attack (CR 508.1a), so the tutor
    /// is held even beside another creature that can.
    #[test]
    fn an_own_unblocked_draw_trigger_needs_its_own_creature_to_attack() {
        use engine::game::scenario::{GameScenario, P0};
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::mana::ManaColor;

        let db = crate::test_support::shared_integration_card_db();
        let verdict = |tapped: bool| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.add_basic_land(P0, ManaColor::Blue);
            let tutor = scenario.add_real_card(P0, "Mystical Tutor", Zone::Hand, db);
            let eternal =
                scenario.add_real_card(P0, "Eternal of Harsh Truths", Zone::Battlefield, db);
            let bear = scenario.add_creature(P0, "Bear", 2, 2).id();
            let mut state = scenario.build().state().clone();
            state.active_player = P0;
            state.priority_player = P0;
            state.objects.get_mut(&eternal).unwrap().tapped = tapped;
            assert!(
                state.objects[&eternal]
                    .trigger_definitions
                    .iter_unchecked()
                    .any(|entry| entry.definition.mode == TriggerMode::AttackerUnblocked),
                "reach guard: an attacks-and-isn't-blocked trigger"
            );
            assert_eq!(
                attacker_declaration_pending_for(&state, eternal),
                !tapped,
                "reach guard: the Eternal can attack only untapped"
            );
            assert!(
                attacker_declaration_pending_for(&state, bear),
                "reach guard: another creature can attack"
            );
            tutor_verdict_kind(&state, tutor)
        };
        assert_eq!(verdict(false), "tutor_score");
        assert_eq!(verdict(true), "tutor_hold_for_next_draw");
    }
}
