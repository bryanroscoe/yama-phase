//! Certified combo lines: find the line that wins with a catalogued combo, and
//! play it.
//!
//! ## The defect this closes
//!
//! The AI scores one action at a time, and no step of a combo scores well alone:
//! shooting its own creature, sacrificing one, untapping a permanent for no
//! visible reason. With every piece of a known combo on the battlefield and the
//! engine's loop detector on, an AI seat never played the first lap, so the engine
//! never had a loop to recognise (`tests/combo_execution.rs` records the
//! baseline: no wins in 32 games across eight assembled combos).
//!
//! ## Shape
//!
//! 1. The session knows which catalogued combos are in the seat's deck
//!    ([`super::catalog`]). A combo is *live* once every card it names is
//!    somewhere the seat can use it (any zone but the library and the stack).
//! 2. [`find_winning_line`] searches for a line on copies of the game. At
//!    priority it tries the named cards' casts and activations, mana abilities
//!    included (CR 605.3a), and once it holds an unbounded resource, the
//!    seat's other cards too; at a prompt it tries the engine-issued answers. Opponents are assumed to pass (CR 117.3d) and to accept a
//!    proposed shortcut (CR 732.2c). When the engine offers a loop shortcut
//!    (CR 732.2a) that wins or makes an unbounded resource, the search takes
//!    it; an offer only to repeat what the seat just did is a choice like any
//!    other. Nothing here knows what a card does.
//! 3. Only a line the reducer plays to a won game is kept (CR 104.2). Its
//!    steps are stored in the session, and at each of the seat's next decisions
//!    [`next_line_action`] returns the next step, as long as the game still
//!    stands where the line expected it to.
//!
//! A loop that only makes a resource (mana, tokens, counters) is one stage of a
//! line: the search takes a fixed number of repetitions and searches on from the
//! board that leaves, for the payoff that spends it. Eliminating one of several
//! opponents starts a new stage the same way.
//!
//! A resource may also win in combat this turn: hasty tokens, or counters on a
//! creature that can attack. The search keeps each such offer it takes in its
//! precombat main phase of a two-seat game, and only if its own passes find no
//! line does it try an attack from them ([`Search::attack_trials_after`]), with
//! its own allowance of work ([`ATTACK_SHARE`]) and only in the time left before
//! the caller's deadline: nothing goes ahead of the search's own order. Two
//! measuring takes show what a repetition adds to the seat's attack, the take
//! that makes it lethal through the worst block is played, and the line passes
//! to combat and attacks with everything. The engine's combat witness
//! (`engine::ai_support::adversarial_swarm_witness_within`) replays that attack
//! through every legal block (CR 509.1); only a guaranteed win, the game ending
//! with the seat the winner in every one of them, is played (CR 104.2a). What it
//! certifies is a win through every legal block if the opponent passes
//! priority: a Fog, a blocker cast with flash or any other response is outside
//! it, as a response to any certified line is (CR 117.3d). The window from the
//! take to the witness is closed: players only pass on an empty stack there, so
//! nothing resolves, and what is hidden (libraries, hands, private looks, the
//! random stream) stays as it was (CR 401.2), or the trial declines.
//!
//! ## What it does not do
//!
//! - The search passes priority on an empty stack only to finish a line in
//!   combat, and only after a take, never from the position it starts from:
//!   ordinary play already attacks from there.
//! - The combat finish certifies an attack at one opponent only, as the witness
//!   does: two seats, no trample, no creature that blocks more than one, no
//!   trigger or damage replacement on the way. The witness replays each block,
//!   so a defender with many potential blocks (two untapped creatures against
//!   dozens of tokens) is beyond its allowance.
//! - Until a line holds an unbounded resource it tries only the cards the
//!   catalog names. After that it tries every cast and activation the seat
//!   has, so a payoff the entry does not list is found if the budget reaches
//!   it; nothing ranks one unnamed card above another.
//! - It runs only on the seat's own main phase with an empty stack, and only
//!   when the game's loop detection is interactive, because the shortcut is how
//!   an unbounded loop ends.
//! - A search is bounded by [`MAX_WORK`] and, outside measurement mode, by the
//!   clock. One that runs out is not repeated for [`RETRY_AFTER_TURNS`] of the
//!   seat's turns, and a seat searches at most [`MAX_SEARCHES_PER_TURN`] times a
//!   turn.
//! - A preset with no play lookahead, or one that samples hidden zones, never
//!   searches, and neither does a seat whose turn another player controls.
//! - The loop guards in `search` (activations and casts per turn) do not apply
//!   to a line: the reducer has already played it to the end.
//! - A walk through the seat's own library (Tainted Pact) is certified only
//!   when the deck list shows no two of its cards can share a name
//!   ([`Search::order_free_walk_answer`]), read as the seat saw the game where
//!   the search started: a card it could not see there stays unknown wherever
//!   the line moves it. The cards the walk exiled that were unseen there, and
//!   the card it puts into hand, are never named by a later step. An effect
//!   that reads the whole hand or exile without naming a card (a power that
//!   counts the cards in exile) still sees which card is where, so the win is
//!   replayed with each of those exiled cards in hand in place of the one
//!   taken ([`Search::verify_walk_last_cards`]), and certified only if it wins
//!   every time. A line through two walks, or one that would finish in combat
//!   after a walk, is not certified. The replay swaps the two cards' objects
//!   but not the turn's zone-change history. A `ZoneChangeRecord` records all
//!   of each card's characteristics (name, types, power and toughness, colors
//!   and the rest), and only the taken card's move from exile to hand varies
//!   with library order, so a later count filtered on that move (such as
//!   `ZoneChangeCountThisTurn` filtered by type) still reads the walk's order.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::mem::{discriminant, Discriminant};
use std::rc::Rc;

use engine::ai_support::{
    adversarial_swarm_witness_within, AiDecisionContract, SwarmWitnessBudget, SwarmWitnessResult,
};
use engine::analysis::ability_graph::AxisKey;
use engine::analysis::decision_template::ShortcutDecisionSchema;
use engine::analysis::deck_signals::mana_ramp::target_filter_references_land;
use engine::analysis::loop_check::{LoopCertificate, ShortcutResponse};
use engine::analysis::{DecisionTemplate, IterationCount, ResourceAxis, WinKind};
use engine::game::combat::AttackTarget;
use engine::game::engine::apply_as_current_for_simulation;
use engine::game::game_object::GameObject;
use engine::game::mana_sources::activatable_mana_actions_for_player;
use engine::types::ability::{
    AbilityCost, ControllerRef, Effect, FilterProp, QuantityExpr, RepeatContinuation, TargetFilter,
    TargetRef, TypeFilter,
};
use engine::types::actions::GameAction;
use engine::types::card_type::CoreType;
use engine::types::game_state::{
    CostResume, GameState, LoopDetectionMode, ManaChoice, PayCostKind, WaitingFor,
};
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaColor, ManaCost, ManaCostShard, ManaType};
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::replacements::ReplacementEvent;
use engine::types::resolution::ResolutionFrame;
use engine::types::triggers::{trigger_mode_observes_mana_event, TriggerMode};
use engine::types::zones::{EtbTapState, ExileCostSourceZone, Zone};
use engine::util::Deadline;

use crate::combat_ai;
use crate::config::AiConfig;
use crate::session::AiSession;

use super::catalog::CatalogCombo;
use super::drive::{self, Aim, Drive, FinishRule};
use super::payoff::{self, FinishKind};
use super::plan::{LibraryAccount, Sight};
use super::progress::unseen_identities;

/// The work one search may spend across every depth it tries: one unit for each
/// reducer apply, and more for a shortcut, which the engine plays out cycle by
/// cycle.
const MAX_WORK: usize = 4000;

/// Shortcut repetitions that cost one unit of work.
const REPETITIONS_PER_WORK: u32 = 8;

/// Permanents on the battlefield that add one unit of work to an apply: every
/// reducer step is slower on a wide board.
const PERMANENTS_PER_WORK: usize = 16;

/// Wall-clock budget of one search outside measurement mode.
const SEARCH_BUDGET_MS: u32 = 2000;

/// The depths tried in turn, in choices the seat makes per stage. Eight is the
/// shallowest that finds a two-lap loop with its prompts; a pass at less only
/// spends the budget.
const DEPTHS: [usize; 3] = [8, 12, 16];

/// How many times one line may start over at full depth: once for each unbounded
/// resource it takes and each opponent it eliminates.
const STAGES: usize = 6;

/// Answers tried at one of the seat's prompts.
const PROMPT_BRANCHES: usize = 5;

/// Lands a line may crack for another land before it holds a resource
/// ([`fetches_a_land`]): the mana a combo's casts are short of.
const FETCHES_BEFORE_A_RESOURCE: usize = 2;

/// Repetitions taken from an offer that makes an unbounded resource, for each
/// point of life the opponents have between them: enough mana to pay an X spell
/// twice over that total.
const RESOURCE_REPETITIONS_PER_LIFE: u32 = 2;

/// Repetitions taken from an offer that makes a new permanent each time. A board
/// of hundreds of tokens is slow to play on and no use to a search that does not
/// attack.
const OBJECT_REPETITIONS: u32 = 20;

/// The seat's own turns before a position whose search ran out of budget is
/// searched again.
const RETRY_AFTER_TURNS: u32 = 3;

/// Searches one seat may start in one turn, however the position changes.
const MAX_SEARCHES_PER_TURN: u8 = 3;

/// Shortcut declarations in a row that cost the search no depth. A loop of
/// triggers can offer again at once; past this many each answer is a step.
const FREE_DECLARATIONS: usize = 3;

/// The share of a search's work it may spend, beside that work, playing a
/// prompt's card selections ahead to order them (one part in this many). Those
/// plays only order answers the search tries anyway, so they are billed apart
/// and never take work from the lines it explores: the search explores as much
/// as it would without them, and spends at most this share more in all.
const PROBE_SHARE: usize = 8;

/// The share of a search's work it may spend, beside that work, trying to
/// finish a line in combat after a take (one part in this many). The trials run
/// only once the search itself has found no line, and only in the time left
/// before the caller's deadline (see [`Search::attack_trials_after`]).
const ATTACK_SHARE: usize = 4;

/// Resource offers a search keeps to try an attack from: the first this many
/// distinct ones it took.
const MAX_TRIAL_SITES: usize = 16;

/// Repetitions of the first of two measuring takes, played to learn what one
/// repetition adds to the seat's attack. The second takes twice as many.
const ATTACK_PROBE: u32 = 4;

/// The most repetitions a take sized for an attack declares. A board of a few
/// hundred tokens makes every later apply cost eight units of work and more.
const MAX_ATTACK_REPETITIONS: u32 = 120;

/// Times a line hands out the same step for the same state before it gives up:
/// a step the reducer refused would otherwise be offered for ever.
const MAX_REASKS: u8 = 2;

/// A coarse description of a decision point, compared between the copy a line
/// was found on and the game it is played in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fingerprint {
    prompt: &'static str,
    turn: u32,
    phase: Phase,
    stack: usize,
    battlefield: usize,
    life: Vec<i32>,
    hand: usize,
    floating_mana: usize,
}

impl Fingerprint {
    fn of(state: &GameState, player: PlayerId) -> Self {
        let seat = state.players.iter().find(|seat| seat.id == player);
        Fingerprint {
            prompt: state.waiting_for.variant_name(),
            turn: state.turn_number,
            phase: state.phase,
            stack: state.stack.len(),
            battlefield: state.battlefield.len(),
            life: state.players.iter().map(|player| player.life).collect(),
            hand: seat.map_or(0, |seat| seat.hand.len()),
            floating_mana: seat.map_or(0, |seat| seat.mana_pool.total()),
        }
    }
}

/// One of the seat's actions in a certified line, and where it is taken.
#[derive(Debug, Clone)]
pub(crate) struct LineStep {
    action: GameAction,
    at: Fingerprint,
    /// The objects the action names, each with the name it had there.
    names: Vec<(ObjectId, String)>,
    /// Whether the action exiles cards to a cost any other card of the seat's
    /// graveyard pays alike ([`is_unfiltered_graveyard_fodder_prompt`]).
    fodder: bool,
}

impl LineStep {
    /// `action`, taken by `player` at `state`.
    pub(super) fn at(state: &GameState, player: PlayerId, action: &GameAction) -> Self {
        LineStep {
            action: action.clone(),
            at: Fingerprint::of(state, player),
            names: action
                .related_object_ids()
                .into_iter()
                .filter_map(|id| Some((id, state.objects.get(&id)?.name.clone())))
                .collect(),
            fodder: matches!(action, GameAction::SelectCards { .. })
                && is_unfiltered_graveyard_fodder_prompt(state, player),
        }
    }

    /// Whether every object the action names is, in `state`, the card it was
    /// where the line was found. A line may name a card that came out of the
    /// seat's library, which the seat only imagined there
    /// ([`engine::ai_support::imagined_position`]).
    fn names_hold(&self, state: &GameState) -> bool {
        self.names.iter().all(|(id, name)| {
            state
                .objects
                .get(id)
                .is_some_and(|object| object.name == *name)
        })
    }

    /// Whether this step is a pass of priority over a deeper stack in the
    /// same step of the same turn as `now`. A verified AI pass lets the engine
    /// pass for the seat again while the stack resolves, so live play may
    /// never ask for such a pass.
    fn resolved_past(&self, now: &Fingerprint) -> bool {
        matches!(self.action, GameAction::PassPriority)
            && self.at.prompt == now.prompt
            && self.at.turn == now.turn
            && self.at.phase == now.phase
            && self.at.stack > now.stack
    }

    /// The action this step takes.
    pub(crate) fn action(&self) -> &GameAction {
        &self.action
    }

    /// The card this step casts, if it casts one.
    pub(crate) fn cast(&self) -> Option<ObjectId> {
        match &self.action {
            GameAction::CastSpell { object_id, .. } => Some(*object_id),
            _ => None,
        }
    }
}

/// A certified line being played out, one step per decision.
#[derive(Debug, Clone)]
pub(crate) struct PlannedLine {
    steps: Vec<LineStep>,
    /// The index of the next step to hand out.
    next: usize,
    /// The revision of the state the last step was handed out for. A second
    /// request for the same state gets the same step.
    issued_at: Option<u64>,
    /// How often the last step has been handed out again for that state.
    reasks: u8,
}

impl PlannedLine {
    fn new(steps: Vec<LineStep>) -> Self {
        PlannedLine {
            steps,
            next: 0,
            issued_at: None,
            reasks: 0,
        }
    }

    /// How many steps have been handed out.
    pub(crate) fn issued(&self) -> usize {
        self.next
    }

    /// The step for `state`, or `None` when the line is spent or the game no
    /// longer stands where the line expected.
    fn step_for(&mut self, state: &GameState, player: PlayerId) -> Option<GameAction> {
        if self.issued_at == Some(state.state_revision) {
            if self.reasks >= MAX_REASKS {
                return None;
            }
            self.reasks += 1;
            return self
                .next
                .checked_sub(1)
                .and_then(|last| self.action_at(last, state, player));
        }
        let now = Fingerprint::of(state, player);
        while self
            .steps
            .get(self.next)
            .is_some_and(|step| step.at != now && step.resolved_past(&now))
        {
            self.next += 1;
        }
        let step = self.steps.get(self.next)?;
        if step.at != now {
            return None;
        }
        let action = self.action_at(self.next, state, player)?;
        self.next += 1;
        self.issued_at = Some(state.state_revision);
        self.reasks = 0;
        Some(action)
    }

    /// The step at `index` as `player` takes it in `state`: the planned action
    /// while the cards it names are the cards it was planned with, and cards of
    /// the real graveyard for an escape cost.
    fn action_at(&self, index: usize, state: &GameState, player: PlayerId) -> Option<GameAction> {
        let step = self.steps.get(index)?;
        match &step.action {
            GameAction::SelectCards { cards } if step.fodder => {
                self.fodder_at(index, cards, state, player)
            }
            action => step.names_hold(state).then(|| action.clone()),
        }
    }

    /// CR 401.2 + CR 702.138a: the cards `player` exiles where the line planned
    /// to exile `planned`. The seat did not know the order of its library when it
    /// planned, so the graveyard may hold other cards by now: the planned cards
    /// that are there go first, then any the line does not name again, the ones
    /// that share no name with a card it does name first. `None` when there are
    /// too few.
    fn fodder_at(
        &self,
        index: usize,
        planned: &[ObjectId],
        state: &GameState,
        player: PlayerId,
    ) -> Option<GameAction> {
        let WaitingFor::PayCost { choices, .. } = &state.waiting_for else {
            return None;
        };
        if !is_unfiltered_graveyard_fodder_prompt(state, player) {
            return None;
        }
        let kept: Vec<&(ObjectId, String)> = self
            .steps
            .iter()
            .skip(index + 1)
            .filter(|step| !step.fodder)
            .flat_map(|step| &step.names)
            .collect();
        let mut spare: Vec<(bool, bool, usize, ObjectId)> = choices
            .iter()
            .enumerate()
            .filter(|(_, id)| !kept.iter().any(|(named, _)| named == *id))
            .map(|(age, id)| {
                let shares_a_name = state
                    .objects
                    .get(id)
                    .is_some_and(|card| kept.iter().any(|(_, name)| *name == card.name));
                (!planned.contains(id), shares_a_name, age, *id)
            })
            .collect();
        spare.sort_unstable();
        (spare.len() >= planned.len()).then(|| GameAction::SelectCards {
            cards: spare
                .into_iter()
                .take(planned.len())
                .map(|(.., id)| id)
                .collect(),
        })
    }
}

/// What a seat last searched, so a position that held no line is not searched
/// again at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SearchMemo {
    /// Where the live combos' cards were.
    pieces: u64,
    /// What the seat had to play them with: untapped permanents and cards in
    /// hand. A land played after a search is a new position.
    means: (usize, usize),
    turn: u32,
    phase: Phase,
    /// How many of the seat's own turns had begun.
    own_turns: u32,
    /// Searches started this turn, this one included.
    searches: u8,
    /// Whether the search tried every line it could reach. One that ran out of
    /// budget instead would only run out again, so it waits
    /// [`RETRY_AFTER_TURNS`].
    exhaustive: bool,
    /// Whether a line found here was dropped because the game left it. The
    /// same position may then be searched once more.
    dropped: bool,
    /// Whether the line found here was held back ([`super::timing::go_off`]).
    /// What decided that (the opponents' open mana, hands and the cards they
    /// have shown) is not part of the position, so the same position is
    /// searched again: an opponent tapping out later in the phase lets the
    /// line go. [`MAX_SEARCHES_PER_TURN`] still bounds the searches.
    held: bool,
}

impl SearchMemo {
    /// Whether this memo already answers a search of the given position.
    fn covers(&self, at: &Position) -> bool {
        if self.turn == at.turn && self.searches >= MAX_SEARCHES_PER_TURN {
            return true;
        }
        if self.pieces != at.pieces {
            return false;
        }
        if !self.exhaustive && at.own_turns < self.own_turns.saturating_add(RETRY_AFTER_TURNS) {
            return true;
        }
        !self.dropped
            && !self.held
            && self.turn == at.turn
            && self.phase == at.phase
            && self.means == at.means
    }
}

/// The position a search would start from, as far as a memo distinguishes one.
struct Position {
    pieces: u64,
    means: (usize, usize),
    turn: u32,
    phase: Phase,
    own_turns: u32,
}

impl Position {
    fn of(state: &GameState, ai_player: PlayerId, pieces: u64) -> Self {
        let seat = state.players.iter().find(|seat| seat.id == ai_player);
        let untapped = state
            .battlefield
            .iter()
            .filter_map(|id| state.objects.get(id))
            .filter(|object| object.controller == ai_player && !object.tapped)
            .count();
        Position {
            pieces,
            means: (untapped, seat.map_or(0, |seat| seat.hand.len())),
            turn: state.turn_number,
            phase: state.phase,
            own_turns: seat.map_or(0, |seat| seat.turns_taken),
        }
    }
}

/// The certified-line answer to this decision: the next step of a line already
/// being played, or the first step of one found now. `None` leaves the decision
/// to the ordinary paths.
pub(crate) fn next_line_action(
    state: &GameState,
    ai_player: PlayerId,
    config: &AiConfig,
    session: &AiSession,
    contract: &AiDecisionContract,
) -> Option<GameAction> {
    // The search plays one position, the one the seat sees (`search`'s
    // `deciding_position`); a preset that samples several worlds instead is left
    // to the ordinary paths.
    // CR 723.5: a player who controls another's turn decides for them. A line
    // that wins the game for the controlled player is not theirs to play.
    if !config.play_lookahead
        || config.search.determinization_samples != 0
        || contract.authorized_actor != contract.semantic_owner
    {
        return None;
    }
    let combos = session.combos.get(&ai_player)?;
    // A chooser may be asked on behalf of a seat that owes nothing here. That is
    // not the game leaving the line, so the line is kept.
    if combos.is_empty() || !state.waiting_for.acting_players().contains(&ai_player) {
        return None;
    }

    if let Ok(mut lines) = session.combo_lines.write() {
        if let Some(line) = lines.get_mut(&ai_player) {
            match line
                .step_for(state, ai_player)
                .filter(|action| contract.contains_action(state, action))
            {
                Some(action) => return Some(action),
                None => {
                    // The game left the line (an opponent acted, or the line is
                    // spent). Forget it, and let this position be searched again.
                    lines.remove(&ai_player);
                    if let Ok(mut dropped) = session.combo_lines_dropped.write() {
                        let count = dropped.entry(ai_player).or_default();
                        *count = count.saturating_add(1);
                    }
                    if let Ok(mut searched) = session.combo_searched.write() {
                        if let Some(memo) = searched.get_mut(&ai_player) {
                            memo.dropped = true;
                        }
                    }
                }
            }
        }
    }

    if !search_may_start(state, ai_player) {
        return None;
    }
    // Once a turn, the seat rehearses a combo it has not tried yet, so it knows
    // which of its combos are worth looking for.
    super::plan::rehearse_due(state, ai_player, config, session, combos);
    let (pieces, signature) = live_pieces(state, ai_player, combos)?;
    let position = Position::of(state, ai_player, signature);
    let earlier = session.combo_searched.read().ok()?.get(&ai_player).copied();
    if earlier.is_some_and(|memo| memo.covers(&position)) {
        return None;
    }
    let deadline = if config.execution_mode.is_measurement() {
        Deadline::none()
    } else {
        match config.search.time_budget_ms {
            // A decision given no time to search is given none for this either.
            Some(0) => return None,
            Some(budget) => Deadline::after(budget.min(SEARCH_BUDGET_MS)),
            None => Deadline::after(SEARCH_BUDGET_MS),
        }
    };
    let finish = reserved_finish(session, ai_player);
    let outcome = find_winning_line(
        state,
        ai_player,
        &pieces,
        deadline,
        FinishRule::Reserved(&finish),
    );
    // A new line only: one being played is never held back mid-way.
    let held = match &outcome {
        SearchOutcome::Found(steps) => {
            super::timing::go_off(state, ai_player, steps, session, deadline)
                == super::timing::GoOff::Wait
        }
        SearchOutcome::NoLine | SearchOutcome::OutOfBudget => false,
    };
    session.combo_searched.write().ok()?.insert(
        ai_player,
        SearchMemo {
            pieces: position.pieces,
            means: position.means,
            turn: position.turn,
            phase: position.phase,
            own_turns: position.own_turns,
            searches: earlier
                .filter(|memo| memo.turn == position.turn)
                .map_or(1, |memo| memo.searches.saturating_add(1)),
            exhaustive: !matches!(outcome, SearchOutcome::OutOfBudget),
            dropped: false,
            held,
        },
    );
    let SearchOutcome::Found(steps) = outcome else {
        return None;
    };
    if held {
        return None;
    }
    let mut line = PlannedLine::new(steps);
    let first = line
        .step_for(state, ai_player)
        .filter(|action| contract.contains_action(state, action))?;
    session.combo_lines.write().ok()?.insert(ai_player, line);
    Some(first)
}

/// CR 117.1a: the search opens on the seat's own main phase with an empty
/// stack, where every card it might cast can be cast. CR 732.2a: it needs the
/// engine to offer shortcuts, which only the interactive mode does.
pub(crate) fn search_may_start(state: &GameState, ai_player: PlayerId) -> bool {
    state.loop_detection == LoopDetectionMode::Interactive && at_open_main(state, ai_player)
}

/// CR 117.1a: the seat's own main phase, the stack empty, the seat to act.
pub(crate) fn at_open_main(state: &GameState, ai_player: PlayerId) -> bool {
    state.active_player == ai_player
        && state.stack.is_empty()
        && matches!(state.phase, Phase::PreCombatMain | Phase::PostCombatMain)
        && matches!(state.waiting_for, WaitingFor::Priority { player } if player == ai_player)
}

/// Whether `ai_player` has a card named `name` somewhere it can use it: on the
/// battlefield while the seat controls it; in exile while the seat may cast it
/// from there; anywhere else but the library and the stack, while the seat owns
/// it. CR 406.3 + CR 708.5: only a card whose identity the seat sees (`sight`)
/// counts; a card of its exiled face down by another player's effect is no card
/// it knows it has.
pub(crate) fn usable(sight: &Sight<'_>, ai_player: PlayerId, name: &str) -> bool {
    let state = sight.state();
    state.objects.values().any(|object| {
        object.name.eq_ignore_ascii_case(name)
            && mine(state, object, ai_player)
            && sight.sees(object)
    })
}

/// On the battlefield a card is the seat's to use while the seat controls it.
/// CR 601.3 + CR 601.2a: an exiled card is one only while a permission lets the
/// seat cast it from exile (an Adventure, a foretold or plotted card, impulse
/// draw, a card that says "You may cast this card from exile"), by the casting
/// authority's own admission; a card pitched to an alternative cost or exiled
/// by removal is gone. Anywhere else but the library and the stack, a card is
/// the seat's while the seat owns it.
fn mine(state: &GameState, object: &GameObject, ai_player: PlayerId) -> bool {
    match object.zone {
        Zone::Library | Zone::Stack => false,
        Zone::Battlefield => object.controller == ai_player,
        Zone::Exile => engine::ai_support::castable_from_its_zone(state, object.id, ai_player),
        _ => object.owner == ai_player,
    }
}

/// Whether a search for a combo line would start at `state`: a combo is live,
/// and the seat has not already searched this position.
pub(crate) fn search_pending(
    state: &GameState,
    ai_player: PlayerId,
    session: &AiSession,
    combos: &[CatalogCombo],
) -> bool {
    let Some((_, signature)) = live_pieces(state, ai_player, combos) else {
        return false;
    };
    let position = Position::of(state, ai_player, signature);
    !session
        .combo_searched
        .read()
        .ok()
        .and_then(|searched| searched.get(&ai_player).copied())
        .is_some_and(|memo| memo.covers(&position))
}

/// The card names of every live combo, and a signature of where those cards are.
/// `None` when no combo is live.
fn live_pieces(
    state: &GameState,
    ai_player: PlayerId,
    combos: &[CatalogCombo],
) -> Option<(Vec<String>, u64)> {
    let sight = Sight::new(state, ai_player);
    let usable = |name: &str| usable(&sight, ai_player, name);
    let mut pieces: Vec<String> = Vec::new();
    for combo in combos {
        if combo.cards.iter().all(|card| usable(card)) {
            for card in &combo.cards {
                if !pieces.iter().any(|piece| piece.eq_ignore_ascii_case(card)) {
                    pieces.push(card.clone());
                }
            }
        }
    }
    if pieces.is_empty() {
        return None;
    }
    // By name and zone, not by object: a token copy of a piece is not a new
    // position to search.
    let mut located: Vec<(String, Zone)> = state
        .objects
        .values()
        .filter(|object| {
            mine(state, object, ai_player)
                && pieces
                    .iter()
                    .any(|piece| piece.eq_ignore_ascii_case(&object.name))
                && sight.sees(object)
        })
        .map(|object| (object.name.to_lowercase(), object.zone))
        .collect();
    located.sort_unstable();
    located.dedup();
    let mut hasher = DefaultHasher::new();
    located.hash(&mut hasher);
    Some((pieces, hasher.finish()))
}

/// The cards the seat's rehearsals finished a won line with
/// ([`super::plan::Rehearsal::Wins`]): the only cards milled from its library
/// a line of the game may cast once that library is empty.
fn reserved_finish(session: &AiSession, ai_player: PlayerId) -> Vec<String> {
    let mut finish: Vec<String> = session
        .rehearsals(ai_player)
        .into_iter()
        .flat_map(|(_, rehearsal)| match rehearsal {
            super::plan::Rehearsal::Wins { finish, .. } => finish,
            _ => Vec::new(),
        })
        .collect();
    finish.sort_unstable();
    finish.dedup();
    finish
}

/// Search for a line that wins the game for `ai_player` from `state`, trying at
/// priority only the cards named in `pieces`. Every step of the returned line
/// was applied by the reducer, and the last one ended the game with `ai_player`
/// the winner. `finish` says which card milled from the seat's library a line
/// may cast once that library is empty.
pub(crate) fn find_winning_line(
    state: &GameState,
    ai_player: PlayerId,
    pieces: &[String],
    deadline: Deadline,
    finish: FinishRule<'_>,
) -> SearchOutcome {
    search_line(
        state,
        ai_player,
        pieces,
        deadline,
        MAX_WORK,
        finish,
        &HashSet::new(),
    )
    .outcome
}

/// [`find_winning_line`] within `max_work`, with what its lines made on the way.
/// `printed` are library cards a rehearsal printed from the deck list: guesses
/// the line reads as cards the seat cannot see.
pub(crate) fn search_line(
    state: &GameState,
    ai_player: PlayerId,
    pieces: &[String],
    deadline: Deadline,
    max_work: usize,
    finish: FinishRule<'_>,
    printed: &HashSet<ObjectId>,
) -> LineSearch {
    let mut search = Search::new(ai_player, pieces, deadline, max_work, finish);
    let outcome = search.run(state, printed);
    let (line_made, drive_start) = match outcome {
        SearchOutcome::Found(_) => (
            search.line_made.iter().copied().collect(),
            search.drive_start,
        ),
        SearchOutcome::NoLine | SearchOutcome::OutOfBudget => (BTreeSet::new(), None),
    };
    LineSearch {
        outcome,
        looped: search.ledger.offers > 0,
        recast: search.recast,
        made: search.made,
        line_made,
        drive_start,
    }
}

/// What [`search_line`] found, and the unbounded resources its lines took, by
/// the engine certificate's own axes ([`LoopCertificate::unbounded`]).
pub(crate) struct LineSearch {
    pub(crate) outcome: SearchOutcome,
    /// Whether the engine offered the seat a loop shortcut of its own on any
    /// line (CR 732.2a): the combo repeats, whether or not the certificate
    /// named anything it makes without bound.
    pub(crate) looped: bool,
    /// What the spells a looping line cast over again make happen each time
    /// ([`Search::recasts`]).
    pub(crate) recast: BTreeSet<AxisKey>,
    /// What any line the search tried took without bound: a search that found
    /// no win but made something is a combo with nothing to spend it on.
    pub(crate) made: BTreeSet<AxisKey>,
    /// What the line it found took without bound on the way to the win; empty
    /// when it found none.
    pub(crate) line_made: BTreeSet<AxisKey>,
    /// The index of the found line's first step played by a drive
    /// ([`super::drive`]), when it played one.
    pub(crate) drive_start: Option<usize>,
}

impl<'a> Search<'a> {
    fn new(
        player: PlayerId,
        pieces: &'a [String],
        deadline: Deadline,
        max_work: usize,
        finish: FinishRule<'a>,
    ) -> Self {
        Search {
            player,
            pieces,
            finish,
            finishers: Vec::new(),
            library_blind: HashSet::new(),
            drives: HashMap::new(),
            drive_start: None,
            work: 0,
            max_work,
            clock: Clock::Wall(deadline),
            trial_sites: Vec::new(),
            seen: HashMap::new(),
            stage_depth: 0,
            cut_short: false,
            made: BTreeSet::new(),
            recast: BTreeSet::new(),
            line_made: Vec::new(),
            outcomes_at_root: 0,
            unseen_at_root: HashSet::new(),
            hand_at_root: HashSet::new(),
            probe_takes: HashMap::new(),
            stage_baseline: None,
            ledger: Ledger::default(),
            probe_work: 0,
            attack_work: 0,
            attack_tried: HashSet::new(),
            billing: Billing::Line,
            #[cfg(test)]
            take_stats: TakeStats::default(),
            #[cfg(test)]
            main_order: false,
            #[cfg(test)]
            attack_trials: true,
        }
    }

    /// Whether the line that reached `state` drew a random outcome on the way
    /// that could have come out more than one way (a coin flip, CR 705.1; a
    /// die roll, CR 706.1; a card discarded at random from a hand of two). No
    /// player can know such a result before it is drawn, so a win that rested
    /// on one is no certified line, whatever the game's generator would have
    /// said: the search would have read the generator's hidden state. A draw
    /// that cannot vary (the last card of a hand discarded at random) is no
    /// such result.
    fn rests_on_chance(&self, state: &GameState) -> bool {
        state.rng.uncertain_outcome_draws() != self.outcomes_at_root
    }

    /// A search from `state`: its own iterative-deepening passes, then, only if
    /// they found no line, attacks tried from the resource offers they took
    /// ([`Self::attack_trials_after`]).
    fn run(&mut self, state: &GameState, printed: &HashSet<ObjectId>) -> SearchOutcome {
        self.begin(state, printed);
        match self.passes(state) {
            SearchOutcome::Found(steps) => SearchOutcome::Found(steps),
            outcome => {
                let sites = self.trial_sites.len();
                let found = self.attack_trials_after();
                tracing::debug!(
                    player = ?self.player,
                    sites,
                    trials = self.ledger.attacks,
                    found = found.is_some(),
                    attack_work = self.attack_work,
                    window = self.ledger.window,
                    "combo line attack trials"
                );
                match found {
                    Some(steps) => SearchOutcome::Found(steps),
                    None => outcome,
                }
            }
        }
    }

    /// What a search reads once, where it starts: what is random and what is
    /// hidden there, and the line's finishers.
    fn begin(&mut self, state: &GameState, printed: &HashSet<ObjectId>) {
        self.outcomes_at_root = state.rng.uncertain_outcome_draws();
        self.unseen_at_root = unseen_identities(state, self.player);
        self.hand_at_root = state.players[self.player.0 as usize]
            .hand
            .iter()
            .copied()
            .collect();
        let in_library = |id: &ObjectId| {
            state
                .objects
                .get(id)
                .is_some_and(|object| object.zone == Zone::Library)
        };
        // A rehearsal's library cards printed from the deck list are guesses,
        // so the line reads them as unseen; the cards it set out are known.
        self.unseen_at_root
            .extend(printed.iter().copied().filter(in_library));
        self.library_blind = self
            .unseen_at_root
            .iter()
            .copied()
            .filter(in_library)
            .collect();
        self.finishers = self.finishers_of(state);
    }

    /// The iterative-deepening passes of a search from `state`.
    fn passes(&mut self, state: &GameState) -> SearchOutcome {
        let search = self;
        let ai_player = search.player;
        for depth in DEPTHS {
            search.seen.clear();
            #[cfg(test)]
            search.take_stats.probed.clear();
            search.stage_depth = depth;
            search.cut_short = false;
            let mut path = Path::default();
            let reach = Reach {
                depth,
                stages_left: STAGES,
                free_declarations: 0,
                stage_board: search.stage_board(state),
            };
            let found = search.descend(state.clone(), reach, &mut path);
            tracing::debug!(
                player = ?ai_player,
                depth,
                found,
                work = search.work,
                steps = path.steps.len(),
                ledger = ?search.ledger,
                "combo line search pass"
            );
            if found {
                search.line_made = path.made;
                search.drive_start = path.drive_start;
                return SearchOutcome::Found(path.steps);
            }
            if search.spent() {
                return SearchOutcome::OutOfBudget;
            }
            // A pass that tried every line without stopping at its depth has shown
            // there is none; a deeper pass would walk the same tree.
            if !search.cut_short {
                return SearchOutcome::NoLine;
            }
        }
        SearchOutcome::OutOfBudget
    }
}

/// How a search ended.
pub(crate) enum SearchOutcome {
    /// A line the reducer played to a won game.
    Found(Vec<LineStep>),
    /// Every line the search can reach was tried and none wins.
    NoLine,
    /// The work, time or depth allowed ran out first.
    OutOfBudget,
}

/// The parts of an open loop-shortcut offer the search reads.
pub(super) struct Offer<'a> {
    certificate: &'a LoopCertificate,
    schema: &'a ShortcutDecisionSchema,
    declaration: Option<&'a DecisionTemplate>,
}

/// CR 732.2a: the shortcut offer the game is waiting on `player` to answer as
/// its proposer, if that is what it is waiting on. The one place this module
/// reads an offer: it mints none, and what it declares against one goes through
/// the reducer like any other declaration.
pub(super) fn own_offer(state: &GameState, player: PlayerId) -> Option<Offer<'_>> {
    match &state.waiting_for {
        WaitingFor::LoopShortcut {
            proposer,
            certificate,
            schema,
            declaration,
            ..
        } if *proposer == player => Some(Offer {
            certificate,
            schema,
            declaration: declaration.as_ref(),
        }),
        _ => None,
    }
}

/// CR 608.2c: whether `player` is resolving, for `source_id`, an exile of the
/// top card of its own library that may put that card into its hand, repeated
/// until a card is put into hand or two cards exiled this way share a name
/// (Tainted Pact).
fn walks_own_library_to_hand(state: &GameState, player: PlayerId, source_id: ObjectId) -> bool {
    state.resolution_stack.iter().any(|frame| {
        let ResolutionFrame::RepeatUntil(repeat) = frame else {
            return false;
        };
        let ability = &repeat.ability;
        ability.controller == player
            && ability.source_id == source_id
            && matches!(
                ability.repeat_until,
                Some(RepeatContinuation::UntilStopConditions {
                    stop_on_put_to_hand: true,
                    stop_on_duplicate_exiled_names: true,
                })
            )
            && matches!(
                &ability.effect,
                Effect::ExileTop {
                    player: TargetFilter::Controller,
                    count: QuantityExpr::Fixed { value: 1 },
                    ..
                }
            )
            && ability.sub_ability.as_deref().is_some_and(|put| {
                put.optional
                    && matches!(
                        &put.effect,
                        Effect::ChangeZone {
                            destination: Zone::Hand,
                            target: TargetFilter::ParentTarget,
                            ..
                        }
                    )
            })
    })
}

/// CR 401.2 + CR 613.1: `state` as a library walk would have left it had the
/// card at `exiled` been the last in the library and the card at `taken` been
/// exiled before it. The two printed cards trade places; each place keeps what
/// belongs to the zone it is in (its id, zone, timestamp, incarnation and
/// exile marks), so every zone list, exile link and zone-change entry by id
/// stays as the walk left it. No later step of the line names either id
/// ([`Path::hidden`]). Characteristics derived by the layers, such as a power
/// that counts the cards in exile (CR 604.3), are recomputed at once. `false`
/// when the two are not a card in hand and a card in exile.
fn swap_walk_taken_with_exiled(state: &mut GameState, taken: ObjectId, exiled: ObjectId) -> bool {
    let in_place =
        |id: ObjectId, zone: Zone| state.objects.get(&id).is_some_and(|o| o.zone == zone);
    if !in_place(taken, Zone::Hand) || !in_place(exiled, Zone::Exile) {
        return false;
    }
    let (Some(mut in_hand), Some(mut in_exile)) =
        (state.objects.remove(&taken), state.objects.remove(&exiled))
    else {
        unreachable!("both objects were just found in `state`");
    };
    std::mem::swap(&mut in_hand.id, &mut in_exile.id);
    std::mem::swap(&mut in_hand.zone, &mut in_exile.zone);
    std::mem::swap(&mut in_hand.timestamp, &mut in_exile.timestamp);
    std::mem::swap(&mut in_hand.incarnation, &mut in_exile.incarnation);
    std::mem::swap(&mut in_hand.exiled_by, &mut in_exile.exiled_by);
    std::mem::swap(
        &mut in_hand.entered_via_ability_source,
        &mut in_exile.entered_via_ability_source,
    );
    std::mem::swap(&mut in_hand.face_down, &mut in_exile.face_down);
    std::mem::swap(&mut in_hand.face_down_cause, &mut in_exile.face_down_cause);
    state.objects.insert(taken, in_exile);
    state.objects.insert(exiled, in_hand);
    state.layers_dirty.mark_full();
    engine::game::layers::flush_layers(state);
    true
}

/// A shortcut declaration the seat can make at one of its offers.
struct Declaration {
    action: GameAction,
    /// The kinds of unbounded resource it takes; none for a win or a repeat.
    kinds: Vec<Discriminant<ResourceAxis>>,
    /// The same resources as the certificate names them, for the record of
    /// what the line made ([`LineSearch`]).
    axes: Vec<AxisKey>,
    /// Whether the search takes it without weighing the alternative.
    by_rule: bool,
    /// The take of `action` the elimination probe already played to the
    /// table's acceptance on this very position, when it played one: the
    /// declaration made from this value uses it rather than playing the take
    /// again. Handed on only with the position it was played on, never looked
    /// up by a key.
    accepted: Option<Box<GameState>>,
}

/// The line under construction and the resources it has taken.
#[derive(Default)]
pub(super) struct Path {
    steps: Vec<LineStep>,
    /// The kinds of unbounded resource already taken on this line. A second
    /// offer of a kind the line already holds is declined: it has the mana, and
    /// more of it finds nothing new.
    taken: Vec<Discriminant<ResourceAxis>>,
    /// What those takes made, as the certificates named it. Read only for the
    /// record of a found line ([`LineSearch::line_made`]), never to order or
    /// prune the search.
    made: Vec<AxisKey>,
    /// The answer the line gave at each prompt it answered, by the position's
    /// [`lap_key`], latest last. A lap ends where it began, so the next lap
    /// meets the same positions, and the answers that closed the last lap come
    /// first within their rank ([`AnswerRank`]). Rewound with the steps.
    answers: Vec<(u64, GameAction)>,
    /// CR 401.2: the cards the line moved whose identity rests on hidden
    /// library order: every card an order-free library walk
    /// ([`Search::order_free_walk_answer`]) exiled that the seat could not see
    /// where the search started, and the card it put into hand. No later
    /// answer of the line names one. Rewound with the steps.
    pub(super) hidden: Vec<ObjectId>,
    /// The order-free library walks the line completed, each with the position
    /// it left. A win is certified only once it holds whichever card the walk
    /// had left in hand ([`Search::verify_walk_last_cards`]). Rewound with the
    /// steps.
    walks: Vec<WalkOutcome>,
    /// The index of the first step a drive played ([`super::drive`]), once
    /// the line drove: a line drives once. Rewound with the steps.
    drive_start: Option<usize>,
    /// CR 701.23a: the library cards the seat could not see where the search
    /// started that a search of its own library put where the line knows
    /// them, from `found_from` on ([`Self::found`]); earlier entries are ones
    /// a later search dropped. Rewound with the steps.
    found: Vec<ObjectId>,
    found_from: usize,
    /// The lands the line has cracked for another land ([`fetches_a_land`]),
    /// counted as each is activated, while its source is still there to read.
    /// Rewound with the steps.
    fetches: usize,
}

/// CR 401.2: an order-free library walk the line completed. Which of its
/// cards the walk put into hand rests on hidden order, so the line's win is
/// replayed with each other card it exiled in that place.
struct WalkOutcome {
    /// The position right after the walk put its last card into hand.
    after: GameState,
    /// The index of the line's first step after the walk.
    step_start: usize,
    /// The card the walk put into hand.
    taken: ObjectId,
    /// The cards the walk exiled that the seat could not see where the search
    /// started: in another library order any of them could have been the last.
    exiled: Vec<ObjectId>,
}

/// One answer of an order-free library walk ([`Search::order_free_walk_answer`]).
struct WalkStep {
    answer: GameAction,
    /// The cards the walk had exiled when it asked.
    exiled: Vec<ObjectId>,
}

/// How far a [`Path`] reached, to rewind it to.
#[derive(Clone, Copy)]
struct Mark {
    steps: usize,
    taken: usize,
    made: usize,
    answers: usize,
    hidden: usize,
    walks: usize,
    drive_start: Option<usize>,
    found: usize,
    found_from: usize,
    fetches: usize,
}

impl Path {
    fn mark(&self) -> Mark {
        Mark {
            steps: self.steps.len(),
            taken: self.taken.len(),
            made: self.made.len(),
            answers: self.answers.len(),
            hidden: self.hidden.len(),
            walks: self.walks.len(),
            drive_start: self.drive_start,
            found: self.found.len(),
            found_from: self.found_from,
            fetches: self.fetches,
        }
    }

    fn rewind(&mut self, mark: Mark) {
        self.steps.truncate(mark.steps);
        self.taken.truncate(mark.taken);
        self.made.truncate(mark.made);
        self.answers.truncate(mark.answers);
        self.hidden.truncate(mark.hidden);
        self.walks.truncate(mark.walks);
        self.drive_start = mark.drive_start;
        self.found.truncate(mark.found);
        self.found_from = mark.found_from;
        self.fetches = mark.fetches;
    }

    /// Whether the line played a drive.
    fn drove(&self) -> bool {
        self.drive_start.is_some()
    }

    /// CR 701.23a: the cards a search of the seat's own library found
    /// ([`Self::found`]): known wherever they go, though the seat could not
    /// see them where the search started.
    pub(super) fn found(&self) -> &[ObjectId] {
        &self.found[self.found_from..]
    }

    /// CR 701.23a + CR 701.24a: a search of the seat's own library at `state`
    /// found `cards`. The library is shuffled after it, so a card found
    /// earlier that is still in the library is unknown again.
    fn search_found(&mut self, state: &GameState, cards: &[ObjectId]) {
        let kept: Vec<ObjectId> = self
            .found()
            .iter()
            .copied()
            .filter(|id| {
                state
                    .objects
                    .get(id)
                    .is_some_and(|object| object.zone != Zone::Library)
            })
            .collect();
        self.found_from = self.found.len();
        for id in kept.into_iter().chain(cards.iter().copied()) {
            if !self.found().contains(&id) {
                self.found.push(id);
            }
        }
    }

    /// The answer the line last gave at a position with this [`lap_key`].
    fn answered_at(&self, key: u64) -> Option<&GameAction> {
        self.answers
            .iter()
            .rev()
            .find(|(at, _)| *at == key)
            .map(|(_, action)| action)
    }
}

/// Where a branch of the search stands: what it may still spend, and the board
/// its stage began with.
#[derive(Clone)]
struct Reach {
    /// Choices left in this stage.
    depth: usize,
    stages_left: usize,
    /// Shortcut declarations taken in a row just before this position.
    free_declarations: usize,
    /// The seat's permanents when the stage began, by name.
    stage_board: Rc<Vec<String>>,
}

/// How early the search tries an answer: earlier variants first. Within one
/// variant the long-lap orders break ties (a lap replay, an answer that puts
/// back or keeps castable what the lap spends, the colour the pieces ask for),
/// then the lower key, then the order the engine issued them in. Nothing
/// reorders across variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AnswerRank {
    /// The answer that most likely advances the line: the payoff once a
    /// resource is held, an opponent's face, accepting an optional effect, the
    /// line's own names, the largest X.
    Lead,
    /// A named card.
    Piece,
    /// An answer nothing here ranks.
    Plain,
    /// An unnamed card's cast once a resource is held; any other target.
    Spare,
    /// An unnamed card's activation once a resource is held.
    Last,
}

/// What a search spent its work on, logged with each pass so a line that runs
/// out of budget can be read without a debugger.
#[derive(Debug, Default)]
struct Ledger {
    /// Work by the kind of decision each apply answered (`WaitingFor` variant).
    work: BTreeMap<&'static str, usize>,
    /// Priority positions pruned as already searched to that depth.
    pruned: usize,
    /// Shortcut offers the seat received.
    offers: usize,
    /// Positions where an answer the line gave on its last lap was tried first.
    replays: usize,
    /// Offers an attack after a take was tried from.
    attacks: usize,
    /// Attack trials declined between the take and the witness: something would
    /// resolve there, or what is hidden changed.
    window: usize,
}

/// The caller's deadline, and the clock a search reads it on.
#[derive(Debug, Clone, Copy)]
enum Clock {
    /// The wall clock.
    Wall(Deadline),
    /// Test-only: a deadline at `limit` units of work billed to any allowance,
    /// so a test can put the deadline at an exact point of a search.
    #[cfg(test)]
    Work { limit: usize },
}

impl Clock {
    /// The caller's deadline as an engine deadline: none on the test clock,
    /// whose deadline is counted in work.
    fn deadline(self) -> Deadline {
        match self {
            Clock::Wall(deadline) => deadline,
            #[cfg(test)]
            Clock::Work { .. } => Deadline::none(),
        }
    }
}

/// A resource offer the search took, kept to try an attack from once the
/// search has found no line: the position at the offer, and the line's steps
/// to it.
struct TrialSite {
    state: GameState,
    steps: Vec<LineStep>,
    /// What the line made to reach the offer, and what the offer makes.
    made: Vec<AxisKey>,
}

/// The allowance a search's applies are billed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Billing {
    /// The lines the search explores: `work`, bounded by `max_work`.
    Line,
    /// A prompt's selections played ahead to order them: `probe_work`
    /// ([`PROBE_SHARE`]).
    Selections,
    /// A line finished in combat after a take: `attack_work`
    /// ([`ATTACK_SHARE`]).
    Attack,
}

pub(super) struct Search<'a> {
    pub(super) player: PlayerId,
    pieces: &'a [String],
    /// Which card milled from the seat's library a line may cast once that
    /// library is empty.
    finish: FinishRule<'a>,
    /// The cards that may finish a line that drove, by name: the graveyard
    /// finishers of the seat's deck list ([`payoff::graveyard_finishers`]), or
    /// the reserved names, each with how it finishes when the list shows it.
    finishers: Vec<(String, Option<FinishKind>)>,
    /// CR 401.2: the library cards the seat could not see where the search
    /// started. Wherever a line moves one, it may only be exiled as fodder
    /// ([`is_unfiltered_graveyard_fodder_prompt`]) or found by a search of
    /// the seat's own library ([`Path::found`]) until its owner's library is
    /// empty ([`Self::may_use_blind`]).
    library_blind: HashSet<ObjectId>,
    /// The drives already played from a priority position, by [`DriveKey`]:
    /// each deepening pass meets them again.
    drives: HashMap<DriveKey, Option<Drive>>,
    /// Where the drive of the found line began ([`LineSearch::drive_start`]).
    drive_start: Option<usize>,
    pub(super) work: usize,
    /// The work this search may spend.
    max_work: usize,
    /// The caller's deadline, and the clock it is read on.
    clock: Clock,
    /// The resource offers the search took that an attack may be tried from
    /// once it has found no line ([`Self::attack_trials_after`]).
    trial_sites: Vec<TrialSite>,
    /// Priority positions already searched, with the most depth each was
    /// searched to.
    seen: HashMap<u64, usize>,
    /// The depth a new stage starts with.
    stage_depth: usize,
    /// Whether this pass stopped at its depth limit with choices still open.
    cut_short: bool,
    /// What any line tried took without bound ([`LineSearch::made`]).
    made: BTreeSet<AxisKey>,
    /// What the spells a looping line cast over again make happen
    /// ([`LineSearch::recast`]).
    recast: BTreeSet<AxisKey>,
    /// What the line found took without bound ([`LineSearch::line_made`]).
    line_made: Vec<AxisKey>,
    /// The uncertain random outcomes the game had drawn where the search
    /// started ([`engine::types::game_state::GameRng::uncertain_outcome_draws`]).
    outcomes_at_root: u64,
    /// CR 401.2: the cards whose identity the seat could not see where the
    /// search started. Wherever a line moves one, the seat still does not know
    /// which card it is, though the search's copy of the game shows it.
    unseen_at_root: HashSet<ObjectId>,
    /// The seat's hand where the search started: a line casts one of these
    /// once to get it out, and again only as part of what it repeats
    /// ([`Self::recasts`]).
    hand_at_root: HashSet<ObjectId>,
    /// The takes the probe running now played to the table's acceptance, by
    /// count.
    probe_takes: HashMap<u32, Box<GameState>>,
    /// The living opponents before a reused take, for the `settle` it hands
    /// its accepted state to: that take's eliminations already happened, and
    /// they still start a new stage.
    stage_baseline: Option<usize>,
    ledger: Ledger,
    /// Work spent playing selections ahead, billed apart from `work`.
    probe_work: usize,
    /// Work spent trying to finish a line in combat, billed apart from `work`
    /// and `probe_work` ([`ATTACK_SHARE`]).
    attack_work: usize,
    /// The offer positions an attack after a take was already tried from: the
    /// trial is the same wherever the search reaches them from.
    attack_tried: HashSet<u64>,
    /// Which allowance applies are billed to now.
    billing: Billing,
    #[cfg(test)]
    take_stats: TakeStats,
    /// Test-only: order answers as the search did before the long-lap orders
    /// (no replay, no tie-breaks, no colour demand, no selections played ahead).
    #[cfg(test)]
    main_order: bool,
    /// Test-only: whether attacks after a take are tried.
    #[cfg(test)]
    attack_trials: bool,
}

/// Test-only counts of the takes a search played: by the elimination probe, and
/// again, by a probe or a declaration, at a position and count the probe had
/// already played.
#[cfg(test)]
#[derive(Debug, Default)]
struct TakeStats {
    probing: bool,
    probed: std::collections::HashSet<(u64, u32)>,
    replayed: usize,
}

/// Where a position stands once everything that is not the seat's own choice
/// has been played.
enum Settled {
    Won,
    Dead,
    /// The seat has a choice to make. `new_stage` says the line took an unbounded
    /// resource or eliminated an opponent on the way here.
    Choice {
        state: Box<GameState>,
        new_stage: bool,
        /// The seat's declaration at its own offer on `state`, when `settle`
        /// stopped there to let the search weigh it.
        offer: Option<Box<Declaration>>,
    },
}

impl Search<'_> {
    /// Whether the allowance applies are billed to now, or the caller's
    /// deadline, is spent.
    pub(super) fn spent(&self) -> bool {
        self.expired()
            || match self.billing {
                Billing::Line | Billing::Selections => self.work >= self.max_work,
                Billing::Attack => self.attack_work >= self.attack_allowance(),
            }
    }

    /// Whether the caller's deadline has passed.
    fn expired(&self) -> bool {
        match self.clock {
            Clock::Wall(deadline) => deadline.expired(),
            #[cfg(test)]
            Clock::Work { limit } => self.work + self.probe_work + self.attack_work >= limit,
        }
    }

    /// The work that may still be billed before the caller's deadline; `None`
    /// on the wall clock, where only whether it has passed can be known.
    fn work_before_deadline(&self) -> Option<usize> {
        match self.clock {
            Clock::Wall(_) => None,
            #[cfg(test)]
            Clock::Work { limit } => {
                Some(limit.saturating_sub(self.work + self.probe_work + self.attack_work))
            }
        }
    }

    /// Whether an apply costing `cost` would end before the caller's deadline.
    fn fits_in_time(&self, cost: usize) -> bool {
        !self.expired() && self.work_before_deadline().is_none_or(|left| cost <= left)
    }

    /// The caller's deadline as an engine deadline, and the applies of `cost`
    /// that fit before it.
    fn witness_time(&self, cost: usize) -> (Deadline, usize) {
        let deadline = self.clock.deadline();
        let applies = self
            .work_before_deadline()
            .map_or(usize::MAX, |left| left / cost.max(1));
        (deadline, applies)
    }

    /// The work the search may spend trying to finish lines in combat.
    fn attack_allowance(&self) -> usize {
        self.max_work / ATTACK_SHARE
    }

    /// Charge `cost` to the allowance applies are billed to now, under `kind`
    /// in the ledger.
    fn bill(&mut self, cost: usize, kind: &'static str) {
        match self.billing {
            Billing::Line => self.work += cost,
            Billing::Selections => self.probe_work += cost,
            Billing::Attack => self.attack_work += cost,
        }
        *self.ledger.work.entry(kind).or_default() += cost;
    }

    pub(super) fn apply(&mut self, state: &mut GameState, action: GameAction) -> bool {
        let cost = apply_cost(state, &action);
        // An attack trial never spends past its allowance or the caller's
        // deadline: an apply whose whole cost does not fit is not made, the
        // first take at an offer included.
        if self.billing == Billing::Attack
            && (self.attack_work.saturating_add(cost) > self.attack_allowance()
                || !self.fits_in_time(cost))
        {
            return false;
        }
        #[cfg(test)]
        if let GameAction::DeclareShortcut {
            count: IterationCount::Fixed(count),
            ..
        } = &action
        {
            let key = (position_key(state), *count);
            // A take played again, by a probe or a declaration, at a position
            // and count the probe already played.
            if self.take_stats.probed.contains(&key) {
                self.take_stats.replayed += 1;
            } else if self.take_stats.probing {
                self.take_stats.probed.insert(key);
            }
        }
        let kind = match self.billing {
            Billing::Line => state.waiting_for.variant_name(),
            Billing::Selections => "probe",
            Billing::Attack => "attack",
        };
        self.bill(cost, kind);
        apply_as_current_for_simulation(state, action).is_ok()
    }

    pub(super) fn is_piece(&self, state: &GameState, id: ObjectId) -> bool {
        state
            .objects
            .get(&id)
            .is_some_and(|object| self.names_piece(&object.name))
    }

    /// Whether `name` is one of the combo's pieces.
    pub(super) fn names_piece(&self, name: &str) -> bool {
        self.pieces
            .iter()
            .any(|piece| piece.eq_ignore_ascii_case(name))
    }

    /// Whether `name` is one of the line's finishers ([`Self::finishers`]).
    pub(super) fn is_finisher(&self, name: &str) -> bool {
        self.finishers
            .iter()
            .any(|(finisher, _)| finisher.eq_ignore_ascii_case(name))
    }

    /// Whether `name` is one of the line's finishers that finishes as `kind`
    /// does, or one whose way of finishing is not known.
    pub(super) fn finishes_as(&self, name: &str, kind: FinishKind) -> bool {
        self.finishers.iter().any(|(finisher, of)| {
            finisher.eq_ignore_ascii_case(name) && of.is_none_or(|of| of == kind)
        })
    }

    /// The names no escape cost may exile: the combo's pieces and the line's
    /// finishers ([`Self::finishers`]).
    pub(super) fn reserved_names(&self) -> impl Iterator<Item = &str> {
        self.pieces
            .iter()
            .map(String::as_str)
            .chain(self.finishers.iter().map(|(name, _)| name.as_str()))
    }

    /// Whether `id` was a library card the seat could not see where the
    /// search started ([`Self::library_blind`]).
    pub(super) fn is_blind(&self, id: ObjectId) -> bool {
        self.library_blind.contains(&id)
    }

    /// [`Self::is_blind`] on `path`: a card a search of the seat's own
    /// library found ([`Path::found`]) is no longer blind (CR 701.23a).
    pub(super) fn is_blind_on(&self, path: &Path, id: ObjectId) -> bool {
        self.is_blind(id) && !path.found().contains(&id)
    }

    /// CR 401.2: the cards the seat cannot see at `state` on `path`, for a
    /// [`Sight::with_blind`]: those it could not see where the search started
    /// ([`Self::unseen_at_root`]), but for the cards a search of its own
    /// library found and the blind cards [`Self::may_use_blind`] allows.
    pub(super) fn unseen_on(&self, state: &GameState, path: &Path) -> HashSet<ObjectId> {
        self.unseen_at_root
            .iter()
            .copied()
            .filter(|id| {
                !path.found().contains(id)
                    && !(self.is_blind(*id) && self.may_use_blind(state, *id))
            })
            .collect()
    }

    /// CR 701.23a: whether a search of the seat's own library may choose
    /// `cards`, which may be cards it could not see where the search started.
    /// Searching looks at every card of the library, so the line finds them
    /// whatever its order, as long as each is surely there: each one the
    /// seat's library, none a card the line may not name ([`Path::hidden`]),
    /// and for each name at least as many copies certain in the library
    /// ([`LibraryAccount::certain_in_library`]) as are chosen.
    fn finds_in_own_library(&self, state: &GameState, path: &Path, cards: &[ObjectId]) -> bool {
        let mut names: Vec<&str> = Vec::new();
        for id in cards {
            let Some(object) = state.objects.get(id) else {
                return false;
            };
            if object.owner != self.player
                || object.zone != Zone::Library
                || path.hidden.contains(id)
            {
                return false;
            }
            names.push(&object.name);
        }
        let unseen = self.unseen_on(state, path);
        let sight = Sight::with_blind(state, self.player, &unseen);
        let Some(account) = LibraryAccount::new(state, self.player, &sight) else {
            return false;
        };
        names.iter().all(|name| {
            let chosen = names
                .iter()
                .filter(|other| other.eq_ignore_ascii_case(name))
                .count();
            account.certain_in_library(name) >= u32::try_from(chosen).unwrap_or(u32::MAX)
        })
    }

    /// CR 401.2: whether a line may cast, activate or target `id`, a card the
    /// seat could not see in a library where the search started. Only once
    /// that library is empty, so no order of it could have kept the card
    /// there, and only a card the finish rule allows: any in a rehearsal, a
    /// reserved finisher in a game.
    fn may_use_blind(&self, state: &GameState, id: ObjectId) -> bool {
        let Some(object) = state.objects.get(&id) else {
            return false;
        };
        state.library_of(object.owner).is_empty()
            && match self.finish {
                FinishRule::Discover => true,
                FinishRule::Reserved(names) => names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&object.name)),
            }
    }

    /// Whether a line that reached `state` breaks what a certified line may
    /// rest on: a random outcome (CR 705.1, CR 706.1), a card the seat could
    /// not see on the stack before [`Self::may_use_blind`] allows it, or, given
    /// the library sizes before the last apply, a library that grew (a card
    /// that shuffles a graveyard into its library when milled, Gaea's Blessing).
    pub(super) fn breaches_firewall(
        &self,
        state: &GameState,
        path: &Path,
        libraries_before: Option<&[usize]>,
    ) -> bool {
        self.rests_on_chance(state)
            || libraries_before.is_some_and(|before| library_grew(before, state))
            || state.stack.iter().any(|entry| {
                self.is_blind_on(path, entry.source_id)
                    && !self.may_use_blind(state, entry.source_id)
            })
    }

    /// CR 701.17a + CR 603.2 + CR 614.6: whether milling the seat's library is
    /// proven unobserved by the cards milled, read as the seat saw the game
    /// where the search started ([`super::plan::LibraryAccount::mill_proof`]).
    pub(super) fn mill_proof(&self, state: &GameState) -> bool {
        let sight = Sight::with_blind(state, self.player, &self.unseen_at_root);
        super::plan::LibraryAccount::new(state, self.player, &sight)
            .is_some_and(|account| account.mill_proof(state).is_some())
    }

    /// The line's finishers: the graveyard finishers of the seat's deck list
    /// ([`payoff::graveyard_finishers`]), then any reserved name besides.
    fn finishers_of(&self, state: &GameState) -> Vec<(String, Option<FinishKind>)> {
        let faces: Vec<&engine::types::card::CardFace> =
            super::plan::deck_faces(state, self.player).collect();
        let mut finishers: Vec<(String, Option<FinishKind>)> =
            payoff::graveyard_finishers(faces.iter().copied())
                .into_iter()
                .map(|(face, kind)| (face.name.clone(), Some(kind)))
                .collect();
        if let FinishRule::Reserved(names) = self.finish {
            for name in names {
                if finishers
                    .iter()
                    .any(|(finisher, _)| finisher.eq_ignore_ascii_case(name))
                {
                    continue;
                }
                let kind = faces
                    .iter()
                    .find(|face| face.name.eq_ignore_ascii_case(name))
                    .and_then(|face| payoff::graveyard_finisher(face));
                finishers.push((name.clone(), kind));
            }
        }
        finishers
    }

    /// The aims a drive from `state` on `path` is tried with, most promising
    /// first. CR 104.2b: the seat mills itself only for a finisher that wins
    /// with an empty library, which surely reaches its graveyard or hand (one
    /// it sees outside its library, or a copy the deck list shows must be in
    /// the library that the finish rule lets the line cast once milled
    /// unseen), and only when no card of its library notices being milled.
    /// CR 121.4 + CR 704.5b: it mills its opponents only beside a finisher it
    /// sees outside its library that makes each of them draw, keeping in its
    /// own library the fewest cards such a finisher makes it draw
    /// ([`payoff::forced_draw_keep`]).
    fn drive_aims(&self, state: &GameState, path: &Path) -> Vec<Aim> {
        let unseen = self.unseen_on(state, path);
        let sight = Sight::with_blind(state, self.player, &unseen);
        let account = LibraryAccount::new(state, self.player, &sight);
        let seen_outside_library = |name: &str| {
            state.objects.values().any(|object| {
                object.owner == self.player
                    && matches!(
                        object.zone,
                        Zone::Hand | Zone::Graveyard | Zone::Battlefield
                    )
                    && object.name.eq_ignore_ascii_case(name)
                    && sight.sees(object)
            })
        };
        let finishers = |kind: FinishKind| {
            self.finishers
                .iter()
                .filter(move |(_, of)| *of == Some(kind))
                .map(|(name, _)| name.as_str())
        };
        let mut aims = Vec::new();
        let mill_proof = account
            .as_ref()
            .is_some_and(|account| account.mill_proof(state).is_some());
        let castable_once_milled = |name: &str| match self.finish {
            FinishRule::Discover => true,
            FinishRule::Reserved(names) => names
                .iter()
                .any(|reserved| reserved.eq_ignore_ascii_case(name)),
        };
        let in_library = |name: &str| {
            castable_once_milled(name)
                && account
                    .as_ref()
                    .is_some_and(|account| account.certain_in_library(name) >= 1)
        };
        if mill_proof
            && finishers(FinishKind::EmptyLibrary)
                .any(|name| in_library(name) || seen_outside_library(name))
        {
            aims.push(Aim::Own);
        }
        let keep = finishers(FinishKind::ForcedDraw)
            .filter(|name| seen_outside_library(name))
            .filter_map(|name| {
                super::plan::deck_faces(state, self.player)
                    .find(|face| face.name.eq_ignore_ascii_case(name))
                    .and_then(payoff::forced_draw_keep)
            })
            .min();
        if let Some(keep) = keep {
            aims.push(Aim::Opponents { keep });
        }
        aims
    }

    /// CR 702.40a + CR 702.138a: at the seat's priority with the stack empty,
    /// a line that has not driven yet plays its Escape + Storm engine forward
    /// ([`drive::run`]) for each aim, and searches on from where each drive
    /// stopped as a new stage, for the finisher.
    fn try_drives(&mut self, state: &GameState, reach: &Reach, path: &mut Path) -> bool {
        let open = path.drove()
            || reach.stages_left == 0
            || !state.stack.is_empty()
            || !matches!(state.waiting_for, WaitingFor::Priority { player } if player == self.player);
        if open || self.spent() || !drive::eligible(state, self.player, self.pieces) {
            return false;
        }
        for aim in self.drive_aims(state, path) {
            let key = DriveKey::of(state, aim, path);
            let drive = match self.drives.get(&key) {
                Some(drive) => drive.clone(),
                None => {
                    let drive = drive::run(self, state, path, aim);
                    self.drives.insert(key, drive.clone());
                    drive
                }
            };
            let Some(Drive {
                state: driven,
                steps,
            }) = drive
            else {
                continue;
            };
            let mark = path.mark();
            path.drive_start = Some(path.steps.len());
            path.steps.extend(steps);
            let below = Reach {
                depth: self.stage_depth,
                stages_left: reach.stages_left - 1,
                free_declarations: 0,
                stage_board: self.stage_board(&driven),
            };
            if self.descend(driven, below, path) {
                return true;
            }
            path.rewind(mark);
        }
        false
    }

    fn opponents_alive(&self, state: &GameState) -> usize {
        state
            .players
            .iter()
            .filter(|seat| seat.id != self.player && !seat.is_eliminated)
            .count()
    }

    /// The life the living opponents have between them.
    fn opponents_life(&self, state: &GameState) -> u32 {
        state
            .players
            .iter()
            .filter(|seat| seat.id != self.player && !seat.is_eliminated)
            .map(|seat| u32::try_from(seat.life.max(0)).unwrap_or(0))
            .sum()
    }

    /// Record one of the seat's own actions, taken at `state`.
    fn record(&self, path: &mut Path, state: &GameState, action: &GameAction) {
        path.fetches += usize::from(fetches_a_land(state, action));
        path.steps.push(LineStep::at(state, self.player, action));
    }

    /// What the spells the line cast over again on its way to `state` make
    /// happen. A card the line started with in hand is cast once to get it out;
    /// every other cast is part of what the line repeats. No ability makes
    /// these events, so the ability graph shows none of them
    /// ([`super::payoff::events_of`]): casting a spell is one (CR 601.2i), and a
    /// permanent spell that resolves enters the battlefield (CR 608.3a).
    fn recasts(&self, state: &GameState, path: &Path) -> BTreeSet<AxisKey> {
        let mut out_of_hand: HashSet<ObjectId> = HashSet::new();
        let mut events = BTreeSet::new();
        for id in path.steps.iter().filter_map(LineStep::cast) {
            if self.hand_at_root.contains(&id) && out_of_hand.insert(id) {
                continue;
            }
            let Some(object) = state.objects.get(&id) else {
                continue;
            };
            events.insert(AxisKey::Casts);
            if object
                .card_types
                .core_types
                .iter()
                .any(|core_type| core_type.is_permanent_type())
            {
                events.insert(AxisKey::Etb);
            }
        }
        events
    }

    /// The declaration the seat can make at its own shortcut offer. `None` when
    /// the offer is one to decline: a draw, somebody else's win, or more of a
    /// resource the line already holds.
    fn declaration(&mut self, state: &GameState, path: &Path) -> Option<Declaration> {
        let Offer {
            certificate,
            schema,
            declaration,
        } = own_offer(state, self.player)?;
        // The engine's own suggested declaration: no pin is built here.
        let template = schema.suggestion(declaration).cloned();
        let resource = certificate.win_kind == Some(WinKind::Advantage);
        let (count, kinds) = if resource {
            let mut kinds: Vec<Discriminant<ResourceAxis>> =
                certificate.unbounded.iter().map(discriminant).collect();
            kinds.dedup();
            if kinds.iter().all(|kind| path.taken.contains(kind)) {
                return None;
            }
            let makes_objects = certificate
                .unbounded
                .iter()
                .any(|axis| matches!(axis, ResourceAxis::TokensCreated));
            let repetitions = if makes_objects {
                OBJECT_REPETITIONS
            } else {
                self.opponents_life(state)
                    .saturating_mul(RESOURCE_REPETITIONS_PER_LIFE)
            };
            (repetitions.min(schema.deliverable_capacity), kinds)
        } else {
            match schema.iteration_count {
                IterationCount::Fixed(count) => (count, Vec::new()),
                // A draw, or a win that is somebody else's.
                IterationCount::WithoutEnd => return None,
            }
        };
        // The engine suggests the most laps the seat survives, and a resource
        // take is sized by the opponents' life; either may run past an
        // opponent's elimination.
        let (trimmed, accepted) = self.laps_to_first_elimination(state, count, template.clone());
        let (count, kinds) = match trimmed {
            // A take that eliminates an opponent is a kill, not a resource the
            // line holds: the next opponent is a new stage, which may take the
            // same kind of offer again.
            Some(laps) => (laps, Vec::new()),
            None => (count, kinds),
        };
        let axes: Vec<AxisKey> = if kinds.is_empty() {
            Vec::new()
        } else {
            let axes: BTreeSet<AxisKey> = certificate.unbounded.iter().map(AxisKey::from).collect();
            axes.into_iter().collect()
        };
        (count > 0).then(|| Declaration {
            action: GameAction::DeclareShortcut {
                count: IterationCount::Fixed(count),
                template,
            },
            kinds,
            axes,
            // A count that ends the game, and a resource, are always worth
            // taking. A plain repeat of what the seat just did is not: the next
            // lap may need it aimed somewhere else.
            by_rule: resource || certificate.win_kind.is_some(),
            accepted,
        })
    }

    /// CR 732.2a + CR 800.4a: the fewest laps of a take of `laps` that eliminate
    /// an opponent, or `None` when the take eliminates none (or wins the game).
    ///
    /// A shortcut is a sequence of choices that may be legally taken, and once
    /// an opponent has left the game, a lap aimed at them is not one: its
    /// choices, pinned for the board the offer was made on, land elsewhere (a
    /// Walking Ballista left with no opponent to target shoots itself). So the
    /// line takes laps only up to the first elimination, and the search goes on
    /// from there as a new stage, which offers the loop again.
    fn laps_to_first_elimination(
        &mut self,
        state: &GameState,
        laps: u32,
        template: Option<DecisionTemplate>,
    ) -> (Option<u32>, Option<Box<GameState>>) {
        let alive = self.opponents_alive(state);
        if laps == 0 || alive < 2 {
            // Eliminating the last opponent wins the game (CR 104.2a).
            return (None, None);
        }
        self.probe_takes.clear();
        let found = self.probe_first_elimination(state, laps, template, alive);
        // The probe's take of the count declared here goes with the declaration.
        let accepted = self.probe_takes.remove(&found.unwrap_or(laps));
        self.probe_takes.clear();
        (found, accepted)
    }

    /// [`Self::laps_to_first_elimination`]'s probe: the bisection over takes.
    fn probe_first_elimination(
        &mut self,
        state: &GameState,
        laps: u32,
        template: Option<DecisionTemplate>,
        alive: usize,
    ) -> Option<u32> {
        if !self.take_eliminates(state, laps, &template, alive)? {
            return None;
        }
        // The fewest laps that still eliminate an opponent; `laps` does.
        let (mut low, mut high) = (1, laps);
        while low < high {
            let middle = low + (high - low) / 2;
            if self.take_eliminates(state, middle, &template, alive) == Some(true) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        Some(high)
    }

    /// Whether a take of `laps` at the seat's offer on `state`, accepted by the
    /// opponents (CR 732.2c), leaves fewer than `alive` of them in a game that
    /// goes on. The accepted take is kept, whatever it did, for the declaration
    /// [`Self::laps_to_first_elimination`] hands it to. `None` when the take is
    /// refused or the budget runs out.
    fn take_eliminates(
        &mut self,
        state: &GameState,
        laps: u32,
        template: &Option<DecisionTemplate>,
        alive: usize,
    ) -> Option<bool> {
        #[cfg(test)]
        {
            self.take_stats.probing = true;
        }
        let probe = self.accepted_take(state, laps, template);
        #[cfg(test)]
        {
            self.take_stats.probing = false;
        }
        let probe = probe?;
        // A take that ends the game eliminates no one the line goes on from; it
        // is kept like any other, so its declaration doesn't play it again.
        let eliminates = !matches!(probe.waiting_for, WaitingFor::GameOver { .. })
            && self.opponents_alive(&probe) < alive;
        self.probe_takes.insert(laps, Box::new(probe));
        Some(eliminates)
    }

    /// CR 732.2b + CR 732.2c: a copy of `state` after the seat declares `laps`
    /// at its offer there and every opponent accepts. `None` when the engine
    /// refuses the declaration or the budget runs out.
    fn accepted_take(
        &mut self,
        state: &GameState,
        laps: u32,
        template: &Option<DecisionTemplate>,
    ) -> Option<GameState> {
        let mut take = state.clone();
        let declare = GameAction::DeclareShortcut {
            count: IterationCount::Fixed(laps),
            template: template.clone(),
        };
        // The engine refuses a declaration by handing priority back (the apply
        // still succeeds), so what follows the apply is read, not assumed.
        if !self.apply(&mut take, declare)
            || !matches!(
                take.waiting_for,
                WaitingFor::RespondToShortcut { .. } | WaitingFor::GameOver { .. }
            )
        {
            return None;
        }
        while let WaitingFor::RespondToShortcut { player, .. } = &take.waiting_for {
            if *player == self.player || self.spent() {
                return None;
            }
            let accept = GameAction::RespondToShortcut {
                response: ShortcutResponse::Accept,
            };
            if !self.apply(&mut take, accept) {
                return None;
            }
        }
        Some(take)
    }

    /// Play everything that is not the seat's own choice: the opponents pass
    /// and accept, the seat's stack resolves, and the seat's shortcut offers are
    /// answered by rule.
    fn settle(&mut self, mut state: GameState, path: &mut Path) -> Settled {
        let opponents = self
            .stage_baseline
            .take()
            .unwrap_or_else(|| self.opponents_alive(&state));
        let mut new_stage = false;
        // A resource the line has declared for, and the position a refused take
        // would leave. The engine can accept a declaration and still deliver no
        // repetition, so the resource counts as taken only once the board shows
        // it.
        let mut awaited: Option<(Vec<Discriminant<ResourceAxis>>, Vec<AxisKey>, u64)> = None;
        // The declaration `settle` stops at for the search to weigh.
        let mut held_offer: Option<Box<Declaration>> = None;
        let mut libraries = library_sizes(&state);
        loop {
            // CR 401.2: what a line may not rest on, read after every apply.
            // A library growing matters only once the line has milled.
            if self.breaches_firewall(&state, path, path.drove().then_some(libraries.as_slice())) {
                return Settled::Dead;
            }
            libraries = library_sizes(&state);
            // CR 104.2: only a game the seat won certifies a line. Read before the
            // budget, so the apply that won the game is not thrown away. A line
            // through a library walk wins only if it wins with whichever card
            // the walk left in hand (CR 401.2). That check still runs here, ahead
            // of the budget: `verify_walk_last_cards` replays the line and checks
            // the work budget and deadline itself, so it fails closed at the
            // budget's edge.
            if let WaitingFor::GameOver { winner } = &state.waiting_for {
                return if *winner == Some(self.player)
                    && !self.rests_on_chance(&state)
                    && self.verify_walk_last_cards(path)
                {
                    Settled::Won
                } else {
                    Settled::Dead
                };
            }
            if self.spent() {
                return Settled::Dead;
            }
            // CR 401.2 + CR 608.2c: an own-library walk whose answers no
            // library order changes is played out here, one answer per
            // repetition, and takes none of the search's depth.
            if let Some(step) = self.order_free_walk_answer(&state) {
                self.record(path, &state, &step.answer);
                let held_before = self.hand_of(&state);
                let completes = step.answer == GameAction::DecideOptionalEffect { accept: true };
                if !self.apply(&mut state, step.answer) {
                    return Settled::Dead;
                }
                // CR 401.2: in another library order any card the walk exiled
                // could have been the one it puts into hand, so neither those
                // exiled cards nor the one taken may be named.
                let taken: Vec<ObjectId> = self
                    .hand_of(&state)
                    .into_iter()
                    .filter(|id| !held_before.contains(id))
                    .collect();
                let unseen_exiled: Vec<ObjectId> = step
                    .exiled
                    .into_iter()
                    .filter(|id| self.unseen_at_root.contains(id))
                    .collect();
                for &id in unseen_exiled.iter().chain(&taken) {
                    if !path.hidden.contains(&id) {
                        path.hidden.push(id);
                    }
                }
                if completes {
                    // The walk put one card into hand, or the line cannot say
                    // which card that was.
                    let &[taken] = taken.as_slice() else {
                        return Settled::Dead;
                    };
                    let exiled = unseen_exiled
                        .into_iter()
                        .filter(|&id| {
                            id != taken
                                && state
                                    .objects
                                    .get(&id)
                                    .is_some_and(|object| object.zone == Zone::Exile)
                        })
                        .collect();
                    path.walks.push(WalkOutcome {
                        after: state.clone(),
                        step_start: path.steps.len(),
                        taken,
                        exiled,
                    });
                }
                continue;
            }
            let action = match &state.waiting_for {
                _ if own_offer(&state, self.player).is_some() => {
                    self.ledger.offers += 1;
                    let recast = self.recasts(&state, path);
                    self.recast.extend(recast);
                    let offer = self.declaration(&state, path);
                    if offer.as_ref().is_some_and(|offer| !offer.by_rule) {
                        // To repeat or not is the seat's choice.
                        held_offer = offer.map(Box::new);
                        break;
                    }
                    // A take that makes an unbounded resource may make an
                    // attack lethal. The offer is kept, and an attack tried from
                    // it only once the search has found no line.
                    if let Some(offer) = &offer {
                        self.keep_trial_site(&state, path, &offer.kinds, &offer.axes);
                    }
                    if let Some(Declaration {
                        action: declare,
                        kinds,
                        axes,
                        accepted,
                        ..
                    }) = offer
                    {
                        // CR 732.2b: a declaration the engine takes opens the other
                        // players' window or ends the game. One it refuses hands
                        // priority back and still returns `Ok`, so the result is
                        // read, not assumed.
                        let taken = accepted.map(|take| *take).or_else(|| {
                            let mut taken = state.clone();
                            (self.apply(&mut taken, declare.clone())
                                && matches!(
                                    taken.waiting_for,
                                    WaitingFor::RespondToShortcut { .. }
                                        | WaitingFor::GameOver { .. }
                                ))
                            .then_some(taken)
                        });
                        if let Some(taken) = taken {
                            if !kinds.is_empty() {
                                // A second offer arises only from a board the first
                                // take changed.
                                if let Some((earlier, made, _)) = awaited.take() {
                                    path.taken.extend(earlier);
                                    self.made.extend(made.iter().copied());
                                    path.made.extend(made);
                                    new_stage = true;
                                }
                                let mut declined = state.clone();
                                if self.apply(&mut declined, GameAction::DeclineShortcut) {
                                    awaited = Some((kinds, axes, position_key(&declined)));
                                }
                            }
                            self.record(path, &state, &declare);
                            state = taken;
                            continue;
                        }
                    }
                    self.record(path, &state, &GameAction::DeclineShortcut);
                    GameAction::DeclineShortcut
                }
                WaitingFor::Priority { player } if *player == self.player => {
                    if state.stack.is_empty() {
                        break;
                    }
                    // CR 117.4: the seat's own object resolves once everyone passes.
                    self.record(path, &state, &GameAction::PassPriority);
                    GameAction::PassPriority
                }
                // CR 117.3d: the line assumes each opponent passes.
                WaitingFor::Priority { .. } => GameAction::PassPriority,
                // CR 732.2c: and accepts the shortcut the seat proposed.
                WaitingFor::RespondToShortcut { player, .. } if *player != self.player => {
                    GameAction::RespondToShortcut {
                        response: ShortcutResponse::Accept,
                    }
                }
                other => {
                    // The simulation applies an answer as the first player the
                    // prompt waits on, so a prompt is the seat's to answer only
                    // when the seat is the only one it waits on.
                    if other.acting_players() == [self.player] {
                        break;
                    }
                    // A choice the line cannot make: an opponent's, or one several
                    // players make at once.
                    return Settled::Dead;
                }
            };
            if !self.apply(&mut state, action) {
                return Settled::Dead;
            }
        }
        if let Some((kinds, made, refused)) = awaited {
            if position_key(&state) != refused {
                path.taken.extend(kinds);
                self.made.extend(made.iter().copied());
                path.made.extend(made);
                new_stage = true;
            }
        }
        new_stage |= self.opponents_alive(&state) < opponents;
        Settled::Choice {
            state: Box::new(state),
            new_stage,
            offer: held_offer,
        }
    }

    /// The only opponent in a game of two seats, while they are still in it.
    /// The combat finish certifies attacks at one player only (the engine's
    /// witness does, see [`Self::worst_block`]).
    fn only_opponent(&self, state: &GameState) -> Option<PlayerId> {
        if state.players.len() != 2 || state.format_config.team_based {
            return None;
        }
        state
            .players
            .iter()
            .find(|seat| seat.id != self.player && !seat.is_eliminated)
            .map(|seat| seat.id)
    }

    /// Keep the seat's resource offer on `state` to try an attack from, once
    /// the search has found no line. `kinds` are the unbounded resources the
    /// offer's by-rule declaration takes; none for an offer that is no
    /// resource. Kept in the seat's precombat main phase of a two-seat game,
    /// once per offer position, up to [`MAX_TRIAL_SITES`]. Keeping one plays
    /// nothing. `axes` names what `kinds` are, for the record of the line.
    ///
    /// CR 401.2: never kept after a library walk. An attack's power and
    /// triggers may rest on which card the walk left in hand, and the combat
    /// finish does not replay the line with each card that could have been
    /// the last ([`Self::verify_walk_last_cards`]).
    fn keep_trial_site(
        &mut self,
        state: &GameState,
        path: &Path,
        kinds: &[Discriminant<ResourceAxis>],
        axes: &[AxisKey],
    ) {
        #[cfg(test)]
        if !self.attack_trials {
            return;
        }
        if kinds.is_empty()
            || !path.walks.is_empty()
            || self.billing != Billing::Line
            || self.trial_sites.len() >= MAX_TRIAL_SITES
            || state.phase != Phase::PreCombatMain
            || self.only_opponent(state).is_none()
            || !self.attack_tried.insert(position_key(state))
        {
            return;
        }
        let mut made = path.made.clone();
        made.extend_from_slice(axes);
        self.trial_sites.push(TrialSite {
            state: state.clone(),
            steps: path.steps.clone(),
            made,
        });
    }

    /// The search found no line: try an attack from each offer it kept, in the
    /// order it took them, until one wins or the attack allowance
    /// ([`ATTACK_SHARE`]) or the caller's deadline is spent. Nothing here goes
    /// ahead of the search's own order: every line the search would find, it
    /// has found already, in the time and work it had without the trials.
    fn attack_trials_after(&mut self) -> Option<Vec<LineStep>> {
        for site in std::mem::take(&mut self.trial_sites) {
            self.billing = Billing::Attack;
            let spent = self.spent();
            let trial = if spent {
                None
            } else {
                self.ledger.attacks += 1;
                self.attack_trial(&site)
            };
            self.billing = Billing::Line;
            if spent {
                break;
            }
            if let Some(trial) = trial {
                self.line_made = site.made;
                let mut steps = site.steps;
                steps.extend(trial);
                return Some(steps);
            }
        }
        None
    }

    /// One attack trial from a kept offer. Two takes on copies measure what a
    /// repetition adds to the seat's attack (a hasty token, a counter on an
    /// attacker). If it adds any, the take that makes the attack lethal through
    /// the worst block the opponent's untapped creatures could make is played,
    /// and the line finished in combat from where the take leaves it
    /// ([`Self::finish_in_combat`]).
    ///
    /// CR 400.2 + CR 401.2 + CR 402.3: a take must leave everything hidden as it
    /// was (`engine::ai_support::hidden_information_footprint`: libraries,
    /// hands, private looks and reveals, the random stream), or the trial
    /// declines: what it measured could rest on what the seat cannot know.
    fn attack_trial(&mut self, site: &TrialSite) -> Option<Vec<LineStep>> {
        let state = &site.state;
        let hidden = engine::ai_support::hidden_information_footprint(state);
        let Offer {
            schema,
            declaration,
            ..
        } = own_offer(state, self.player)?;
        let template = schema.suggestion(declaration).cloned();
        let room = schema.deliverable_capacity.min(MAX_ATTACK_REPETITIONS);
        if room < 2 * ATTACK_PROBE {
            return None;
        }
        let take = |search: &mut Self, laps: u32| {
            let taken = search.accepted_take(state, laps, &template)?;
            let unchanged = engine::ai_support::hidden_information_footprint(&taken) == hidden;
            if !unchanged {
                search.ledger.window += 1;
            }
            unchanged.then_some(taken)
        };
        let first = take(self, ATTACK_PROBE)?;
        let second = take(self, 2 * ATTACK_PROBE)?;
        let laps = self.laps_for_attack(&first, &second, room)?;
        let taken = match laps {
            ATTACK_PROBE => first,
            laps if laps == 2 * ATTACK_PROBE => second,
            laps => take(self, laps)?,
        };
        let mut trial = Path::default();
        let declare = GameAction::DeclareShortcut {
            count: IterationCount::Fixed(laps),
            template,
        };
        self.record(&mut trial, state, &declare);
        let finish = self.finish_in_combat(taken)?;
        trial.steps.extend(finish);
        Some(trial.steps)
    }

    /// The repetitions that make the seat's attack lethal, read off takes of
    /// [`ATTACK_PROBE`] (`first`) and twice that (`second`): the attack grows by
    /// the difference over those repetitions, whatever the loop was in the
    /// middle of when it was offered. CR 509.1a: each untapped creature the
    /// opponent controls may block one attacker, and the worst block stops the
    /// strongest, so the attack must reach the opponent's life plus that much.
    /// `None` when the attack does not grow, or needs more than `room`.
    fn laps_for_attack(&self, first: &GameState, second: &GameState, room: u32) -> Option<u32> {
        let opponent = self.only_opponent(second)?;
        let attack = |state: &GameState| combat_ai::attack_power(state, self.player);
        let growth = attack(second) - attack(first);
        if growth <= 0 {
            return None;
        }
        let life = second
            .players
            .iter()
            .find(|seat| seat.id == opponent)
            .map_or(0, |seat| i64::from(seat.life.max(0)));
        let blockers = second
            .battlefield
            .iter()
            .filter_map(|id| second.objects.get(id))
            .filter(|object| {
                object.controller == opponent
                    && !object.tapped
                    && object.card_types.core_types.contains(&CoreType::Creature)
            })
            .count();
        let strongest = combat_ai::strongest_attacker_power(second, self.player);
        let short = life
            .saturating_add(strongest.saturating_mul(i64::try_from(blockers).ok()?))
            .saturating_sub(attack(first));
        // The repetitions past the first take that close the gap, rounded up.
        let more = u64::try_from(short.max(0))
            .ok()?
            .saturating_mul(u64::from(ATTACK_PROBE));
        let more = more.div_ceil(u64::try_from(growth).ok()?);
        u32::try_from(more)
            .ok()
            .and_then(|more| more.checked_add(ATTACK_PROBE))
            .filter(|laps| *laps <= room)
    }

    /// CR 506.1 + CR 117.4: play on from `state`, where a take left the game,
    /// through combat. The seat attacks the opponent with every creature that
    /// can (CR 508.1a); the opponent blocks as the engine's witness found worst
    /// for the seat (CR 509.1), and combat damage is dealt (CR 510.1). The
    /// seat's steps, when the reducer ends the game with the seat the winner
    /// (CR 104.2a).
    ///
    /// The window from the take to the witness is closed: the take must leave
    /// the seat its open precombat main phase, and on the way to the witness
    /// players only pass priority on an empty stack, which moves the game step
    /// by step to the declaration of attackers (CR 117.4). Nothing resolves
    /// there (a trigger at the beginning of combat would; so would one the
    /// take's last lap left on the stack), no prompt is answered, and what is
    /// hidden stays as it was (`hidden_information_footprint`, the random
    /// stream included). Anything else declines the finish: what the attack
    /// meets is then known to the seat, whatever it is.
    fn finish_in_combat(&mut self, mut state: GameState) -> Option<Vec<LineStep>> {
        let opponent = self.only_opponent(&state)?;
        if !at_open_main(&state, self.player) || state.phase != Phase::PreCombatMain {
            self.ledger.window += 1;
            return None;
        }
        let hidden = engine::ai_support::hidden_information_footprint(&state);
        let life = state
            .players
            .iter()
            .find(|seat| seat.id == opponent)
            .map_or(0, |seat| seat.life);
        // Not even an unblocked attack would kill: no combat to play.
        if combat_ai::attack_power(&state, self.player) < i64::from(life) {
            return None;
        }
        let mut finish = Path::default();
        let mut block: Option<Vec<(ObjectId, ObjectId)>> = None;
        loop {
            if let WaitingFor::GameOver { winner } = &state.waiting_for {
                return (*winner == Some(self.player) && !self.rests_on_chance(&state))
                    .then_some(finish.steps);
            }
            let in_combat = matches!(
                state.phase,
                Phase::PreCombatMain
                    | Phase::BeginCombat
                    | Phase::DeclareAttackers
                    | Phase::DeclareBlockers
                    | Phase::CombatDamage
            );
            if !in_combat || self.spent() {
                return None;
            }
            let before_attack = block.is_none();
            let action = match &state.waiting_for {
                // Before the attack a pass may only move the step: with an
                // object on the stack it would resolve it.
                WaitingFor::Priority { .. } if before_attack && !state.stack.is_empty() => {
                    self.ledger.window += 1;
                    return None;
                }
                WaitingFor::Priority { player } if *player == self.player => {
                    self.record(&mut finish, &state, &GameAction::PassPriority);
                    GameAction::PassPriority
                }
                WaitingFor::Priority { .. } => GameAction::PassPriority,
                WaitingFor::DeclareAttackers { .. }
                    if engine::ai_support::hidden_information_footprint(&state) != hidden =>
                {
                    self.ledger.window += 1;
                    return None;
                }
                WaitingFor::DeclareAttackers {
                    player,
                    valid_attacker_ids,
                    valid_attack_targets,
                    valid_attack_targets_by_attacker,
                    ..
                } if *player == self.player => {
                    let at = AttackTarget::Player(opponent);
                    let attacks: Vec<(ObjectId, AttackTarget)> = valid_attacker_ids
                        .iter()
                        .filter(|id| match valid_attack_targets_by_attacker {
                            Some(targets) => {
                                targets.get(id).is_some_and(|targets| targets.contains(&at))
                            }
                            None => valid_attack_targets.contains(&at),
                        })
                        .map(|id| (*id, at))
                        .collect();
                    block = Some(self.worst_block(&state, &attacks)?);
                    let declare = GameAction::DeclareAttackers {
                        attacks,
                        bands: Vec::new(),
                    };
                    self.record(&mut finish, &state, &declare);
                    declare
                }
                // The opponent's choice, not the seat's step: the line holds
                // against every block, and plays the worst.
                WaitingFor::DeclareBlockers { player, .. } if *player == opponent => {
                    GameAction::DeclareBlockers {
                        assignments: block.take()?,
                    }
                }
                _ => {
                    if before_attack {
                        self.ledger.window += 1;
                    }
                    return None;
                }
            };
            if !self.apply(&mut state, action) {
                return None;
            }
        }
    }

    /// CR 508.1 + CR 509.1 + CR 510.1: the block the opponent could make that
    /// leaves them the most life, when the attack wins through every legal
    /// block. The engine's witness replays `attacks`, declared at `state`,
    /// through every legal block and combat damage, and says whether each
    /// replay ended the game with the seat the winner (CR 104.2a): a block that
    /// costs the defender their whole life does not, if an effect keeps them in
    /// the game (Platinum Angel, CR 101.2). It declines what it cannot replay
    /// exactly (trample, a creature that blocks more than one, a trigger or a
    /// damage replacement on the way), and so does the finish. It debits every
    /// reducer apply it makes to what the attack allowance has left, and stops
    /// there or at the caller's deadline.
    ///
    /// Like every line, the win holds if the opponent passes priority
    /// (CR 117.3d): a win through every legal block if the opponent passes
    /// priority. A Fog, a blocker cast with flash, or any other response is
    /// outside it, as a response to any certified line is.
    fn worst_block(
        &mut self,
        state: &GameState,
        attacks: &[(ObjectId, AttackTarget)],
    ) -> Option<Vec<(ObjectId, ObjectId)>> {
        if self.billing != Billing::Attack {
            return None;
        }
        let cost = apply_cost(state, &GameAction::PassPriority);
        let left = self.attack_allowance().saturating_sub(self.attack_work);
        let (deadline, in_time) = self.witness_time(cost);
        let mut budget = SwarmWitnessBudget::new((left / cost).min(in_time), deadline);
        let verdict = adversarial_swarm_witness_within(state, self.player, attacks, &mut budget);
        self.bill(budget.applies.saturating_mul(cost), "witness");
        match verdict {
            SwarmWitnessResult::GuaranteedAttackerWin(witness)
                if witness.binds_declaration(state, attacks) =>
            {
                Some(
                    witness
                        .worst_declaration
                        .iter()
                        .map(|(blocker, attacker)| (blocker.object_id, attacker.object_id))
                        .collect(),
                )
            }
            _ => None,
        }
    }

    /// CR 401.1 + CR 401.2 + CR 608.2c: the one answer at a "you may put that
    /// card into your hand" prompt of an own-library walk that stops once a
    /// card is put into hand or two exiled cards share a name (Tainted Pact),
    /// when no library order can change it. That holds when the seat can show
    /// from its deck list ([`super::plan::LibraryAccount`]) that no two cards
    /// can share a name among those the walk already exiled and those that may
    /// still be in the library. Every repetition then offers the choice, and
    /// declining until the library is empty and taking the last card exiles
    /// the whole library and stops the walk with it empty: an exile of an
    /// empty library would repeat with nothing to stop it (CR 104.4b).
    ///
    /// The account sees the position as the seat saw it where the search
    /// started ([`Search::unseen_at_root`]): a card it could not see there is
    /// an unknown card wherever the line has moved it (drawn, or exiled by this
    /// walk), so its deck-list entry stays among the cards that may be in the
    /// library. Only the exiled cards it did see are compared besides; an
    /// unseen one is already counted as one of the library's unknown cards.
    ///
    /// Which cards the walk exiles and which it puts into hand rest on hidden
    /// order, so `settle` adds them to [`Path::hidden`], and once the walk
    /// takes its last card, records where it ended ([`Path::walks`]) for the
    /// win to be replayed with each other card in hand. `None` at any other
    /// prompt, or when the deck list cannot show it.
    fn order_free_walk_answer(&self, state: &GameState) -> Option<WalkStep> {
        let WaitingFor::OptionalEffectChoice {
            player, source_id, ..
        } = &state.waiting_for
        else {
            return None;
        };
        if *player != self.player || !walks_own_library_to_hand(state, *player, *source_id) {
            return None;
        }
        let sight = Sight::with_blind(state, self.player, &self.unseen_at_root);
        let account = super::plan::LibraryAccount::new(state, self.player, &sight)?;
        let mut exiled: Vec<ObjectId> = state
            .exile_links
            .iter()
            .filter(|link| link.source_id == *source_id)
            .map(|link| link.exiled_id)
            .chain(
                state
                    .cards_exiled_with_source_this_turn
                    .get(source_id)
                    .into_iter()
                    .flatten()
                    .copied(),
            )
            .collect();
        exiled.sort_unstable();
        exiled.dedup();
        let seen_exiled: Vec<&GameObject> = exiled
            .iter()
            .filter_map(|id| state.objects.get(id))
            .filter(|object| sight.sees(object))
            .collect();
        if !account.rules_out_two_of_a_name(state, &seen_exiled) {
            return None;
        }
        Some(WalkStep {
            answer: GameAction::DecideOptionalEffect {
                accept: state.library_of(self.player).is_empty(),
            },
            exiled,
        })
    }

    /// The cards in the seat's hand.
    fn hand_of(&self, state: &GameState) -> Vec<ObjectId> {
        state
            .players
            .iter()
            .find(|seat| seat.id == self.player)
            .map(|seat| seat.hand.iter().copied().collect())
            .unwrap_or_default()
    }

    /// CR 401.2: whether the line in `path` wins with whichever card its library
    /// walk left in hand. The walk declines every card and takes the last, so
    /// in another library order any card it exiled that the seat could not see
    /// at the root would be the one in hand, and the one it took would be in
    /// exile. Each such order is the walk's end position with those two cards
    /// swapped, and the line's steps after the walk must win from every one of
    /// them. A line with no walk holds as found; one with two walks is not
    /// certified, as the orders of two walks are not checked together.
    fn verify_walk_last_cards(&mut self, path: &Path) -> bool {
        let walk = match path.walks.as_slice() {
            [] => return true,
            [walk] => walk,
            _ => return false,
        };
        let suffix = &path.steps[walk.step_start..];
        for &alternative in &walk.exiled {
            let mut state = walk.after.clone();
            if !swap_walk_taken_with_exiled(&mut state, walk.taken, alternative)
                || !self.replay_suffix_to_win(&mut state, suffix)
            {
                return false;
            }
        }
        true
    }

    /// Whether `steps`, played from `state` with every opponent passing (CR
    /// 117.3d) and accepting the seat's shortcuts (CR 732.2c), end the game
    /// with the seat the winner (CR 104.2) and nothing left to chance. Each
    /// step must meet the position it was found at; the replay fails at any
    /// other prompt, and once the work or the deadline is spent.
    fn replay_suffix_to_win(&mut self, state: &mut GameState, steps: &[LineStep]) -> bool {
        let mut next = steps.iter();
        loop {
            if let WaitingFor::GameOver { winner } = &state.waiting_for {
                return *winner == Some(self.player) && !self.rests_on_chance(state);
            }
            if self.spent() {
                return false;
            }
            let action = match &state.waiting_for {
                WaitingFor::Priority { player } if *player != self.player => {
                    GameAction::PassPriority
                }
                WaitingFor::RespondToShortcut { player, .. } if *player != self.player => {
                    GameAction::RespondToShortcut {
                        response: ShortcutResponse::Accept,
                    }
                }
                waiting if waiting.acting_players() == [self.player] => match next.next() {
                    Some(step) if step.at == Fingerprint::of(state, self.player) => {
                        step.action.clone()
                    }
                    _ => return false,
                },
                _ => return false,
            };
            if !self.apply(state, action) {
                return false;
            }
        }
    }

    /// The answers the engine issues the seat at `state` whose outcome does not
    /// rest on its library's hidden order. `None` where no answer does.
    ///
    /// CR 401.2 + CR 608.2c: in a "repeat this process until …" exile of the
    /// seat's own library (Tainted Pact) which card each repetition shows, and
    /// how many it exiles before it stops, rest on the library's hidden order.
    /// A line through one is no certified line, whatever it answers: no answer
    /// is generated there at all. The one exception is a walk `settle` plays
    /// out itself ([`Self::order_free_walk_answer`]), which never reaches here.
    /// CR 401.2: at a reveal of the seat's library until a name, the names
    /// with a copy in that library rest on hidden order too.
    fn knowable_answers(&self, state: &GameState) -> Option<Vec<GameAction>> {
        if engine::ai_support::repeat_walks_own_library(state, self.player) {
            return None;
        }
        let mut actions: Vec<GameAction> = AiDecisionContract::issue(state, self.player)
            .candidates
            .into_iter()
            .map(|candidate| candidate.action)
            .collect();
        actions.retain(|action| match action {
            GameAction::ChooseOption { choice } => {
                crate::name_choice::order_free(state, self.player, choice)
            }
            _ => true,
        });
        Some(actions)
    }

    /// The seat's options at `state`, most promising first, with the positions
    /// some of them were already played to. `known` is the declaration `settle`
    /// already weighed on this same `state`.
    fn options(
        &mut self,
        state: &GameState,
        path: &Path,
        reach: &Reach,
        known: Option<Declaration>,
    ) -> Options {
        if own_offer(state, self.player).is_some() {
            // CR 732.2a: suggesting the shortcut is optional.
            let offer = known.or_else(|| self.declaration(state, path));
            let handoff = offer.as_ref().and_then(|offer| {
                offer
                    .accepted
                    .clone()
                    .map(|take| (offer.action.clone(), take))
            });
            let actions = offer
                .map(|offer| offer.action)
                .into_iter()
                .chain([GameAction::DeclineShortcut])
                .collect();
            return Options {
                actions,
                handoff,
                played: Vec::new(),
            };
        }
        // A line that drove holds the milled libraries the way a loop holds its
        // resource: what follows is the finisher.
        let holds_resource = !path.taken.is_empty() || path.drove();
        let at_priority = matches!(state.waiting_for, WaitingFor::Priority { .. });
        // CR 201.4: at an open card-name prompt the line's own names come first,
        // in their order (a name the seat owns no card of, the combo's cards
        // still in the library, the best library card); the decision contract
        // admits any name in the Oracle card reference. The reducer decides
        // which one wins.
        let named = crate::name_choice::line_answers(state, self.player, self.pieces);
        let Some(mut actions) = self.knowable_answers(state) else {
            return Options {
                actions: Vec::new(),
                handoff: None,
                played: Vec::new(),
            };
        };
        actions.retain(|action| {
            !matches!(action, GameAction::ChooseOption { choice } if named.contains(choice))
        });
        // CR 601.2g + CR 605.3a + CR 106.4: a mana ability whose mana pays
        // nothing the spell still owes can as well be activated once the spell
        // is cast, while the seat holds priority in the same step: the line
        // loses nothing by not trying it here, where every such tap opens
        // another branch of the payment.
        if let Some(owed) = spell_mana_still_owed(state, self.player) {
            actions.retain(|action| !pays_none_of(state, &owed, action));
        }
        if at_priority {
            // CR 605.3a: a mana ability may be activated whenever its controller
            // has priority. The candidate sample leaves a permanent's out; a mana
            // loop is made of them.
            for action in activatable_mana_actions_for_player(state, self.player) {
                if matches!(action, GameAction::ActivateAbility { .. })
                    && !actions.contains(&action)
                {
                    actions.push(action);
                }
            }
        }
        // CR 401.2: a card whose identity rests on hidden library order is no
        // card the line may name.
        if !path.hidden.is_empty() {
            actions.retain(|action| {
                !action
                    .related_object_ids()
                    .iter()
                    .any(|id| path.hidden.contains(id))
            });
        }
        // CR 401.2: a card the seat could not see in a library where the
        // search started is no card the line may name, until
        // [`Self::may_use_blind`] allows it, but as fodder for a cost that
        // exiles any other cards from the seat's graveyard (any of them pays
        // it alike), and as a card a search of the seat's own library finds
        // (CR 701.23a: it looks at every card there, whatever the order).
        let fodder_prompt = is_unfiltered_graveyard_fodder_prompt(state, self.player);
        let own_search = matches!(
            &state.waiting_for,
            WaitingFor::SearchChoice {
                player,
                library_owner: Some(owner),
                ..
            } if *player == self.player && *owner == self.player
        );
        actions.retain(|action| match action {
            GameAction::SelectCards { .. } if fodder_prompt => true,
            GameAction::SelectCards { cards }
                if own_search && self.finds_in_own_library(state, path, cards) =>
            {
                true
            }
            _ => action
                .related_object_ids()
                .iter()
                .all(|id| !self.is_blind_on(path, *id) || self.may_use_blind(state, *id)),
        });
        // Once the line drove, the drive's own answer to an escape cost
        // ([`drive::fodder`]: no piece, no finisher) joins the engine's and
        // leads them, when enough fodder stays whatever order the seat's
        // library was in ([`drive::worst_case_fodder`]).
        let drive_fodder = match &state.waiting_for {
            WaitingFor::PayCost { choices, count, .. } if path.drove() && fodder_prompt => {
                let fodder = drive::fodder(self, state, Some(choices), path);
                (drive::worst_case_fodder(self, state, Some(choices), path) >= *count).then(|| {
                    GameAction::SelectCards {
                        cards: fodder[..*count].to_vec(),
                    }
                })
            }
            _ => None,
        };
        if let Some(answer) = &drive_fodder {
            if !actions.contains(answer) {
                actions.push(answer.clone());
            }
        }
        let me = self.player;
        let opponent = |player: &PlayerId| {
            *player != me
                && state
                    .players
                    .iter()
                    .any(|seat| seat.id == *player && !seat.is_eliminated)
        };
        // CR 406.3: the ranking reads of an object only what the seat can see
        // of it; a card exiled face down by an opponent's effect is no piece.
        let visible = engine::ai_support::visible_identity_test(state, self.player);
        let piece = |id: ObjectId| visible(id) && self.is_piece(state, id);
        // Once the line drove, its finisher comes first.
        let finisher = |id: ObjectId| {
            path.drove()
                && visible(id)
                && state
                    .objects
                    .get(&id)
                    .is_some_and(|object| self.is_finisher(&object.name))
        };
        let mut ranked: Vec<((AnswerRank, u32), GameAction)> = actions
            .into_iter()
            .filter_map(|action| {
                let rank = match &action {
                    GameAction::PassPriority => return None,
                    // Before the line holds a resource only the named cards are
                    // tried: they are what makes the loop. Once it holds one, any
                    // card may be what spends it, so every cast and activation
                    // the seat has is tried, the named cards first.
                    GameAction::ActivateAbility { source_id, .. }
                        if at_priority && finisher(*source_id) =>
                    {
                        AnswerRank::Lead
                    }
                    GameAction::CastSpell { object_id, .. }
                        if at_priority && finisher(*object_id) =>
                    {
                        AnswerRank::Lead
                    }
                    GameAction::ActivateAbility { source_id, .. } if at_priority => {
                        match (piece(*source_id), holds_resource) {
                            (true, _) => AnswerRank::Piece,
                            (false, true) => AnswerRank::Last,
                            // A land cracked for another land may make the
                            // colour the named cards' casts are short of.
                            (false, false)
                                if fetches_a_land(state, &action)
                                    && path.fetches < FETCHES_BEFORE_A_RESOURCE =>
                            {
                                AnswerRank::Last
                            }
                            (false, false) => return None,
                        }
                    }
                    GameAction::CastSpell { object_id, .. } if at_priority => {
                        // With a resource in hand the payoff comes first; before
                        // that, the loop does.
                        match (piece(*object_id), holds_resource) {
                            (true, true) if path.drove() => AnswerRank::Piece,
                            (true, true) => AnswerRank::Lead,
                            (true, false) => AnswerRank::Plain,
                            (false, true) => AnswerRank::Spare,
                            (false, false) => return None,
                        }
                    }
                    _ if at_priority => return None,
                    // CR 601.2c: an opponent's face first, then a named card.
                    GameAction::ChooseTarget {
                        target: Some(TargetRef::Player(player)),
                    } => {
                        if opponent(player) {
                            AnswerRank::Lead
                        } else {
                            AnswerRank::Spare
                        }
                    }
                    GameAction::ChooseTarget {
                        target: Some(TargetRef::Object(id)),
                    } => {
                        if piece(*id) {
                            AnswerRank::Piece
                        } else {
                            AnswerRank::Spare
                        }
                    }
                    GameAction::SelectCards { .. } if drive_fodder.as_ref() == Some(&action) => {
                        AnswerRank::Lead
                    }
                    GameAction::SelectCards { cards } if cards.iter().any(|id| piece(*id)) => {
                        AnswerRank::Piece
                    }
                    GameAction::DecideOptionalEffect { accept: true } => AnswerRank::Lead,
                    // CR 107.3a: the largest X the seat can pay.
                    GameAction::ChooseX { value } => {
                        return Some(((AnswerRank::Lead, u32::MAX - *value), action));
                    }
                    _ => AnswerRank::Plain,
                };
                Some(((rank, 0), action))
            })
            .collect();
        ranked.extend(named.into_iter().zip(0..).map(|(choice, order)| {
            (
                (AnswerRank::Lead, order),
                GameAction::ChooseOption { choice },
            )
        }));
        ranked.sort_by_key(|(rank, _)| *rank);
        // At a prompt only the first [`PROMPT_BRANCHES`] answers are tried, and
        // which answers those are is the ranking above's to decide. What
        // follows only reorders the answers kept.
        if !at_priority {
            ranked.truncate(PROMPT_BRANCHES);
        }
        #[cfg(test)]
        if self.main_order {
            return Options {
                actions: ranked.into_iter().map(|(_, action)| action).collect(),
                handoff: None,
                played: Vec::new(),
            };
        }
        // The answer to give again: the one the line gave at this position on
        // its last lap.
        let replay = if at_priority {
            None
        } else {
            path.answered_at(lap_key(state, self.player, &visible))
                .cloned()
                .filter(|answer| ranked.iter().any(|(_, action)| action == answer))
        };
        if replay.is_some() {
            self.ledger.replays += 1;
        }
        let demand = matches!(state.waiting_for, WaitingFor::ChooseManaColor { .. }).then(|| {
            self.colour_demand(state, &visible, &|name| {
                self.names_piece(name) || self.is_finisher(name)
            })
        });
        let kept: Vec<GameAction> = ranked.iter().map(|(_, action)| action.clone()).collect();
        let played = if at_priority {
            Vec::new()
        } else {
            self.play_selections(state, &kept, reach.depth)
        };
        // The final order. The long-lap orders only break ties within a rank: the
        // answer the line gave here last lap, then an answer that puts back what
        // the stage began with (a lap ends where it began) or leaves its card
        // castable again (CR 601.2a), then the colour the pieces ask for
        // (CR 106.4: mana a lap makes is spent in that lap), then the order the
        // ranking gave.
        let mut ordered: Vec<((AnswerRank, bool, bool, u32), GameAction)> = ranked
            .into_iter()
            .map(|((rank, key), action)| {
                let replayed = replay.as_ref() == Some(&action);
                let returns = if at_priority {
                    self.restores(state, &action, &reach.stage_board)
                } else {
                    played
                        .iter()
                        .any(|(selection, _, returns)| *returns && *selection == action)
                };
                let key = match (&action, demand.as_ref()) {
                    (GameAction::ChooseManaColor { choice, .. }, Some(demand)) => {
                        u32::MAX - choice_demand(demand, choice)
                    }
                    _ => key,
                };
                ((rank, !replayed, !returns, key), action)
            })
            .collect();
        ordered.sort_by_key(|(order, _)| *order);
        Options {
            actions: ordered.into_iter().map(|(_, action)| action).collect(),
            handoff: None,
            played: played
                .into_iter()
                .map(|(action, state, _)| (action, state))
                .collect(),
        }
    }

    /// The seat's card selections among `kept`, the answers the search will try
    /// at a prompt (a sacrifice or exile cost, say), each played on a copy of
    /// `state`, and whether it takes a selected permanent off the battlefield to
    /// where the seat may cast it again (CR 601.2a, by the engine's casting
    /// authority): Gravecrawler sacrificed beside a Zombie can be recast, Blood
    /// Artist cannot. A lap whose cost is a permanent it brings back closes. The
    /// search plays each copy rather than the same answer again. The plays are
    /// billed to their own allowance ([`PROBE_SHARE`]), never to the work the
    /// search explores with; once it is spent, the selections not yet played
    /// keep the ranking's order. Only where a choice is open (`depth`).
    fn play_selections(
        &mut self,
        state: &GameState,
        kept: &[GameAction],
        depth: usize,
    ) -> Vec<(GameAction, GameState, bool)> {
        let selections: Vec<&GameAction> = kept
            .iter()
            .filter(
                |action| matches!(action, GameAction::SelectCards { cards } if !cards.is_empty()),
            )
            .collect();
        if depth == 0 || selections.len() < 2 {
            return Vec::new();
        }
        let allowance = self.max_work / PROBE_SHARE;
        let mut played = Vec::new();
        for action in selections {
            // A probe starts only if its whole cost fits what the allowance has left.
            let fits = self.probe_work + apply_cost(state, action) <= allowance;
            if !fits || self.expired() {
                break;
            }
            let GameAction::SelectCards { cards } = action else {
                continue;
            };
            let mut next = state.clone();
            self.billing = Billing::Selections;
            let applied = self.apply(&mut next, action.clone());
            self.billing = Billing::Line;
            if !applied {
                continue;
            }
            let returns = cards.iter().any(|card| {
                let zone = |state: &GameState| state.objects.get(card).map(|object| object.zone);
                zone(state) == Some(Zone::Battlefield)
                    && zone(&next) != Some(Zone::Battlefield)
                    && engine::ai_support::castable_from_its_zone(&next, *card, self.player)
            });
            played.push((action.clone(), next, returns));
        }
        played
    }

    /// The names of the seat's permanents on `state`'s battlefield: what a stage
    /// begins with.
    fn stage_board(&self, state: &GameState) -> Rc<Vec<String>> {
        Rc::new(
            state
                .battlefield
                .iter()
                .filter_map(|id| state.objects.get(id))
                .filter(|object| object.controller == self.player)
                .map(|object| object.name.clone())
                .collect(),
        )
    }

    /// Whether `action` puts back onto the battlefield a permanent the stage
    /// began with and the seat no longer has there: a cast of it, or an
    /// ability it has in the graveyard (Reassembling Skeleton). CR 400.7 makes
    /// the returned permanent a new object, so it is matched by name.
    fn restores(&self, state: &GameState, action: &GameAction, stage_board: &[String]) -> bool {
        let (id, from) = match action {
            GameAction::CastSpell { object_id, .. } => (*object_id, None),
            GameAction::ActivateAbility { source_id, .. } => (*source_id, Some(Zone::Graveyard)),
            _ => return false,
        };
        let Some(object) = state.objects.get(&id) else {
            return false;
        };
        if object.zone == Zone::Battlefield || from.is_some_and(|zone| zone != object.zone) {
            return false;
        }
        let named = |name: &String| name.eq_ignore_ascii_case(&object.name);
        let began = stage_board.iter().filter(|name| named(name)).count();
        let holds = state
            .battlefield
            .iter()
            .filter_map(|id| state.objects.get(id))
            .filter(|permanent| permanent.controller == self.player && named(&permanent.name))
            .count();
        holds < began
    }

    /// CR 106.4: the coloured mana the cards `reads` names ask for, in WUBRG
    /// order:
    /// the coloured symbols of each one's mana cost where the seat could
    /// cast it from (any zone it owns it in but the battlefield, the library
    /// and the stack), and of its activated abilities' costs where it controls
    /// it on the battlefield. CR 406.3: only cards whose identity the seat can
    /// see (`visible`) are read.
    pub(super) fn colour_demand(
        &self,
        state: &GameState,
        visible: &dyn Fn(ObjectId) -> bool,
        reads: &dyn Fn(&str) -> bool,
    ) -> [u32; 5] {
        let mut demand = [0u32; 5];
        let pieces = state
            .objects
            .values()
            .filter(|object| visible(object.id) && reads(&object.name));
        for object in pieces {
            let costs: Vec<&ManaCost> = match object.zone {
                Zone::Library | Zone::Stack => continue,
                Zone::Battlefield if object.controller == self.player => object
                    .abilities
                    .iter()
                    .filter_map(|ability| ability.cost.as_ref())
                    .flat_map(mana_in)
                    .collect(),
                Zone::Battlefield => continue,
                _ if object.owner == self.player => vec![&object.mana_cost],
                _ => continue,
            };
            for (slot, colour) in demand.iter_mut().zip(ManaColor::ALL) {
                *slot += costs
                    .iter()
                    .map(|cost| u32::try_from(cost.count_colored_pips(Some(colour))).unwrap_or(0))
                    .sum::<u32>();
            }
        }
        demand
    }

    fn descend(&mut self, state: GameState, reach: Reach, path: &mut Path) -> bool {
        let mark = path.mark();
        let (state, new_stage, offer) = match self.settle(state, path) {
            Settled::Won => return true,
            Settled::Dead => {
                path.rewind(mark);
                return false;
            }
            Settled::Choice {
                state,
                new_stage,
                offer,
            } => (*state, new_stage, offer.map(|offer| *offer)),
        };
        // Finding a loop and spending what it makes are two searches: the second
        // starts from the board the first one reached, with its own depth. So is
        // the search for the next opponent once one is out.
        let reach = if new_stage && reach.stages_left > 0 {
            Reach {
                depth: self.stage_depth,
                stages_left: reach.stages_left - 1,
                stage_board: self.stage_board(&state),
                ..reach
            }
        } else {
            reach
        };
        let depth = reach.depth;
        // Taking the seat's own offer is not a step deeper: the offer is the
        // engine's, and what follows it is the next choice. Declining one is a
        // step, and so is a declaration past [`FREE_DECLARATIONS`] in a row.
        let at_offer =
            own_offer(&state, self.player).is_some() && reach.free_declarations < FREE_DECLARATIONS;
        let at_prompt = own_offer(&state, self.player).is_none()
            && !matches!(state.waiting_for, WaitingFor::Priority { .. });
        if depth == 0 && !at_offer {
            self.cut_short = true;
            path.rewind(mark);
            return false;
        }
        // Prompts are not keyed: each is reached from one keyed priority position.
        if matches!(state.waiting_for, WaitingFor::Priority { .. }) {
            let key = {
                let mut hasher = DefaultHasher::new();
                position_key(&state).hash(&mut hasher);
                reach.stages_left.hash(&mut hasher);
                path.taken.len().hash(&mut hasher);
                // What the line may name there: a drive played, cards hidden
                // or found make another position of the search.
                path.drove().hash(&mut hasher);
                sorted(&path.hidden).hash(&mut hasher);
                sorted(path.found()).hash(&mut hasher);
                hasher.finish()
            };
            if self
                .seen
                .get(&key)
                .is_some_and(|searched| *searched >= depth)
            {
                self.ledger.pruned += 1;
                path.rewind(mark);
                return false;
            }
            self.seen.insert(key, depth);
            if self.try_drives(&state, &reach, path) {
                return true;
            }
        }
        let lap = at_prompt.then(|| {
            let visible = engine::ai_support::visible_identity_test(&state, self.player);
            lap_key(&state, self.player, &visible)
        });
        let Options {
            actions,
            mut handoff,
            mut played,
        } = self.options(&state, path, &reach, offer);
        for action in actions {
            // A child already played (the probe's take, a selection played to
            // rank it) is visited even once the work is spent: it costs none,
            // and it may have won.
            let ready = handoff
                .as_ref()
                .is_some_and(|(declared, _)| *declared == action)
                || played.iter().any(|(selection, _)| *selection == action);
            if self.spent() && !ready {
                continue;
            }
            let step = path.mark();
            self.record(path, &state, &action);
            if let (
                WaitingFor::SearchChoice {
                    player,
                    library_owner: Some(owner),
                    ..
                },
                GameAction::SelectCards { cards },
            ) = (&state.waiting_for, &action)
            {
                if *player == self.player && *owner == self.player {
                    path.search_found(&state, cards);
                }
            }
            let mut next = state.clone();
            let declaration = at_offer && matches!(action, GameAction::DeclareShortcut { .. });
            let (below, declarations) = if declaration {
                (depth, reach.free_declarations + 1)
            } else if depth == 0 {
                // Only the free declaration is open at the depth limit.
                self.cut_short = true;
                path.rewind(step);
                continue;
            } else {
                (depth - 1, 0)
            };
            if let Some(key) = lap {
                path.answers.push((key, action.clone()));
            }
            // The probe's take of this very declaration on this very state.
            let accepted = handoff
                .take_if(|(declared, _)| *declared == action)
                .map(|(_, take)| take);
            let already = played
                .iter()
                .position(|(selection, _)| *selection == action)
                .map(|at| played.swap_remove(at).1);
            let applied = match (accepted, already) {
                (Some(take), _) => {
                    next = *take;
                    self.stage_baseline = Some(self.opponents_alive(&state));
                    true
                }
                (None, Some(selection)) => {
                    next = selection;
                    true
                }
                (None, None) => self.apply(&mut next, action),
            };
            let below = Reach {
                depth: below,
                free_declarations: declarations,
                ..reach.clone()
            };
            // CR 401.2: once a line milled, no library may grow.
            let grew = path.drove() && library_grew(&library_sizes(&state), &next);
            if applied && !grew && self.descend(next, below, path) {
                return true;
            }
            path.rewind(step);
        }
        path.rewind(mark);
        false
    }
}

/// CR 701.23a: whether `action` activates an ability of a land whose effect
/// searches its controller's own library for a land and puts the card it found
/// onto the battlefield untapped (a fetch land), so the found land can be
/// tapped for mana this turn.
fn fetches_a_land(state: &GameState, action: &GameAction) -> bool {
    let GameAction::ActivateAbility {
        source_id,
        ability_index,
        ..
    } = action
    else {
        return false;
    };
    let Some(source) = state.objects.get(source_id) else {
        return false;
    };
    let Some(ability) = source.abilities.get(*ability_index) else {
        return false;
    };
    let effects = crate::ability_chain::collect_chain_effects(ability);
    source.card_types.core_types.contains(&CoreType::Land)
        && effects.iter().any(|effect| {
            matches!(
                effect,
                Effect::SearchLibrary {
                    target_player: None | Some(TargetFilter::Controller),
                    filter,
                    ..
                } if target_filter_references_land(filter)
            )
        })
        && effects.iter().any(|effect| {
            matches!(
                effect,
                Effect::ChangeZone {
                    destination: Zone::Battlefield,
                    enter_tapped,
                    ..
                } if *enter_tapped != EtbTapState::Tapped
            )
        })
}

/// The mana `player` still owes for the spell it is paying for at a mana
/// payment prompt (CR 601.2g-h), while only mana of a type that cost names can
/// pay it (CR 107.4a): no permission lets the seat spend mana as though it were
/// any type (CR 609.4b), no convoke or similar tapping stands in for mana, and
/// no replacement effect changes the mana a source produces (CR 614.1a). `None`
/// anywhere else, and for an activated ability's cost.
fn spell_mana_still_owed(state: &GameState, player: PlayerId) -> Option<ManaCost> {
    let WaitingFor::ManaPayment { convoke_mode, .. } = &state.waiting_for else {
        return None;
    };
    if convoke_mode.is_some() || state.waiting_for.acting_player() != Some(player) {
        return None;
    }
    let pending = state.pending_cast.as_deref()?;
    if pending.activation_ability_index.is_some() || pending.activation_cost.is_some() {
        return None;
    }
    if engine::game::casting::cast_payment_mana_spend_permission(state, player, pending.object_id)
        .is_some()
    {
        return None;
    }
    let mana_replaced = state
        .objects
        .values()
        .filter(|object| object.zone == Zone::Battlefield)
        .flat_map(|object| object.replacement_definitions.iter_unchecked())
        .any(|replacement| replacement.event == ReplacementEvent::ProduceMana);
    // CR 605.1b: a triggered mana ability riding on a tap adds mana the tapped
    // source's own ability does not name.
    let mana_triggered = engine::game::functioning_abilities::battlefield_active_triggers(state)
        .any(|(_, active)| {
            trigger_mode_observes_mana_event(&active.definition.mode)
                || active.definition.mode == TriggerMode::Taps
        });
    if mana_replaced || mana_triggered {
        return None;
    }
    engine::game::casting::pending_cast_remaining_mana_cost(state, player)
}

/// Whether `action` activates a mana ability that makes only mana `owed` has
/// no use for (CR 106.6: mana a restriction keeps from this spell is of no use
/// either). An action whose mana is not known before it is made (a colour
/// chosen as it resolves, a mana ability with a trigger riding on it) may pay.
fn pays_none_of(state: &GameState, owed: &ManaCost, action: &GameAction) -> bool {
    let (GameAction::TapLandForMana { selection } | GameAction::ActivateManaSource { selection }) =
        action
    else {
        return false;
    };
    if !selection.taps_for_mana.is_empty() {
        return false;
    }
    let Some(units) = engine::game::mana_sources::produced_mana_for_action(state, action) else {
        return false;
    };
    if units.is_empty() {
        return false;
    }
    let source = selection.source.object_id;
    let restricted = selection.ability_index.is_some_and(|index| {
        state.objects.get(&source).is_some_and(|object| {
            !engine::game::casting::mana_ability_can_pay_pending_cast(
                state,
                object.controller,
                source,
                index,
            )
        })
    });
    restricted || units.iter().all(|unit| !cost_takes(owed, unit.mana_type))
}

/// CR 107.4 + CR 601.2h: whether mana of `mana_type` can pay some part of
/// `cost`: its generic mana, or a mana symbol that type pays. A symbol whose
/// payment rests on more than the mana's type (snow, `{Z}`, `{X}`), and a
/// two-generic hybrid symbol, which any mana pays, take every type.
fn cost_takes(cost: &ManaCost, mana_type: ManaType) -> bool {
    let ManaCost::Cost { shards, generic } = cost else {
        return !matches!(cost, ManaCost::NoCost);
    };
    *generic > 0 || shards.iter().any(|shard| shard_takes(*shard, mana_type))
}

fn shard_takes(shard: ManaCostShard, mana_type: ManaType) -> bool {
    use ManaCostShard as S;
    match shard {
        S::Snow
        | S::X
        | S::TwoOrMoreColorSource
        | S::TwoWhite
        | S::TwoBlue
        | S::TwoBlack
        | S::TwoRed
        | S::TwoGreen => true,
        S::Colorless => mana_type == ManaType::Colorless,
        S::ColorlessWhite
        | S::ColorlessBlue
        | S::ColorlessBlack
        | S::ColorlessRed
        | S::ColorlessGreen
            if mana_type == ManaType::Colorless =>
        {
            true
        }
        _ => ManaColor::ALL
            .into_iter()
            .find(|colour| ManaType::from(*colour) == mana_type)
            .is_some_and(|colour| shard.contributes_to(colour)),
    }
}

/// The work one apply of `action` at `state` costs: one unit, one more for
/// each [`PERMANENTS_PER_WORK`] permanents on the battlefield, and one for each
/// [`REPETITIONS_PER_WORK`] repetitions a shortcut declares.
fn apply_cost(state: &GameState, action: &GameAction) -> usize {
    let repetitions = match action {
        GameAction::DeclareShortcut {
            count: IterationCount::Fixed(count),
            ..
        } => (count / REPETITIONS_PER_WORK) as usize,
        _ => 0,
    };
    1 + state.battlefield.len() / PERMANENTS_PER_WORK + repetitions
}

/// A drive's key in [`Search::drives`]: the priority position, the aim, and
/// what the line may name there. The same position reached with other cards
/// hidden ([`Path::hidden`]) or found ([`Path::found`]) is another drive.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DriveKey {
    position: u64,
    aim: Aim,
    hidden: Vec<ObjectId>,
    found: Vec<ObjectId>,
}

impl DriveKey {
    fn of(state: &GameState, aim: Aim, path: &Path) -> Self {
        DriveKey {
            position: position_key(state),
            aim,
            hidden: sorted(&path.hidden),
            found: sorted(path.found()),
        }
    }
}

fn sorted(ids: &[ObjectId]) -> Vec<ObjectId> {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids
}

/// CR 702.138a + CR 401.2: whether `state` asks `seat` to exile other cards
/// from its graveyard to a cost any of them pays alike: a non-self graveyard
/// exile leg with no filter beyond "another card in your graveyard"
/// (Underworld Breach's escape: "exile three other cards from your
/// graveyard"), offered every graveyard card but the one cast. Only there is
/// a card the seat could not see where the search started no card the line
/// names: which cards a filtered cost or a hand cost may take rests on what
/// they are. Fails closed on any cost it cannot read.
pub(super) fn is_unfiltered_graveyard_fodder_prompt(state: &GameState, seat: PlayerId) -> bool {
    let WaitingFor::PayCost {
        player,
        kind:
            PayCostKind::ExileFromZone {
                zone: ExileCostSourceZone::Graveyard,
            },
        choices,
        resume,
        ..
    } = &state.waiting_for
    else {
        return false;
    };
    let (cost, source) = match resume {
        CostResume::SpellCost { spell, cost, .. } => (Some(cost.as_ref()), spell.object_id),
        CostResume::Spell { spell } => (spell.activation_cost.as_ref(), spell.object_id),
        _ => return false,
    };
    let unfiltered = cost
        .and_then(graveyard_exile_leg)
        .is_some_and(|filter| filter.is_none_or(is_any_other_graveyard_card));
    *player == seat
        && unfiltered
        && state
            .graveyard_of(seat)
            .iter()
            .all(|id| *id == source || choices.contains(id))
}

/// The filter of the first non-self exile leg of `cost` that takes cards from
/// a hand or graveyard, the leg an exile prompt pays, when it is a graveyard
/// one. `None` when that leg is a hand one or there is none.
fn graveyard_exile_leg(cost: &AbilityCost) -> Option<Option<&TargetFilter>> {
    fn first_leg(cost: &AbilityCost) -> Option<(Zone, Option<&TargetFilter>)> {
        match cost {
            AbilityCost::Exile {
                filter: Some(TargetFilter::SelfRef),
                ..
            } => None,
            AbilityCost::Exile {
                zone: Some(zone @ (Zone::Hand | Zone::Graveyard)),
                filter,
                ..
            } => Some((*zone, filter.as_ref())),
            AbilityCost::Composite { costs } => costs.iter().find_map(first_leg),
            _ => None,
        }
    }
    match first_leg(cost)? {
        (Zone::Graveyard, filter) => Some(filter),
        _ => None,
    }
}

/// Whether `filter` takes any other card of the seat's graveyard: no type,
/// colour, mana value, keyword or other property beyond "another" and "in
/// your graveyard".
fn is_any_other_graveyard_card(filter: &TargetFilter) -> bool {
    match filter {
        TargetFilter::Any => true,
        TargetFilter::Typed(typed) => {
            typed
                .type_filters
                .iter()
                .all(|type_filter| matches!(type_filter, TypeFilter::Card | TypeFilter::Any))
                && typed
                    .controller
                    .as_ref()
                    .is_none_or(|controller| *controller == ControllerRef::You)
                && typed.properties.iter().all(|property| {
                    matches!(
                        property,
                        FilterProp::Another
                            | FilterProp::InZone {
                                zone: Zone::Graveyard
                            }
                    )
                })
        }
        _ => false,
    }
}

/// The number of cards in each seat's library, in seat order.
pub(super) fn library_sizes(state: &GameState) -> Vec<usize> {
    state
        .players
        .iter()
        .map(|player| state.library_of(player.id).len())
        .collect()
}

/// Whether any library of `state` holds more cards than `before` counted.
fn library_grew(before: &[usize], state: &GameState) -> bool {
    library_sizes(state)
        .iter()
        .zip(before)
        .any(|(after, before)| after > before)
}

/// The seat's options at a position, most promising first.
struct Options {
    actions: Vec<GameAction>,
    /// The probe's accepted take for the declaration among `actions`, when it
    /// played one on this very position.
    handoff: Option<(GameAction, Box<GameState>)>,
    /// Answers among `actions` already played on copies of the position, with
    /// where each one led.
    played: Vec<(GameAction, GameState)>,
}

/// The mana costs inside an ability's cost.
fn mana_in(cost: &AbilityCost) -> Vec<&ManaCost> {
    match cost {
        AbilityCost::Mana { cost } => vec![cost],
        AbilityCost::ManaDynamic { printed, .. } => printed.iter().collect(),
        AbilityCost::Composite { costs } => costs.iter().flat_map(mana_in).collect(),
        // Every other cost is paid with something other than mana.
        _ => Vec::new(),
    }
}

/// How much of `demand` (by colour, WUBRG) a mana-colour answer meets.
pub(super) fn choice_demand(demand: &[u32; 5], choice: &ManaChoice) -> u32 {
    let of = |mana: &ManaType| {
        ManaColor::ALL
            .iter()
            .position(|colour| ManaType::from(*colour) == *mana)
            .map_or(0, |slot| demand[slot])
    };
    match choice {
        ManaChoice::SingleColor(mana) => of(mana),
        ManaChoice::Combination(manas) => manas.iter().map(of).sum(),
    }
}

/// A key for a position up to what a lap of a loop changes as it repeats: life
/// totals, how often each ability has been activated, the libraries and every
/// opponent's hand. What it keeps is what a lap returns to: the prompt, the
/// stack, every permanent (order-free: a returning permanent joins the end of
/// the battlefield; CR 400.7 makes it a new object, so it is keyed by name), the
/// seat's other zones by name, its mana pool, and which target slot a target
/// prompt is on. CR 406.3: an object whose
/// identity the seat cannot see (`visible`) is keyed without its name.
fn lap_key(state: &GameState, player: PlayerId, visible: &dyn Fn(ObjectId) -> bool) -> u64 {
    fn one(value: impl Hash) -> u64 {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    }
    let mut hasher = DefaultHasher::new();
    state.waiting_for.variant_name().hash(&mut hasher);
    // CR 601.2c: successive target slots of one spell or ability are separate
    // choices on an unchanged board; the slot and the answers given so far tell
    // them apart, so one slot's answer is never replayed at another.
    if let WaitingFor::TargetSelection { selection, .. }
    | WaitingFor::TriggerTargetSelection { selection, .. } = &state.waiting_for
    {
        selection.current_slot.hash(&mut hasher);
        selection.selected_slots.hash(&mut hasher);
    }
    let name = |object: &GameObject| visible(object.id).then(|| object.name.clone());
    for entry in &state.stack {
        state
            .objects
            .get(&entry.source_id)
            .map(name)
            .hash(&mut hasher);
    }
    let board = state
        .battlefield
        .iter()
        .filter_map(|id| state.objects.get(id))
        .map(|object| {
            let counters = object
                .counters
                .iter()
                .map(one)
                .fold(0u64, u64::wrapping_add);
            one((
                name(object),
                object.controller,
                object.tapped,
                object.damage_marked,
                counters,
            ))
        })
        .fold(0u64, u64::wrapping_add);
    board.hash(&mut hasher);
    let zones = state
        .objects
        .values()
        .filter(|object| {
            object.owner == player
                && matches!(
                    object.zone,
                    Zone::Hand | Zone::Graveyard | Zone::Exile | Zone::Command
                )
        })
        .map(|object| one((name(object), object.zone)))
        .fold(0u64, u64::wrapping_add);
    zones.hash(&mut hasher);
    if let Some(seat) = state.players.iter().find(|seat| seat.id == player) {
        for mana in ManaType::ALL {
            seat.mana_pool.count_color(mana).hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// A key for a priority position, for pruning lines that reach a position
/// already searched. It adds to [`crate::planner::quick_state_hash`] what a lap
/// of a loop changes and that hash leaves out: tapped state, counters, and how
/// often each ability has been activated this turn. The activation counts keep
/// a lap that returns to the same board from being pruned as a repeat, which is
/// the moment the engine offers its shortcut.
fn position_key(state: &GameState) -> u64 {
    let mut hasher = DefaultHasher::new();
    crate::planner::quick_state_hash(state).hash(&mut hasher);
    for id in &state.battlefield {
        let Some(object) = state.objects.get(id) else {
            continue;
        };
        object.tapped.hash(&mut hasher);
        // Order-independent: a counter map has no stable iteration order.
        let counters = object
            .counters
            .iter()
            .map(|(kind, count)| {
                let mut one = DefaultHasher::new();
                kind.hash(&mut one);
                count.hash(&mut one);
                one.finish()
            })
            .fold(0u64, u64::wrapping_add);
        counters.hash(&mut hasher);
    }
    let activations = state
        .activated_abilities_this_turn
        .iter()
        .map(|(key, count)| {
            let mut one = DefaultHasher::new();
            key.hash(&mut one);
            count.hash(&mut one);
            one.finish()
        })
        .fold(0u64, u64::wrapping_add);
    activations.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::game::scenario::{GameScenario, P0, P1};
    use engine::game::scenario_db::GameScenarioDbExt;
    use engine::types::zones::Zone;

    /// A four-seat game, P0 in its first main phase with `own` on its battlefield
    /// (each `(name, zone)`), every seat at `lives`, libraries stocked.
    fn table(own: &[(&str, Zone)], lives: [i32; 4]) -> (GameState, Vec<ObjectId>) {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new_n_player(4, 42);
        scenario.at_phase(Phase::PreCombatMain);
        for (seat, life) in lives.iter().enumerate() {
            let seat = PlayerId(seat as u8);
            scenario.with_life(seat, *life);
            scenario.with_library_top(seat, &["Wastes"; 30]);
        }
        let ids = own
            .iter()
            .map(|(name, zone)| scenario.add_real_card(P0, name, *zone, db))
            .collect();
        let mut runner = scenario.build();
        let state = runner.state_mut();
        state.active_player = P0;
        state.priority_player = P0;
        state.loop_detection = LoopDetectionMode::Interactive;
        (runner.state().clone(), ids)
    }

    /// A step taking `action` where `state` stands, with `stack` on the stack.
    fn step_over(state: &GameState, stack: usize, action: GameAction) -> LineStep {
        let mut step = LineStep::at(state, P0, &action);
        step.at.stack = stack;
        step
    }

    #[test]
    fn a_line_skips_the_passes_the_engine_made_for_its_seat() {
        let (state, _) = table(&[], [20; 4]);
        let next = GameAction::Concede { player_id: P0 };
        let mut line = PlannedLine::new(vec![
            step_over(&state, 2, GameAction::PassPriority),
            step_over(&state, 1, GameAction::PassPriority),
            step_over(&state, 0, next.clone()),
        ]);
        assert_eq!(line.step_for(&state, P0), Some(next.clone()));

        // A pass from another turn is a game that left the line.
        let mut stale = PlannedLine::new(vec![step_over(&state, 1, GameAction::PassPriority)]);
        let mut later = state.clone();
        later.turn_number += 1;
        assert_eq!(stale.step_for(&later, P0), None);

        let pass = || GameAction::PassPriority;
        // A pass at the stack the game stands at is the step itself; at
        // another prompt it is a game that left the line.
        let mut here = PlannedLine::new(vec![step_over(&state, 0, pass())]);
        assert_eq!(here.step_for(&state, P0), Some(pass()));
        let mut elsewhere = step_over(&state, 2, pass());
        elsewhere.at.prompt = "TargetSelection";
        let mut elsewhere = PlannedLine::new(vec![elsewhere, step_over(&state, 0, next.clone())]);
        assert_eq!(elsewhere.step_for(&state, P0), None);

        // A pass over a shallower stack than the game's is no pass the engine
        // made for the seat.
        let deeper = crate::test_support::with_landfall_triggers(&state, P0);
        assert_eq!(deeper.stack.len(), 1, "reach: a stack");
        let mut shallower = PlannedLine::new(vec![
            step_over(&deeper, 0, pass()),
            step_over(&deeper, 1, next.clone()),
        ]);
        assert_eq!(shallower.step_for(&deeper, P0), None);

        // Nor is one in another phase of the same turn.
        let mut in_combat = step_over(&state, 2, pass());
        in_combat.at.phase = Phase::BeginCombat;
        let mut in_combat = PlannedLine::new(vec![in_combat, step_over(&state, 0, next.clone())]);
        assert_eq!(in_combat.step_for(&state, P0), None);

        // And only a pass is skipped.
        let mut acted = PlannedLine::new(vec![
            step_over(&state, 2, next.clone()),
            step_over(&state, 0, next),
        ]);
        assert_eq!(acted.step_for(&state, P0), None);
    }

    fn search(state: &GameState, pieces: &[&str]) -> (SearchOutcome, TakeStats) {
        let pieces: Vec<String> = pieces.iter().map(|piece| piece.to_string()).collect();
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&[]),
        );
        let outcome = search.run(state, &HashSet::new());
        (outcome, search.take_stats)
    }

    /// CR 732.2a: Basalt Monolith under Power Artifact against three opponents
    /// at 40: the mana take (240 laps) is probed for eliminations, finds none,
    /// and is declared from the probe's accepted state, not played again;
    /// Exsanguinate then spends the mana.
    #[test]
    fn a_probed_mana_take_is_not_played_again() {
        let (mut state, ids) = table(
            &[
                ("Basalt Monolith", Zone::Battlefield),
                ("Power Artifact", Zone::Battlefield),
                ("Exsanguinate", Zone::Hand),
                ("Swamp", Zone::Battlefield),
                ("Swamp", Zone::Battlefield),
            ],
            [40; 4],
        );
        engine::game::effects::attach::attach_to(&mut state, ids[1], ids[0]);
        let (outcome, stats) = search(&state, &["Basalt Monolith", "Power Artifact"]);
        assert!(!stats.probed.is_empty(), "reach: a take was probed");
        assert_eq!(stats.replayed, 0, "a probed take was played again");
        assert!(matches!(outcome, SearchOutcome::Found(_)));
    }

    /// CR 732.2a + CR 800.4a: Heliod, Sun-Crowned and Walking Ballista against
    /// three opponents at 40. Each stage's take is trimmed to the laps that
    /// eliminate one opponent; the declaration `settle` weighs and the one
    /// `options` offers are the same, so its probe runs once and the take it
    /// played is the one declared.
    #[test]
    fn an_eliminating_take_is_probed_once_and_played_once() {
        let (mut state, ids) = table(
            &[
                ("Heliod, Sun-Crowned", Zone::Battlefield),
                ("Walking Ballista", Zone::Battlefield),
                ("Plains", Zone::Battlefield),
                ("Plains", Zone::Battlefield),
                ("Plains", Zone::Battlefield),
                ("Plains", Zone::Battlefield),
            ],
            [40; 4],
        );
        state
            .objects
            .get_mut(&ids[1])
            .expect("Walking Ballista")
            .counters
            .insert(engine::types::counter::CounterType::Plus1Plus1, 2);
        state.layers_dirty.mark_full();
        let (outcome, stats) = search(&state, &["Heliod, Sun-Crowned", "Walking Ballista"]);
        assert!(!stats.probed.is_empty(), "reach: a take was probed");
        assert_eq!(
            stats.replayed, 0,
            "a probed take was played or probed again"
        );
        assert!(matches!(outcome, SearchOutcome::Found(_)));
    }

    /// CR 104.2a + CR 732.2a: Phyrexian Altar, Gravecrawler and Walking Corpse
    /// with Zulaport Cutthroat drain three opponents at 7 together, so the take
    /// that kills them ends the game. That take is probed and declared from the
    /// probe's state, not played again.
    #[test]
    fn a_probed_take_that_wins_is_not_played_again() {
        let (state, _) = table(
            &[
                ("Phyrexian Altar", Zone::Battlefield),
                ("Walking Corpse", Zone::Battlefield),
                ("Gravecrawler", Zone::Graveyard),
                ("Swamp", Zone::Battlefield),
                ("Zulaport Cutthroat", Zone::Battlefield),
            ],
            [20, 7, 7, 7],
        );
        let (outcome, stats) = search(
            &state,
            &[
                "Phyrexian Altar",
                "Gravecrawler",
                "Walking Corpse",
                "Zulaport Cutthroat",
            ],
        );
        assert!(!stats.probed.is_empty(), "reach: a take was probed");
        assert_eq!(stats.replayed, 0, "a probed take was played again");
        assert!(matches!(outcome, SearchOutcome::Found(_)));
    }

    /// CR 601.2i + CR 608.3a: what a line's loop casts over again. Gravecrawler,
    /// sacrificed and then cast from the graveyard on every lap, is a spell cast
    /// and a creature entering each time. Power Artifact, cast from hand once to
    /// set the mana loop up, is part of no lap.
    #[test]
    fn only_a_spell_a_loop_casts_again_is_recast() {
        let search = |own: &[(&str, Zone)], pieces: &[&str]| {
            let (state, _) = table(own, [40; 4]);
            let pieces: Vec<String> = pieces.iter().map(|piece| piece.to_string()).collect();
            let found = search_line(
                &state,
                P0,
                &pieces,
                Deadline::none(),
                MAX_WORK,
                FinishRule::Discover,
                &HashSet::new(),
            );
            assert!(found.looped, "reach: {pieces:?} loops");
            found.recast
        };
        let altar = search(
            &[
                ("Phyrexian Altar", Zone::Battlefield),
                ("Walking Corpse", Zone::Battlefield),
                ("Gravecrawler", Zone::Battlefield),
                ("Swamp", Zone::Battlefield),
            ],
            &["Phyrexian Altar", "Gravecrawler", "Walking Corpse"],
        );
        assert_eq!(altar, BTreeSet::from([AxisKey::Casts, AxisKey::Etb]));
        let mana = search(
            &[
                ("Basalt Monolith", Zone::Battlefield),
                ("Power Artifact", Zone::Hand),
                ("Island", Zone::Battlefield),
                ("Island", Zone::Battlefield),
            ],
            &["Basalt Monolith", "Power Artifact"],
        );
        assert_eq!(mana, BTreeSet::new());
    }

    /// Apply `action` as the player the game waits on, as the search does.
    fn act(state: &mut GameState, action: GameAction) {
        apply_as_current_for_simulation(state, action.clone())
            .unwrap_or_else(|error| panic!("{action:?}: {error:?}"));
    }

    /// The answers the search tries first at `state`, from the root of a search
    /// for `pieces`.
    fn ranked(state: &GameState, pieces: &[&str]) -> Vec<GameAction> {
        let pieces: Vec<String> = pieces.iter().map(|piece| piece.to_string()).collect();
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&[]),
        );
        let reach = Reach {
            depth: DEPTHS[0],
            stages_left: STAGES,
            free_declarations: 0,
            stage_board: search.stage_board(state),
        };
        search
            .options(state, &Path::default(), &reach, None)
            .actions
    }

    /// Activate `outlet`'s first ability and pay its cost with `creature`: the
    /// position at the outlet's colour prompt.
    fn at_colour_prompt(state: &mut GameState, outlet: ObjectId, creature: ObjectId) {
        act(
            state,
            GameAction::ActivateAbility {
                source_id: outlet,
                ability_index: 0,
                payment_mode: Default::default(),
            },
        );
        act(
            state,
            GameAction::SelectCards {
                cards: vec![creature],
            },
        );
    }

    fn colour_answers(actions: &[GameAction]) -> Vec<ManaChoice> {
        actions
            .iter()
            .filter_map(|action| match action {
                GameAction::ChooseManaColor { choice, .. } => Some(choice.clone()),
                _ => None,
            })
            .collect()
    }

    /// CR 106.4: mana a lap makes is spent in that lap. At Phyrexian Altar's
    /// colour prompt with Gravecrawler ({B}) just sacrificed, Black is tried
    /// first; with Food Chain exiling Eternal Scourge ({3}) no piece asks for a
    /// colour, and the engine's order stands.
    #[test]
    fn a_colour_prompt_tries_first_the_colour_the_pieces_cost() {
        let (mut altar, ids) = table(
            &[
                ("Phyrexian Altar", Zone::Battlefield),
                ("Walking Corpse", Zone::Battlefield),
                ("Gravecrawler", Zone::Battlefield),
                ("Blood Artist", Zone::Battlefield),
            ],
            [40; 4],
        );
        at_colour_prompt(&mut altar, ids[0], ids[2]);
        assert!(
            matches!(altar.waiting_for, WaitingFor::ChooseManaColor { .. }),
            "reach: the Altar asks for a colour"
        );
        let colours = colour_answers(&ranked(
            &altar,
            &["Phyrexian Altar", "Gravecrawler", "Blood Artist"],
        ));
        assert_eq!(colours.len(), 5, "reach: five colours were issued");
        assert_eq!(colours[0], ManaChoice::SingleColor(ManaType::Black));

        let (mut chain, ids) = table(
            &[
                ("Food Chain", Zone::Battlefield),
                ("Eternal Scourge", Zone::Battlefield),
            ],
            [40; 4],
        );
        at_colour_prompt(&mut chain, ids[0], ids[1]);
        let issued: Vec<GameAction> = AiDecisionContract::issue(&chain, P0)
            .candidates
            .into_iter()
            .map(|candidate| candidate.action)
            .collect();
        let colours = colour_answers(&ranked(&chain, &["Food Chain", "Eternal Scourge"]));
        assert_eq!(colours.len(), 5, "reach: five colours were issued");
        assert_eq!(colours, colour_answers(&issued));
    }

    /// Thassa's Oracle and `spell` in a two-seat game, P0's library `library`
    /// top first, with lands enough to cast both and the card reference seeded
    /// as live hosts seed it.
    /// CR 705.1: no player knows how a coin will land before it is flipped. Krark, the
    /// Thumbless ("Whenever you cast an instant or sorcery spell, flip a coin. ... If you win
    /// the flip, copy that spell, ...") is in play with a Mountain, Lightning Bolt in hand, the
    /// opponent at 5: Bolt and its copy kill only on a won flip. Whatever the game's generator
    /// holds, the search certifies no line: one that won would have read the generator.
    #[test]
    fn a_line_that_rests_on_a_coin_flip_is_not_certified() {
        let db = crate::test_support::shared_integration_card_db();
        let pieces = vec![
            "Krark, the Thumbless".to_string(),
            "Lightning Bolt".to_string(),
        ];
        let found: Vec<bool> = (0..8u64)
            .map(|seed| {
                let mut scenario = GameScenario::new();
                scenario.at_phase(Phase::PreCombatMain);
                scenario.with_life(engine::game::scenario::P1, 5);
                scenario.with_library_top(P0, &["Wastes"; 10]);
                scenario.with_library_top(engine::game::scenario::P1, &["Wastes"; 10]);
                scenario.add_real_card(P0, "Krark, the Thumbless", Zone::Battlefield, db);
                scenario.add_real_card(P0, "Mountain", Zone::Battlefield, db);
                scenario.add_real_card(P0, "Lightning Bolt", Zone::Hand, db);
                let mut runner = scenario.build();
                let state = runner.state_mut();
                state.active_player = P0;
                state.priority_player = P0;
                state.loop_detection = LoopDetectionMode::Interactive;
                state.rng = engine::types::game_state::GameRng::seed_from_u64(seed);
                matches!(
                    find_winning_line(
                        runner.state(),
                        P0,
                        &pieces,
                        Deadline::none(),
                        FinishRule::Reserved(&[])
                    ),
                    SearchOutcome::Found(_)
                )
            })
            .collect();
        assert_eq!(found, vec![false; 8]);
    }

    /// CR 701.9b: a card discarded at random from a hand of one is no random result: it is that
    /// card. Hymn to Tourach ("Target player discards two cards at random.") with Megrim
    /// ("Whenever an opponent discards a card, this enchantment deals 2 damage to that player.")
    /// in play kills an opponent at 2 whose hand is one Swamp, whatever the game's generator
    /// holds: the search certifies that line.
    #[test]
    fn a_random_discard_that_cannot_vary_does_not_stop_a_line() {
        let db = crate::test_support::shared_integration_card_db();
        let pieces = vec!["Hymn to Tourach".to_string(), "Megrim".to_string()];
        let found: Vec<bool> = (0..4u64)
            .map(|seed| {
                let p1 = engine::game::scenario::P1;
                let mut scenario = GameScenario::new();
                scenario.at_phase(Phase::PreCombatMain);
                scenario.with_life(p1, 2);
                scenario.with_library_top(P0, &["Wastes"; 10]);
                scenario.with_library_top(p1, &["Wastes"; 10]);
                scenario.add_real_card(P0, "Megrim", Zone::Battlefield, db);
                scenario.add_real_card(P0, "Swamp", Zone::Battlefield, db);
                scenario.add_real_card(P0, "Swamp", Zone::Battlefield, db);
                scenario.add_real_card(P0, "Hymn to Tourach", Zone::Hand, db);
                scenario.add_real_card(p1, "Swamp", Zone::Hand, db);
                let mut runner = scenario.build();
                let state = runner.state_mut();
                state.active_player = P0;
                state.priority_player = P0;
                state.loop_detection = LoopDetectionMode::Interactive;
                state.rng = engine::types::game_state::GameRng::seed_from_u64(seed);
                matches!(
                    find_winning_line(
                        runner.state(),
                        P0,
                        &pieces,
                        Deadline::none(),
                        FinishRule::Reserved(&[])
                    ),
                    SearchOutcome::Found(_)
                )
            })
            .collect();
        assert_eq!(found, vec![true; 4]);
    }

    /// A booster pack whose every possible content is one card is no random result. Booster
    /// Tutor ("Open a sealed Magic booster pack, reveal the cards, and put one of them into your
    /// hand.") opens a pack from a Cube source whose cards are all Lightning Bolt, so the Bolt it
    /// puts into hand kills an opponent at 3 whatever the game's generator holds: the search
    /// certifies that line.
    #[test]
    fn a_booster_pack_that_cannot_vary_does_not_stop_a_line() {
        let db = crate::test_support::shared_integration_card_db();
        let bolt = db
            .get_face_by_name("Lightning Bolt")
            .cloned()
            .expect("the fixture has Lightning Bolt");
        let pieces = vec!["Booster Tutor".to_string(), "Lightning Bolt".to_string()];
        let found: Vec<bool> = (0..4u64)
            .map(|seed| {
                let p1 = engine::game::scenario::P1;
                let mut scenario = GameScenario::new();
                scenario.at_phase(Phase::PreCombatMain);
                scenario.with_life(p1, 3);
                scenario.with_library_top(P0, &["Wastes"; 10]);
                scenario.with_library_top(p1, &["Wastes"; 10]);
                scenario.add_real_card(P0, "Swamp", Zone::Battlefield, db);
                scenario.add_real_card(P0, "Mountain", Zone::Battlefield, db);
                scenario.add_real_card(P0, "Booster Tutor", Zone::Hand, db);
                let mut runner = scenario.build();
                let state = runner.state_mut();
                state.active_player = P0;
                state.priority_player = P0;
                state.loop_detection = LoopDetectionMode::Interactive;
                state.booster_shelf = std::sync::Arc::new(
                    engine::types::game_state::BoosterShelf::Cube(vec![bolt.clone(); 4]),
                );
                state.rng = engine::types::game_state::GameRng::seed_from_u64(seed);
                matches!(
                    find_winning_line(
                        runner.state(),
                        P0,
                        &pieces,
                        Deadline::none(),
                        FinishRule::Reserved(&[])
                    ),
                    SearchOutcome::Found(_)
                )
            })
            .collect();
        assert_eq!(found, vec![true; 4]);
    }

    fn oracle_and(spell: &str, library: &[&str]) -> GameState {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.with_library_top(P0, library);
        scenario.with_library_top(engine::game::scenario::P1, &["Wastes"; 30]);
        for (name, zone) in [
            ("Thassa's Oracle", Zone::Hand),
            (spell, Zone::Hand),
            ("Island", Zone::Battlefield),
            ("Island", Zone::Battlefield),
            ("Island", Zone::Battlefield),
            ("Swamp", Zone::Battlefield),
            ("Swamp", Zone::Battlefield),
        ] {
            scenario.add_real_card(P0, name, zone, db);
        }
        let mut runner = scenario.build();
        let state = runner.state_mut();
        state.active_player = P0;
        state.priority_player = P0;
        state.loop_detection = LoopDetectionMode::Interactive;
        state.all_card_names = db.card_names();
        runner.state().clone()
    }

    /// CR 401.2 + CR 608.2c: with no deck list registered, no line through
    /// Tainted Pact is certified. Which card each repetition shows, and how
    /// many cards it exiles before it stops, rest on the library's hidden
    /// order. Thassa's Oracle with the Pact over twelve distinct names, in that
    /// order and reversed: no line either way.
    /// Reach: the same board with Demonic Consultation, whose miss empties the
    /// library in any order, is certified.
    #[test]
    fn no_tainted_pact_line_is_certified() {
        let names: Vec<String> = (1..=12).map(|n| format!("Library Card {n:02}")).collect();
        let mut library: Vec<&str> = names.iter().map(String::as_str).collect();
        let (consultation, _) = search(
            &oracle_and("Demonic Consultation", &library),
            &["Thassa's Oracle", "Demonic Consultation"],
        );
        assert!(
            matches!(consultation, SearchOutcome::Found(_)),
            "reach: the Oracle line through Consultation is certified"
        );
        for _ in 0..2 {
            let (pact, _) = search(
                &oracle_and("Tainted Pact", &library),
                &["Thassa's Oracle", "Tainted Pact"],
            );
            assert!(
                !matches!(pact, SearchOutcome::Found(_)),
                "a line through Tainted Pact was certified"
            );
            library.reverse();
        }
    }

    /// P0 in its first main phase with `hand`, three Islands, two Swamps and
    /// `board` on the battlefield, over `library` (top first) and then
    /// `bottom`, real cards under it; the game's card database attached, and,
    /// when `deck_list`, every seat's deck list registered (CR 401.1).
    fn pact_table(
        hand: &[&str],
        board: &[&str],
        library: &[&str],
        bottom: &[&str],
        deck_list: bool,
    ) -> GameState {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.with_library_top(P0, library);
        scenario.with_library_top(engine::game::scenario::P1, &["Wastes"; 30]);
        for name in hand {
            scenario.add_real_card(P0, name, Zone::Hand, db);
        }
        for name in ["Island", "Island", "Island", "Swamp", "Swamp"]
            .iter()
            .chain(board)
        {
            scenario.add_real_card(P0, name, Zone::Battlefield, db);
        }
        for name in bottom {
            scenario.add_real_card(P0, name, Zone::Library, db);
        }
        let mut runner = scenario.build();
        let state = runner.state_mut();
        state.active_player = P0;
        state.priority_player = P0;
        state.loop_detection = LoopDetectionMode::Interactive;
        state.all_card_names = db.card_names();
        state.card_db = Some(crate::test_support::shared_integration_card_db_handle());
        if deck_list {
            crate::test_support::register_deck_lists(state, Some(db));
        }
        runner.state().clone()
    }

    const PACT_AND_ORACLE: [&str; 2] = ["Thassa's Oracle", "Tainted Pact"];
    fn distinct_names(count: usize) -> Vec<String> {
        (1..=count)
            .map(|n| format!("Library Card {n:02}"))
            .collect()
    }

    /// P0 in its first main phase with Thassa's Oracle and Tainted Pact in
    /// hand and `lands` untapped on the battlefield, over a library of ten
    /// distinct names and then `bottom`; the card database attached and every
    /// seat's deck list registered (CR 401.1).
    fn oracle_pact_lands(lands: &[&str], bottom: &[&str]) -> GameState {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        let names = distinct_names(10);
        let library: Vec<&str> = names.iter().map(String::as_str).collect();
        scenario.with_library_top(P0, &library);
        scenario.with_library_top(engine::game::scenario::P1, &["Wastes"; 30]);
        for name in PACT_AND_ORACLE {
            scenario.add_real_card(P0, name, Zone::Hand, db);
        }
        for name in lands {
            scenario.add_real_card(P0, name, Zone::Battlefield, db);
        }
        for name in bottom {
            scenario.add_real_card(P0, name, Zone::Library, db);
        }
        let mut state = scenario.build().state().clone();
        state.active_player = P0;
        state.priority_player = P0;
        state.loop_detection = LoopDetectionMode::Interactive;
        state.all_card_names = db.card_names();
        state.card_db = Some(crate::test_support::shared_integration_card_db_handle());
        crate::test_support::register_deck_lists(&mut state, Some(db));
        // A land that enters tapped unless a condition holds (Dragonskull
        // Summit) is set out untapped, as though it had been played earlier.
        for id in state.battlefield.clone() {
            state
                .objects
                .get_mut(&id)
                .expect("on the battlefield")
                .tapped = false;
        }
        state
    }

    /// CR 701.23a + CR 106.1: Thassa's Oracle ({U}{U}) and Tainted Pact
    /// ({1}{B}) in hand beside Spirebluff Canal, a Mountain, Dragonskull
    /// Summit and an uncracked Flooded Strand, Tropical Island in the library:
    /// the lands out make one blue, so the Oracle is cast only once the Strand
    /// is cracked for the Island. The line cracks it before it holds anything,
    /// then walks the library with the Pact and wins with the Oracle. With the
    /// Island out already, the line needs no fetch.
    #[test]
    fn a_line_cracks_a_fetch_land_for_the_colour_its_pieces_are_short_of() {
        let lands = ["Spirebluff Canal", "Mountain", "Dragonskull Summit"];
        let fetch = |state: &GameState, steps: &[LineStep]| {
            steps
                .iter()
                .filter(|step| fetches_a_land(state, &step.action))
                .count()
        };
        let mut uncracked = lands.to_vec();
        uncracked.push("Flooded Strand");
        let state = oracle_pact_lands(&uncracked, &["Tropical Island"]);
        let (outcome, _) = search(&state, &PACT_AND_ORACLE);
        let SearchOutcome::Found(steps) = &outcome else {
            panic!("no line through the Strand");
        };
        assert_eq!(fetch(&state, steps), 1, "the line cracked the Strand");
        assert!(matches!(
            replayed(state.clone(), steps),
            WaitingFor::GameOver { winner: Some(P0) }
        ));

        let mut fetched = lands.to_vec();
        fetched.push("Tropical Island");
        let state = oracle_pact_lands(&fetched, &[]);
        let (outcome, _) = search(&state, &PACT_AND_ORACLE);
        let SearchOutcome::Found(steps) = &outcome else {
            panic!("control: no line with the Island out");
        };
        assert_eq!(fetch(&state, steps), 0);
    }

    /// A land on P0's battlefield whose one ability searches P0's library for
    /// a `found` card and puts it onto the battlefield, with the action that
    /// activates it.
    fn searching_land(found: &str) -> (GameState, GameAction) {
        let mut scenario = GameScenario::new();
        let land = scenario
            .add_land_from_oracle(
                P0,
                "Searching Land",
                &format!(
                    "{{T}}, Sacrifice this land: Search your library for {found} card, put it onto the battlefield, then shuffle."
                ),
            )
            .id();
        let state = scenario.build().state().clone();
        let action = GameAction::ActivateAbility {
            source_id: land,
            ability_index: 0,
            payment_mode: Default::default(),
        };
        (state, action)
    }

    /// CR 701.23a: a land that searches for a land to put onto the battlefield
    /// is a fetch land; one that searches for a nonland card is not.
    #[test]
    fn a_land_that_searches_for_a_nonland_card_is_no_fetch_land() {
        let (state, action) = searching_land("a basic land");
        assert!(fetches_a_land(&state, &action));
        let (state, action) = searching_land("a creature");
        assert!(!fetches_a_land(&state, &action));
    }

    /// CR 111.7 + CR 704.5d: a token fetch land ceases to exist once it is
    /// sacrificed, but its activation stays counted on the line, and rewinding
    /// the line takes the count back.
    #[test]
    fn a_fetch_from_a_token_that_ceased_to_exist_stays_counted() {
        let (mut state, action) = searching_land("a basic land");
        let GameAction::ActivateAbility { source_id, .. } = action else {
            unreachable!("an activation");
        };
        state
            .objects
            .get_mut(&source_id)
            .expect("the land")
            .is_token = true;
        let pieces: Vec<String> = Vec::new();
        let search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&[]),
        );
        let mut path = Path::default();
        let before = path.mark();
        search.record(&mut path, &state, &action);
        state.battlefield.retain(|id| *id != source_id);
        state.objects.remove(&source_id);
        assert!(
            !fetches_a_land(&state, &action),
            "reach guard: the token is gone"
        );
        assert_eq!(path.fetches, 1);
        path.rewind(before);
        assert_eq!(path.fetches, 0);
    }

    /// `state` played on to the first "you may put that card into your hand"
    /// prompt of P0's Tainted Pact: the Pact cast, every player passing.
    fn at_first_walk_prompt(mut state: GameState) -> GameState {
        let cast = AiDecisionContract::issue(&state, P0)
            .candidates
            .into_iter()
            .map(|candidate| candidate.action)
            .find(|action| {
                matches!(action, GameAction::CastSpell { object_id, .. }
                    if state.objects[object_id].name == "Tainted Pact")
            })
            .expect("Tainted Pact is castable");
        act(&mut state, cast);
        for _ in 0..16 {
            match &state.waiting_for {
                WaitingFor::OptionalEffectChoice { .. } => return state,
                WaitingFor::Priority { .. } => act(&mut state, GameAction::PassPriority),
                other => panic!("unexpected prompt {}", other.variant_name()),
            }
        }
        panic!("Tainted Pact offered no card");
    }

    /// The answer a search started at `root` gives at the walk prompt of
    /// `state` by itself, without a choice of its own.
    fn walk_answer(root: &GameState, state: &GameState) -> Option<GameAction> {
        let pieces: Vec<String> = PACT_AND_ORACLE.iter().map(|p| p.to_string()).collect();
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&[]),
        );
        search.unseen_at_root = unseen_identities(root, P0);
        search.order_free_walk_answer(state).map(|step| step.answer)
    }

    /// `steps` replayed from `state`, every other player passing and accepting
    /// as the line assumes (CR 117.3d, CR 732.2c): the game they end.
    fn replayed(state: GameState, steps: &[LineStep]) -> WaitingFor {
        played(state, steps).waiting_for
    }

    /// `state` after the seat plays `steps`, every other player passing and
    /// accepting its shortcuts.
    fn played(mut state: GameState, steps: &[LineStep]) -> GameState {
        let others_answer = |state: &mut GameState| loop {
            let answer = match &state.waiting_for {
                WaitingFor::Priority { player } if *player != P0 => GameAction::PassPriority,
                WaitingFor::RespondToShortcut { player, .. } if *player != P0 => {
                    GameAction::RespondToShortcut {
                        response: ShortcutResponse::Accept,
                    }
                }
                _ => break,
            };
            act(state, answer);
        };
        for step in steps {
            others_answer(&mut state);
            assert_eq!(
                step.at,
                Fingerprint::of(&state, P0),
                "the line left the game"
            );
            act(&mut state, step.action.clone());
        }
        others_answer(&mut state);
        state
    }

    /// CR 401.1 + CR 401.2: without a registered deck list the seat cannot
    /// show that no two cards of its library share a name, so no line through
    /// Tainted Pact is certified, though the game has its card database. The
    /// walk's prompt gets no answer of its own.
    #[test]
    fn a_tainted_pact_line_without_a_deck_list_is_not_certified() {
        let names = distinct_names(12);
        let library: Vec<&str> = names.iter().map(String::as_str).collect();
        let state = pact_table(&PACT_AND_ORACLE, &[], &library, &[], false);
        assert_eq!(
            walk_answer(&state, &at_first_walk_prompt(state.clone())),
            None
        );
        let (pact, _) = search(&state, &PACT_AND_ORACLE);
        assert!(!matches!(pact, SearchOutcome::Found(_)));
    }

    /// CR 401.2 + CR 201.2a: a deck list with two cards of one name, both of
    /// which may still be in the library: whether the walk exiles both before
    /// it reaches the bottom rests on hidden order. No answer, no line.
    #[test]
    fn a_tainted_pact_line_over_a_possible_duplicate_is_not_certified() {
        let mut names = distinct_names(12);
        names[7] = names[3].clone();
        let library: Vec<&str> = names.iter().map(String::as_str).collect();
        let state = pact_table(&PACT_AND_ORACLE, &[], &library, &[], true);
        assert_eq!(
            walk_answer(&state, &at_first_walk_prompt(state.clone())),
            None
        );
        let (pact, _) = search(&state, &PACT_AND_ORACLE);
        assert!(!matches!(pact, SearchOutcome::Found(_)));
    }

    /// CR 201.2a + CR 401.2 + CR 608.2c: the Pact's first card shares its name
    /// with a card still in the library, which the deck list allows once more.
    /// The search starts before the cast, so the seat could not see the exiled
    /// card where it started: it is still one of the deck list's cards that may
    /// be anywhere it could not see.
    #[test]
    fn a_duplicate_exiled_after_the_root_rules_out_an_order_free_answer() {
        let mut names = distinct_names(12);
        names[9] = names[0].clone();
        let library: Vec<&str> = names.iter().map(String::as_str).collect();
        let root = pact_table(&PACT_AND_ORACLE, &[], &library, &[], true);
        assert_eq!(
            walk_answer(&root, &at_first_walk_prompt(root.clone())),
            None
        );
        // Reach: the same walk over distinct names has its answer.
        let names = distinct_names(12);
        let library: Vec<&str> = names.iter().map(String::as_str).collect();
        let root = pact_table(&PACT_AND_ORACLE, &[], &library, &[], true);
        assert_eq!(
            walk_answer(&root, &at_first_walk_prompt(root.clone())),
            Some(GameAction::DecideOptionalEffect { accept: false })
        );
    }

    /// CR 201.2a + CR 401.2 + CR 608.2c: the search starts at the walk's first
    /// prompt, so the seat saw the card the walk already exiled face up. The
    /// deck list's second card of its name may still be in the library, and
    /// the walk would stop on it: no order-free answer. Reach: from the same
    /// prompt over distinct names, the walk declines.
    #[test]
    fn a_name_the_walk_exiled_before_the_root_rules_out_an_order_free_answer() {
        let mut names = distinct_names(12);
        names[9] = names[0].clone();
        let library: Vec<&str> = names.iter().map(String::as_str).collect();
        let root = at_first_walk_prompt(pact_table(&PACT_AND_ORACLE, &[], &library, &[], true));
        let exiled_id = root
            .objects
            .values()
            .find(|object| object.zone == Zone::Exile && object.name == names[0])
            .map(|object| object.id)
            .expect("the walk exiled its first card");
        assert!(!unseen_identities(&root, P0).contains(&exiled_id));
        assert_eq!(walk_answer(&root, &root), None);
        let names = distinct_names(12);
        let library: Vec<&str> = names.iter().map(String::as_str).collect();
        let root = at_first_walk_prompt(pact_table(&PACT_AND_ORACLE, &[], &library, &[], true));
        assert_eq!(
            walk_answer(&root, &root),
            Some(GameAction::DecideOptionalEffect { accept: false })
        );
    }

    /// CR 401.1 + CR 608.2c: Thassa's Oracle with Tainted Pact over a library
    /// the deck list shows holds no two cards of a name, of twelve cards and of
    /// a Commander deck's eighty-five: the walk declines every card but the
    /// last and takes that one, leaving the library empty for the Oracle. The
    /// line is certified in library order and reversed, the same steps both
    /// ways, and replayed it wins both ways.
    #[test]
    fn a_tainted_pact_line_over_a_singleton_library_is_certified_in_any_order() {
        for size in [12, 85] {
            let names = distinct_names(size);
            let mut library: Vec<&str> = names.iter().map(String::as_str).collect();
            let mut lines: Vec<Vec<LineStep>> = Vec::new();
            for _ in 0..2 {
                let state = pact_table(&PACT_AND_ORACLE, &[], &library, &[], true);
                let (outcome, _) = search(&state, &PACT_AND_ORACLE);
                let SearchOutcome::Found(steps) = outcome else {
                    panic!("no line over {size} cards");
                };
                let declines = steps
                    .iter()
                    .filter(|step| {
                        step.action == GameAction::DecideOptionalEffect { accept: false }
                    })
                    .count();
                assert_eq!(declines, size - 1);
                assert!(matches!(
                    replayed(state, &steps),
                    WaitingFor::GameOver { winner: Some(P0) }
                ));
                lines.push(steps);
                library.reverse();
            }
            let recorded = |steps: &[LineStep]| format!("{steps:?}");
            assert_eq!(recorded(&lines[0]), recorded(&lines[1]));
        }
    }

    /// CR 401.2: the card the walk puts into hand is whichever card was at the
    /// bottom, so no certified line may use it. Thassa's Oracle at the bottom
    /// of a singleton library, Tainted Pact in hand: the walk puts the Oracle
    /// into hand, castable, and still no line is certified.
    #[test]
    fn the_card_a_walk_puts_into_hand_is_never_used() {
        let names = distinct_names(12);
        let library: Vec<&str> = names.iter().map(String::as_str).collect();
        let state = pact_table(&["Tainted Pact"], &[], &library, &["Thassa's Oracle"], true);
        // Reach: the walk's answers put the Oracle into hand, and it can be cast.
        let walked = after_walk(&state, at_first_walk_prompt(state.clone()));
        let oracle = walked.players[0]
            .hand
            .iter()
            .copied()
            .find(|id| walked.objects[id].name == "Thassa's Oracle")
            .expect("the walk put the Oracle into hand");
        assert!(AiDecisionContract::issue(&walked, P0)
            .candidates
            .iter()
            .any(|candidate| matches!(candidate.action,
                GameAction::CastSpell { object_id, .. } if object_id == oracle)));
        let (outcome, _) = search(&state, &PACT_AND_ORACLE);
        assert!(!matches!(outcome, SearchOutcome::Found(_)));
    }

    /// `state` once P0's Tainted Pact walk is over: every walk prompt answered
    /// as a search started at `root` answers it, every other player passing.
    fn after_walk(root: &GameState, mut state: GameState) -> GameState {
        while let Some(answer) = walk_answer(root, &state) {
            act(&mut state, answer);
            while matches!(state.waiting_for, WaitingFor::Priority { player } if player != P0) {
                act(&mut state, GameAction::PassPriority);
            }
        }
        state
    }

    /// CR 401.2: a card the seat could not see where it started stays unknown
    /// when the line draws it. Two Islands in the library, one on top; Peek
    /// ("Look at target player's hand. Draw a card.") draws it, and the
    /// search's copy of the game shows one Island left. In another order Peek
    /// draws another card and the Pact may exile both Islands, so no line is
    /// certified. Reach: over a singleton library the same hand has a line.
    #[test]
    fn a_card_drawn_before_the_walk_stays_unknown() {
        let hand = ["Thassa's Oracle", "Tainted Pact", "Peek"];
        let lands = ["Island", "Swamp"];
        let mut names = distinct_names(12);
        names[0] = "Island".to_string();
        names[11] = "Island".to_string();
        let library: Vec<&str> = names.iter().map(String::as_str).collect();
        let state = pact_table(&hand, &lands, &library, &[], true);
        let (outcome, _) = search(&state, &hand);
        assert!(!matches!(outcome, SearchOutcome::Found(_)));
        let names = distinct_names(12);
        let library: Vec<&str> = names.iter().map(String::as_str).collect();
        let state = pact_table(&hand, &lands, &library, &[], true);
        let (outcome, _) = search(&state, &hand);
        let SearchOutcome::Found(steps) = outcome else {
            panic!("no line over a singleton library");
        };
        assert!(matches!(
            replayed(state, &steps),
            WaitingFor::GameOver { winner: Some(P0) }
        ));
    }

    /// CR 401.2: which cards the walk exiles rests on hidden order as much as
    /// which one it puts into hand: in another order any card it exiled could
    /// have been the last. Eternal Scourge ("You may cast this card from
    /// exile.") second from the bottom of a singleton library, Impact Tremors
    /// ("Whenever a creature you control enters, this enchantment deals 1
    /// damage to each opponent.") in play, P1 at 1 life: the walk exiles the
    /// Scourge, which can then be cast from exile for the win, and still no
    /// line is certified. Reach: searched from where the walk ended, with the
    /// Scourge face up in exile, the line is.
    #[test]
    fn a_card_the_walk_exiled_is_never_used() {
        const PIECES: [&str; 3] = ["Tainted Pact", "Eternal Scourge", "Impact Tremors"];
        let names = distinct_names(12);
        let library: Vec<&str> = names.iter().map(String::as_str).collect();
        let bottom = ["Eternal Scourge", "Peek"];
        let mut state = pact_table(
            &["Tainted Pact"],
            &["Impact Tremors"],
            &library,
            &bottom,
            true,
        );
        state.players[1].life = 1;
        let (outcome, _) = search(&state, &PIECES);
        assert!(!matches!(outcome, SearchOutcome::Found(_)));
        let walked = after_walk(&state, at_first_walk_prompt(state.clone()));
        let scourge = walked
            .objects
            .values()
            .find(|object| object.name == "Eternal Scourge")
            .expect("the Scourge");
        assert_eq!(scourge.zone, Zone::Exile);
        let (outcome, _) = search(&walked, &PIECES);
        assert!(matches!(outcome, SearchOutcome::Found(_)));
    }

    const DRAKE_AND_FLING: [&str; 3] = ["Tainted Pact", "Fling", "Crackling Drake"];

    /// Crackling Drake ("power is equal to the total number of instant and
    /// sorcery cards you own in exile and in your graveyard") in play, Tainted
    /// Pact and Fling ("sacrifice a creature … deals damage equal to the
    /// sacrificed creature's power to any target") in hand, over a library of
    /// the real cards `library` alone (top first), P1 at 2 life.
    fn drake_table(library: &[&str]) -> GameState {
        let mut state = pact_table(
            &["Tainted Pact", "Fling"],
            &["Crackling Drake", "Mountain"],
            &[],
            library,
            true,
        );
        state.players[1].life = 2;
        state
    }

    /// CR 401.2 + CR 604.3: which card a walk leaves in hand rests on hidden
    /// order even when no step names it, and the Drake's power reads it. Over
    /// Brainstorm then Grizzly Bears the walk exiles Brainstorm and takes the
    /// Bears: the Pact and Brainstorm make the Drake a 2/x, and Fling for 2 wins
    /// on the search's copy. Had the Bears been exiled and Brainstorm taken, the
    /// Drake would be a 1/x and Fling would not win, so no line is certified in
    /// either order. Reach: searched from where the walk ended, with the
    /// Brainstorm face up in exile, the line is.
    #[test]
    fn a_win_that_rests_on_the_card_a_walk_left_in_hand_is_not_certified() {
        let mut library = ["Brainstorm", "Grizzly Bears"];
        for _ in 0..2 {
            let (outcome, _) = search(&drake_table(&library), &DRAKE_AND_FLING);
            assert!(!matches!(outcome, SearchOutcome::Found(_)));
            library.reverse();
        }
        let state = drake_table(&["Brainstorm", "Grizzly Bears"]);
        let walked = after_walk(&state, at_first_walk_prompt(state.clone()));
        let (outcome, _) = search(&walked, &DRAKE_AND_FLING);
        assert!(matches!(outcome, SearchOutcome::Found(_)));
    }

    /// CR 401.2 + CR 604.3: over Brainstorm and Opt, both instants, the Drake is
    /// a 2/x whichever one the walk leaves in hand, so Fling wins in every
    /// order: the line is certified in library order and reversed, and
    /// replayed it wins both ways.
    #[test]
    fn a_win_that_holds_for_every_card_a_walk_could_leave_in_hand_is_certified() {
        let mut library = ["Brainstorm", "Opt"];
        for _ in 0..2 {
            let state = drake_table(&library);
            let (outcome, _) = search(&state, &DRAKE_AND_FLING);
            let SearchOutcome::Found(steps) = outcome else {
                panic!("no line over {library:?}");
            };
            assert!(matches!(
                replayed(state, &steps),
                WaitingFor::GameOver { winner: Some(P0) }
            ));
            library.reverse();
        }
    }

    /// A two-seat game, P0 in its first main phase: `own` placed for P0 (each
    /// `(name, zone)`), `library` real cards on top of P0's library in that
    /// order over twenty distinct filler names, P1 at `life`.
    fn two_seat(
        own: &[(&str, Zone)],
        library: &[&str],
        life: i32,
    ) -> (GameState, Vec<ObjectId>, Vec<ObjectId>) {
        let db = crate::test_support::shared_integration_card_db();
        let filler: Vec<String> = (1..=20).map(|n| format!("Library Card {n:02}")).collect();
        let filler: Vec<&str> = filler.iter().map(String::as_str).collect();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.with_life(engine::game::scenario::P1, life);
        scenario.with_library_top(P0, &filler);
        scenario.with_library_top(engine::game::scenario::P1, &["Wastes"; 30]);
        let ids: Vec<ObjectId> = own
            .iter()
            .map(|(name, zone)| scenario.add_real_card(P0, name, *zone, db))
            .collect();
        let top: Vec<ObjectId> = library
            .iter()
            .map(|name| scenario.add_real_card(P0, name, Zone::Library, db))
            .collect();
        let mut runner = scenario.build();
        let state = runner.state_mut();
        state.active_player = P0;
        state.priority_player = P0;
        state.loop_detection = LoopDetectionMode::Interactive;
        let rest: Vec<ObjectId> = state
            .library_of(P0)
            .iter()
            .copied()
            .filter(|id| !top.contains(id))
            .collect();
        *state.library_of_mut(P0) = top.iter().chain(&rest).copied().collect();
        (runner.state().clone(), ids, top)
    }

    /// CR 406.3: a card an opponent's effect exiled face down (Gonti, Lord of
    /// Luxury) is one its owner cannot see. Two positions that differ only in
    /// which card that is look the same to the seat, so the search ranks the
    /// Altar's colours the same in both.
    #[test]
    fn a_card_exiled_face_down_changes_no_ranking() {
        let exiled_face_down = |state: &mut GameState, id: ObjectId| {
            let object = state.objects.get_mut(&id).expect("the exiled card");
            object.face_down = true;
        };
        let mut colours = Vec::new();
        for hidden in ["Gravecrawler", "Grizzly Bears"] {
            let (mut state, ids) = table(
                &[
                    ("Phyrexian Altar", Zone::Battlefield),
                    ("Walking Corpse", Zone::Battlefield),
                    (hidden, Zone::Exile),
                ],
                [40; 4],
            );
            exiled_face_down(&mut state, ids[2]);
            assert!(
                !engine::ai_support::visible_identity_test(&state, P0)(ids[2]),
                "reach: P0 cannot see the face-down card"
            );
            at_colour_prompt(&mut state, ids[0], ids[1]);
            let ranked = colour_answers(&ranked(&state, &["Phyrexian Altar", "Gravecrawler"]));
            assert_eq!(ranked.len(), 5, "reach: five colours were issued");
            colours.push(ranked);
        }
        assert_eq!(colours[0], colours[1], "the ranking read a hidden card");
    }

    /// Fling ("As an additional cost to cast this spell, sacrifice a creature.")
    /// cast at the opponent, at its sacrifice prompt: Craw Wurm, Lurrus of the
    /// Dream-Den and five Memnites on the battlefield beside two Mountains and
    /// `extra` more Wastes. The prompt and the Craw Wurm's id.
    fn at_flings_sacrifice(extra: usize) -> (GameState, ObjectId) {
        let mut own = vec![
            ("Fling", Zone::Hand),
            ("Craw Wurm", Zone::Battlefield),
            ("Lurrus of the Dream-Den", Zone::Battlefield),
            ("Mountain", Zone::Battlefield),
            ("Mountain", Zone::Battlefield),
        ];
        own.extend([("Memnite", Zone::Battlefield); 5]);
        own.extend(std::iter::repeat_n(("Wastes", Zone::Battlefield), extra));
        let (mut state, ids, _) = two_seat(&own, &[], 6);
        let card_id = state.objects[&ids[0]].card_id;
        act(
            &mut state,
            GameAction::CastSpell {
                object_id: ids[0],
                card_id,
                targets: Vec::new(),
                payment_mode: Default::default(),
            },
        );
        for _ in 0..4 {
            if sacrifices(&state) > PROMPT_BRANCHES {
                break;
            }
            act(
                &mut state,
                GameAction::ChooseTarget {
                    target: Some(TargetRef::Player(engine::game::scenario::P1)),
                },
            );
        }
        assert!(
            sacrifices(&state) > PROMPT_BRANCHES,
            "reach: the sacrifice offers more answers than the search keeps, at {:?}",
            state.waiting_for
        );
        (state, ids[1])
    }

    fn sacrifices(state: &GameState) -> usize {
        AiDecisionContract::issue(state, P0)
            .candidates
            .iter()
            .filter(|candidate| matches!(candidate.action, GameAction::SelectCards { .. }))
            .count()
    }

    /// CR 601.2c + CR 701.21a: at Fling's sacrifice with the opponent at 6, Craw
    /// Wurm (power 6, a named piece) is the only lethal answer. The cards Lurrus
    /// can cast again come first among the answers of their rank, and nowhere
    /// else: the Wurm keeps its place at the head, and is never cut.
    #[test]
    fn reordering_a_prompt_never_changes_which_answers_it_keeps() {
        let (state, wurm) = at_flings_sacrifice(0);
        let answers = ranked(&state, &["Fling", "Craw Wurm"]);
        let memnite = |action: &GameAction| {
            matches!(action, GameAction::SelectCards { cards }
                if cards.iter().all(|card| state.objects[card].name == "Memnite"))
        };
        assert_eq!(
            answers.first(),
            Some(&GameAction::SelectCards { cards: vec![wurm] }),
            "the lethal sacrifice keeps its place: {answers:?}"
        );
        let last_memnite = answers.iter().rposition(memnite);
        let first_other = answers
            .iter()
            .skip(1)
            .position(|action| !memnite(action))
            .map(|at| at + 1);
        assert!(
            last_memnite.is_some() && first_other.is_some_and(|other| Some(other) > last_memnite),
            "reach: the Memnites Lurrus can cast again come before the rank's other answers: {answers:?}"
        );
    }

    /// What a search leaves out, to compare it with the search as it is.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Without {
        Nothing,
        /// Orders answers as the search did before the long-lap orders.
        LongLapOrders,
        /// Tries no attack after a take; everything else as it is.
        AttackTrials,
    }

    /// Whether a search for `pieces` from `state` within `budget`, leaving out
    /// `without`, finds a line; and the work its selections played ahead cost.
    fn found_within(
        state: &GameState,
        pieces: &[&str],
        budget: usize,
        without: Without,
    ) -> (bool, usize) {
        let (found, search) = searched_within(state, pieces, budget, without);
        (found, search.probe_work)
    }

    /// What a search for `pieces` from `state` within `budget`, leaving out
    /// `without`, spent, and whether it found a line.
    fn searched_within(
        state: &GameState,
        pieces: &[&str],
        budget: usize,
        without: Without,
    ) -> (bool, Spent) {
        let pieces: Vec<String> = pieces.iter().map(|piece| piece.to_string()).collect();
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            budget,
            FinishRule::Reserved(&[]),
        );
        search.main_order = without == Without::LongLapOrders;
        search.attack_trials = without != Without::AttackTrials;
        let found = matches!(search.run(state, &HashSet::new()), SearchOutcome::Found(_));
        (
            found,
            Spent {
                probe_work: search.probe_work,
                attack_work: search.attack_work,
                attacks: search.ledger.attacks,
            },
        )
    }

    /// The allowances a search spent beside its own work.
    struct Spent {
        probe_work: usize,
        attack_work: usize,
        /// Attack trials it ran.
        attacks: usize,
    }

    /// At every budget in `budgets` where the search without `without` finds a
    /// line from `state`, the search as it is finds it too, and plays
    /// selections ahead, and tries attacks after takes, within their
    /// allowances.
    fn never_loses_a_line(state: &GameState, pieces: &[&str], budgets: &[usize], without: Without) {
        assert!(
            budgets
                .iter()
                .any(|budget| found_within(state, pieces, *budget, without).0),
            "reach: the line is found within the budgets tried"
        );
        for budget in budgets {
            let (found, spent) = searched_within(state, pieces, *budget, Without::Nothing);
            assert!(
                spent.probe_work <= budget / PROBE_SHARE,
                "the probes spent {} of an allowance of {} at {budget}",
                spent.probe_work,
                budget / PROBE_SHARE
            );
            assert!(
                spent.attack_work <= budget / ATTACK_SHARE,
                "the attack trials spent {} of an allowance of {} at {budget}",
                spent.attack_work,
                budget / ATTACK_SHARE
            );
            if found_within(state, pieces, *budget, without).0 {
                assert!(found, "the new orders lost the line at {budget}");
            }
        }
    }

    /// The same prompt on a board of five hundred permanents, where every apply
    /// costs 32 work: playing the selections ahead is billed apart and never
    /// past its allowance (at 32 the allowance is 4, less than one probe), so at
    /// no budget does the search lose the kill it found before.
    #[test]
    fn playing_selections_ahead_never_starves_the_line_on_a_wide_board() {
        let (state, _) = at_flings_sacrifice(480);
        assert!(
            1 + state.battlefield.len() / PERMANENTS_PER_WORK >= 30,
            "reach: an apply costs about 32 work"
        );
        let budgets: Vec<usize> = (1..=24).map(|step| step * 32).collect();
        never_loses_a_line(
            &state,
            &["Fling", "Craw Wurm"],
            &budgets,
            Without::LongLapOrders,
        );
    }

    /// Goblin Bombardment ("Sacrifice a creature: This enchantment deals 1
    /// damage to any target.") with two creatures to sacrifice and the opponent
    /// at 1: at no budget do the new orders lose the kill.
    #[test]
    fn playing_selections_ahead_never_costs_a_line() {
        let (state, _, _) = two_seat(
            &[
                ("Goblin Bombardment", Zone::Battlefield),
                ("Grizzly Bears", Zone::Battlefield),
                ("Walking Corpse", Zone::Battlefield),
            ],
            &[],
            1,
        );
        let budgets: Vec<usize> = (1..=96).collect();
        never_loses_a_line(
            &state,
            &["Goblin Bombardment"],
            &budgets,
            Without::LongLapOrders,
        );
    }

    /// Putting back what the stage began with only breaks ties within a rank.
    /// Goblin Bombardment, Gravecrawler ("You may cast this card from your
    /// graveyard as long as you control a Zombie.") and the Zombie Walking
    /// Corpse, with the opponent at 2: the kill is two activations, sacrificing
    /// both creatures. Recasting Gravecrawler between them is a detour, and at
    /// no budget may it cost the kill.
    #[test]
    fn putting_back_the_stage_never_detours_past_a_kill() {
        let (state, _, _) = two_seat(
            &[
                ("Goblin Bombardment", Zone::Battlefield),
                ("Gravecrawler", Zone::Battlefield),
                ("Walking Corpse", Zone::Battlefield),
                ("Swamp", Zone::Battlefield),
                ("Swamp", Zone::Battlefield),
            ],
            &[],
            2,
        );
        let budgets: Vec<usize> = (1..=96).collect();
        never_loses_a_line(
            &state,
            &["Goblin Bombardment", "Gravecrawler"],
            &budgets,
            Without::LongLapOrders,
        );
    }

    /// A lap replay only breaks ties within a rank, and never carries one target
    /// slot's answer to another. Soul's Fire ("Target creature you control
    /// deals damage equal to its power to any target.") with two Grizzly Bears,
    /// mana for one cast, and the opponent at 2: a Bear is the source, the
    /// opponent the target. At no budget may replaying the Bear at the second
    /// slot cost the kill.
    #[test]
    fn a_lap_replay_never_detours_past_a_kill() {
        let (state, _, _) = two_seat(
            &[
                ("Soul's Fire", Zone::Hand),
                ("Grizzly Bears", Zone::Battlefield),
                ("Grizzly Bears", Zone::Battlefield),
                ("Mountain", Zone::Battlefield),
                ("Mountain", Zone::Battlefield),
                ("Mountain", Zone::Battlefield),
            ],
            &[],
            2,
        );
        let budgets: Vec<usize> = (1..=64).collect();
        never_loses_a_line(&state, &["Soul's Fire"], &budgets, Without::LongLapOrders);
    }

    /// CR 406.3: two positions that differ only in which card an opponent
    /// exiled face down have the same lap key, so the line replays the same
    /// answer in both.
    #[test]
    fn a_hidden_card_changes_no_lap_key_and_no_replay() {
        let mut keys = Vec::new();
        let mut firsts = Vec::new();
        for hidden in ["Gravecrawler", "Grizzly Bears"] {
            let (mut state, ids) = table(
                &[
                    ("Phyrexian Altar", Zone::Battlefield),
                    ("Walking Corpse", Zone::Battlefield),
                    (hidden, Zone::Exile),
                ],
                [40; 4],
            );
            state
                .objects
                .get_mut(&ids[2])
                .expect("the exiled card")
                .face_down = true;
            at_colour_prompt(&mut state, ids[0], ids[1]);
            let visible = engine::ai_support::visible_identity_test(&state, P0);
            let key = lap_key(&state, P0, &visible);
            keys.push(key);
            // The line answered Green here on its last lap.
            let green = GameAction::ChooseManaColor {
                choice: ManaChoice::SingleColor(ManaType::Green),
                count: 1,
            };
            let path = Path {
                answers: vec![(keys[0], green.clone())],
                ..Path::default()
            };
            let pieces = vec!["Phyrexian Altar".to_string(), "Gravecrawler".to_string()];
            let mut search = Search::new(
                P0,
                &pieces,
                Deadline::none(),
                MAX_WORK,
                FinishRule::Reserved(&[]),
            );
            let reach = Reach {
                depth: DEPTHS[0],
                stages_left: STAGES,
                free_declarations: 0,
                stage_board: search.stage_board(&state),
            };
            let actions = search.options(&state, &path, &reach, None).actions;
            assert!(actions.contains(&green), "reach: Green was issued");
            firsts.push(actions.first().cloned());
        }
        assert_eq!(keys[0], keys[1], "the lap key read a hidden card");
        assert_eq!(firsts[0], firsts[1]);
        assert_eq!(
            firsts[0],
            Some(GameAction::ChooseManaColor {
                choice: ManaChoice::SingleColor(ManaType::Green),
                count: 1,
            }),
            "the line replays its last lap's answer in both"
        );
    }

    /// A two-seat game, P0 to act in `phase` of its own turn: `own` placed for
    /// P0 (each `(name, zone)`), `theirs` on P1's battlefield, P1 at `life`,
    /// both libraries stocked. The state, P0's ids and P1's ids.
    fn duel(
        own: &[(&str, Zone)],
        theirs: &[&str],
        life: i32,
        phase: Phase,
    ) -> (GameState, Vec<ObjectId>, Vec<ObjectId>) {
        let db = crate::test_support::shared_integration_card_db();
        let p1 = engine::game::scenario::P1;
        let mut scenario = GameScenario::new();
        scenario.at_phase(phase);
        scenario.with_life(p1, life);
        scenario.with_library_top(P0, &["Wastes"; 30]);
        scenario.with_library_top(p1, &["Wastes"; 30]);
        let mine = own
            .iter()
            .map(|(name, zone)| scenario.add_real_card(P0, name, *zone, db))
            .collect();
        let others = theirs
            .iter()
            .map(|name| scenario.add_real_card(p1, name, Zone::Battlefield, db))
            .collect();
        let mut runner = scenario.build();
        let state = runner.state_mut();
        state.active_player = P0;
        state.priority_player = P0;
        state.loop_detection = LoopDetectionMode::Interactive;
        (runner.state().clone(), mine, others)
    }

    /// A search for P0 billed to the attack allowance, as the combat finish is.
    fn finishing<'a>(pieces: &'a [String]) -> Search<'a> {
        let mut search = Search::new(
            P0,
            pieces,
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&[]),
        );
        search.billing = Billing::Attack;
        search
    }

    /// CR 508.1 + CR 509.1 + CR 510.1: Craw Wurm (6/4) and Grizzly Bears
    /// attack an opponent at 8. Unblocked they kill, so an opponent who blocks
    /// badly (or a model of one) would die; but an untapped Grizzly Bears of
    /// theirs can block the Wurm, and then only 2 damage is dealt. The finish
    /// certifies no attack there. With that creature tapped there is no block,
    /// and it does.
    #[test]
    fn a_combat_finish_holds_against_every_block() {
        let pieces: Vec<String> = Vec::new();
        for tapped in [false, true] {
            let (mut state, _, theirs) = duel(
                &[
                    ("Craw Wurm", Zone::Battlefield),
                    ("Grizzly Bears", Zone::Battlefield),
                ],
                &["Grizzly Bears"],
                8,
                Phase::PreCombatMain,
            );
            state
                .objects
                .get_mut(&theirs[0])
                .expect("their Bears")
                .tapped = tapped;
            assert!(
                combat_ai::attack_power(&state, P0) >= 8,
                "reach: an unblocked attack kills"
            );
            let mut search = finishing(&pieces);
            let finish = search.finish_in_combat(state);
            assert!(
                search.ledger.work.contains_key("witness"),
                "reach: the witness replayed the attack"
            );
            match (tapped, finish) {
                (false, Some(steps)) => {
                    panic!("an attack a block survives was certified: {steps:?}")
                }
                (true, None) => panic!("reach: the unblockable attack was not certified"),
                (true, Some(steps)) => assert!(
                    steps
                        .iter()
                        .any(|step| matches!(step.action, GameAction::DeclareAttackers { .. })),
                    "the finish attacks: {steps:?}"
                ),
                (false, None) => {}
            }
        }
    }

    /// The witness debits every reducer apply it makes to what the attack
    /// allowance has left, and stops there. Thirty Memnites against an
    /// opponent at 1 with two untapped Grizzly Bears: 31 × 31 blocks to replay
    /// is more than the allowance holds, so the witness stops and nothing is
    /// certified, although every block leaves a Memnite through; the trial
    /// never spends past its allowance. With one blocker it fits.
    #[test]
    fn a_combat_finish_stays_within_its_allowance() {
        let pieces: Vec<String> = Vec::new();
        for blockers in [2, 1] {
            let own = vec![("Memnite", Zone::Battlefield); 30];
            let theirs = vec!["Grizzly Bears"; blockers];
            let (state, _, _) = duel(&own, &theirs, 1, Phase::PreCombatMain);
            let mut search = finishing(&pieces);
            let finish = search.finish_in_combat(state);
            assert!(
                search.ledger.work.contains_key("witness"),
                "reach: the witness ran"
            );
            assert!(search.attack_work <= search.attack_allowance());
            assert_eq!(finish.is_some(), blockers == 1, "{blockers} blockers");
        }
    }

    /// Kiki-Jiki, Mirror Breaker and Deceiver Exarch (1/4), the opponent at 40
    /// with no creature. In the precombat main phase the search, having found
    /// no line of its own, takes the token offer sized for the attack (Exarch
    /// tokens add 1 power a repetition) and wins in combat. After combat it
    /// tries no attack: the offer is made (reach) and no line is found.
    #[test]
    fn a_token_loop_wins_by_attacking_only_before_combat() {
        let pieces = vec![
            "Kiki-Jiki, Mirror Breaker".to_string(),
            "Deceiver Exarch".to_string(),
        ];
        for phase in [Phase::PreCombatMain, Phase::PostCombatMain] {
            let (state, _, _) = duel(
                &[
                    ("Kiki-Jiki, Mirror Breaker", Zone::Battlefield),
                    ("Deceiver Exarch", Zone::Battlefield),
                ],
                &[],
                40,
                phase,
            );
            let mut search = Search::new(
                P0,
                &pieces,
                Deadline::none(),
                MAX_WORK,
                FinishRule::Reserved(&[]),
            );
            let outcome = search.run(&state, &HashSet::new());
            assert!(
                search.ledger.offers > 0,
                "reach: the token loop was offered"
            );
            match (phase, outcome) {
                (Phase::PreCombatMain, SearchOutcome::Found(steps)) => {
                    let declared = steps.iter().find_map(|step| match step.action {
                        GameAction::DeclareShortcut {
                            count: IterationCount::Fixed(count),
                            ..
                        } => Some(count),
                        _ => None,
                    });
                    assert!(
                        declared.is_some_and(|count| count > OBJECT_REPETITIONS),
                        "the take was sized for the attack: {declared:?}"
                    );
                    assert!(steps
                        .iter()
                        .any(|step| matches!(step.action, GameAction::DeclareAttackers { .. })));
                }
                (Phase::PreCombatMain, _) => panic!("no line before combat"),
                (_, SearchOutcome::Found(steps)) => {
                    panic!("a line after combat: {steps:?}")
                }
                (_, _) => assert_eq!(search.ledger.attacks, 0, "an attack was tried after combat"),
            }
        }
    }

    /// The window from the take to the witness is closed. Kiki-Jiki with
    /// Felidar Guardian: the take ends with the last lap's Felidar trigger on
    /// the stack, which would resolve before combat, so the trial declines
    /// there (reach: it ran) and the search finds no line.
    #[test]
    fn a_take_that_leaves_its_trigger_on_the_stack_is_not_finished() {
        let pieces = vec![
            "Kiki-Jiki, Mirror Breaker".to_string(),
            "Felidar Guardian".to_string(),
        ];
        let (state, _, _) = duel(
            &[
                ("Kiki-Jiki, Mirror Breaker", Zone::Battlefield),
                ("Felidar Guardian", Zone::Battlefield),
            ],
            &[],
            40,
            Phase::PreCombatMain,
        );
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            400,
            FinishRule::Reserved(&[]),
        );
        let outcome = search.run(&state, &HashSet::new());
        assert!(search.ledger.attacks > 0, "reach: an attack was tried");
        assert!(search.ledger.window > 0, "the trial declined at the window");
        assert!(!matches!(outcome, SearchOutcome::Found(_)));
    }

    /// The attack trials have their own work and run after the search's own
    /// passes. Basalt Monolith under Power Artifact with Walking Ballista in
    /// hand, the opponent at 6: at no budget does the search lose the line it
    /// finds without the trials. Reach: at a budget too small for the line, a
    /// trial ran from the mana take (mana adds no attack).
    #[test]
    fn an_attack_trial_never_costs_a_line() {
        let state = basalt_ballista();
        let pieces = ["Basalt Monolith", "Power Artifact", "Walking Ballista"];
        let budgets: Vec<usize> = (1..=48).map(|step| step * 8).collect();
        assert!(
            budgets.iter().any(|budget| {
                let (found, spent) = searched_within(&state, &pieces, *budget, Without::Nothing);
                !found && spent.attacks > 0
            }),
            "reach: a trial ran where the search found no line"
        );
        never_loses_a_line(&state, &pieces, &budgets, Without::AttackTrials);
    }

    /// CR 101.2 + CR 104.2a + CR 704.5a: Craw Wurm (6/4) and Grizzly Bears
    /// attack an opponent at 2 with an untapped 4/4 flier. Every block costs
    /// them their life, but with Platinum Angel ("You can't lose the game and
    /// your opponents can't win the game.") only the Angel blocking the Wurm,
    /// which kills it, ends the game: unblocked, they live below 0. The finish
    /// certifies nothing there. Reach: with Serra Angel (a vanilla 4/4 flier
    /// here) every block wins, and it attacks.
    #[test]
    fn a_combat_finish_wins_in_every_block_not_only_the_worst() {
        let pieces: Vec<String> = Vec::new();
        for (angel, wins) in [("Platinum Angel", false), ("Serra Angel", true)] {
            let (state, _, _) = duel(
                &[
                    ("Craw Wurm", Zone::Battlefield),
                    ("Grizzly Bears", Zone::Battlefield),
                ],
                &[angel],
                2,
                Phase::PreCombatMain,
            );
            let mut search = finishing(&pieces);
            let finish = search.finish_in_combat(state);
            assert!(
                search.ledger.work.contains_key("witness"),
                "reach: the witness replayed the attack against {angel}"
            );
            assert_eq!(finish.is_some(), wins, "{angel}: {finish:?}");
        }
    }

    /// Verbatim Oracle text (Scryfall `cards/named?exact=Phabine, Boss's
    /// Confidant`).
    const PHABINE: &str = "Creature tokens you control have haste.\n\
         Parley — At the beginning of combat on your turn, each player reveals the top card \
         of their library. For each land card revealed this way, you create a 1/1 green and \
         white Citizen creature token. Then creatures you control get +1/+1 until end of turn \
         for each nonland card revealed this way. Then each player draws a card.";

    /// CR 401.2: what a parley reveals is the libraries' hidden order. Kiki-Jiki,
    /// Felidar Guardian and Phabine against Wurmcoil Engine (lifelink) at 20:
    /// the take sized for the attack is lethal through Wurmcoil's block only if
    /// the beginning-of-combat reveal shows nonland cards (+1/+1 each); two
    /// lands give two 1/1 Citizens instead, and the defender lives. The same
    /// visible board with the tops two lands, or two nonland cards: the search
    /// decides the same in both, because a trial that meets a reveal before its
    /// attack stops (reach: it did, in both). Without that stop the nonland
    /// order certifies the attack and the land order does not.
    #[test]
    fn an_attack_trial_never_rests_on_a_reveal() {
        let db = crate::test_support::shared_integration_card_db();
        let p1 = engine::game::scenario::P1;
        let pieces = vec![
            "Kiki-Jiki, Mirror Breaker".to_string(),
            "Felidar Guardian".to_string(),
        ];
        let mut found = Vec::new();
        for lands in [true, false] {
            let mut scenario = GameScenario::new();
            scenario.at_phase(Phase::PreCombatMain);
            scenario.with_life(p1, 20);
            for seat in [P0, p1] {
                scenario.with_library_top(seat, &["Library Card"; 29]);
                if lands {
                    scenario.add_land_to_library_top(seat, "Revealed Land");
                } else {
                    scenario.add_spell_to_library_top(seat, "Revealed Spell", false);
                }
            }
            scenario.add_real_card(P0, "Kiki-Jiki, Mirror Breaker", Zone::Battlefield, db);
            scenario.add_real_card(P0, "Felidar Guardian", Zone::Battlefield, db);
            scenario.add_creature_from_oracle(P0, "Phabine, Boss's Confidant", 3, 6, PHABINE);
            scenario.add_real_card(p1, "Wurmcoil Engine", Zone::Battlefield, db);
            let mut runner = scenario.build();
            let state = runner.state_mut();
            state.active_player = P0;
            state.priority_player = P0;
            state.loop_detection = LoopDetectionMode::Interactive;
            let state = runner.state().clone();
            let mut search = Search::new(
                P0,
                &pieces,
                Deadline::none(),
                MAX_WORK,
                FinishRule::Reserved(&[]),
            );
            let outcome = search.run(&state, &HashSet::new());
            assert!(
                search.ledger.window > 0,
                "reach: a trial met the reveal (lands {lands})"
            );
            found.push(matches!(outcome, SearchOutcome::Found(_)));
        }
        assert_eq!(found[0], found[1], "the decision rested on hidden order");
    }

    /// A search for `pieces` from `state` with `max_work` and its deadline at
    /// `limit` units of work billed to any allowance; with or without attack
    /// trials. Whether it found a line, and what it spent.
    fn searched_by_the_clock(
        state: &GameState,
        pieces: &[&str],
        max_work: usize,
        limit: usize,
        attack_trials: bool,
    ) -> (bool, Spent, usize) {
        let pieces: Vec<String> = pieces.iter().map(|piece| piece.to_string()).collect();
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            max_work,
            FinishRule::Reserved(&[]),
        );
        search.clock = Clock::Work { limit };
        search.attack_trials = attack_trials;
        let found = matches!(search.run(state, &HashSet::new()), SearchOutcome::Found(_));
        let ticks = search.work + search.probe_work + search.attack_work;
        (
            found,
            Spent {
                probe_work: search.probe_work,
                attack_work: search.attack_work,
                attacks: search.ledger.attacks,
            },
            ticks,
        )
    }

    /// Basalt Monolith under Power Artifact with Walking Ballista in hand, the
    /// opponent at 6, a two-seat game.
    fn basalt_ballista() -> GameState {
        let (mut state, ids, _) = duel(
            &[
                ("Basalt Monolith", Zone::Battlefield),
                ("Power Artifact", Zone::Battlefield),
                ("Walking Ballista", Zone::Hand),
                ("Mountain", Zone::Battlefield),
                ("Mountain", Zone::Battlefield),
            ],
            &[],
            6,
            Phase::PreCombatMain,
        );
        engine::game::effects::attach::attach_to(&mut state, ids[1], ids[0]);
        state
    }

    /// Attack trials run only after the search's own passes found nothing, so
    /// at every deadline where the search without them finds Basalt Monolith's
    /// line to Walking Ballista, the search with them finds it too. Reach: the
    /// line is found by some deadline in the sweep, and where the passes ran
    /// out of work before the deadline and found nothing, a trial ran in the
    /// time left (mana adds no attack).
    #[test]
    fn an_attack_trial_never_costs_the_search_its_deadline() {
        let state = basalt_ballista();
        let pieces = ["Basalt Monolith", "Power Artifact", "Walking Ballista"];
        let mut found_alone = false;
        for limit in (1..=30).map(|step| step * 8) {
            let (alone, _, _) = searched_by_the_clock(&state, &pieces, MAX_WORK, limit, false);
            if alone {
                found_alone = true;
                let (with, _, _) = searched_by_the_clock(&state, &pieces, MAX_WORK, limit, true);
                assert!(with, "the trials cost the line at a deadline of {limit}");
            }
        }
        assert!(found_alone, "reach: the line is found by some deadline");
        let (found, spent, _) = searched_by_the_clock(&state, &pieces, 48, 480, true);
        assert!(
            !found && spent.attacks > 0,
            "reach: a trial ran where the search alone found nothing"
        );
    }

    /// Kiki-Jiki and Deceiver Exarch, the opponent at 20, a search of 240 work:
    /// its own passes run out of work and the trials follow. Wherever the
    /// deadline falls, the trials never run past it: the search ends by the
    /// deadline, or where its own passes ended without trials. Reach: at a
    /// late deadline a trial wins, and at an earlier one a trial ran and was
    /// cut short.
    #[test]
    fn an_attack_trial_never_runs_past_the_deadline() {
        let (state, _, _) = duel(
            &[
                ("Kiki-Jiki, Mirror Breaker", Zone::Battlefield),
                ("Deceiver Exarch", Zone::Battlefield),
            ],
            &[],
            20,
            Phase::PreCombatMain,
        );
        let pieces = ["Kiki-Jiki, Mirror Breaker", "Deceiver Exarch"];
        // Where the passes alone end, given all the time they want.
        let (_, _, passes) = searched_by_the_clock(&state, &pieces, 240, usize::MAX, false);
        let (mut won, mut cut) = (false, false);
        // Every deadline from where the passes end, one unit apart near there
        // (an apply that ran past the deadline would show at one), and eight apart
        // on to past where a trial wins.
        for limit in (passes..passes + 24).chain((passes + 24..passes + 100).step_by(8)) {
            let (found, spent, ticks) = searched_by_the_clock(&state, &pieces, 240, limit, true);
            assert!(
                ticks <= limit,
                "the trials ran to {ticks} past a deadline of {limit} (the passes end at {passes})"
            );
            won |= found;
            cut |= !found && spent.attacks > 0;
        }
        assert!(won, "reach: a trial wins by a late deadline");
        assert!(cut, "reach: a trial was cut short by an earlier one");
    }

    /// A trial makes no apply its allowance cannot pay for in full, the first
    /// take at an offer included. Kiki-Jiki and Deceiver Exarch beside sixteen
    /// Wastes (so every apply costs two units) with the attack allowance used up
    /// before the search starts: no trial apply at all. With one unit left: a
    /// trial starts, and its first take is never made.
    #[test]
    fn a_spent_allowance_stops_a_trial_before_its_first_take() {
        let mut own = vec![
            ("Kiki-Jiki, Mirror Breaker", Zone::Battlefield),
            ("Deceiver Exarch", Zone::Battlefield),
        ];
        own.extend([("Wastes", Zone::Battlefield); 16]);
        let (state, _, _) = duel(&own, &[], 20, Phase::PreCombatMain);
        let pieces = vec![
            "Kiki-Jiki, Mirror Breaker".to_string(),
            "Deceiver Exarch".to_string(),
        ];
        for left in [0, 1] {
            let mut search = Search::new(
                P0,
                &pieces,
                Deadline::none(),
                400,
                FinishRule::Reserved(&[]),
            );
            search.attack_work = search.attack_allowance() - left;
            let outcome = search.run(&state, &HashSet::new());
            assert!(
                search.ledger.offers > 0,
                "reach: the token loop was offered"
            );
            assert!(
                search.attack_work <= search.attack_allowance(),
                "{left} left: the trial spent {} of {}",
                search.attack_work,
                search.attack_allowance()
            );
            assert!(!search.ledger.work.contains_key("attack"), "{left} left");
            if left > 0 {
                assert!(search.ledger.attacks > 0, "reach: a trial started");
            }
            assert!(!matches!(outcome, SearchOutcome::Found(_)));
        }
    }

    /// CR 401.2 + CR 732.2a: a random choice is hidden until it is made.
    /// Crystalline Giant gets a random counter at the beginning of combat;
    /// with flying, menace or first strike Sacred Cat (lifelink) cannot save
    /// its controller from the take sized for the attack, with any other it
    /// can. Kiki-Jiki and Deceiver Exarch beside the Giant, the opponent at 12
    /// with the Cat: the same visible board under random streams that give the
    /// Giant each kind of counter (reach) is decided the same way, because the
    /// trial declines at the Giant's trigger.
    #[test]
    fn an_attack_trial_never_rests_on_a_random_counter() {
        let (state, ids, _) = duel(
            &[
                ("Kiki-Jiki, Mirror Breaker", Zone::Battlefield),
                ("Deceiver Exarch", Zone::Battlefield),
                ("Crystalline Giant", Zone::Battlefield),
            ],
            &["Sacred Cat"],
            12,
            Phase::PreCombatMain,
        );
        let giant = ids[2];
        let evasive = |seed: u64| {
            let mut state = state.clone();
            state.rng = engine::types::game_state::GameRng::seed_from_u64(seed);
            for _ in 0..16 {
                if !state.objects[&giant].counters.is_empty() {
                    break;
                }
                act(&mut state, GameAction::PassPriority);
            }
            let counters = format!("{:?}", state.objects[&giant].counters);
            assert!(!counters.is_empty(), "reach: the Giant got a counter");
            ["Flying", "Menace", "FirstStrike"]
                .iter()
                .any(|kind| counters.contains(kind))
        };
        let (lethal, safe) = (
            (0..64).find(|seed| evasive(*seed)),
            (0..64).find(|seed| !evasive(*seed)),
        );
        let (Some(lethal), Some(safe)) = (lethal, safe) else {
            panic!("reach: some stream gives the Giant evasion and some does not");
        };
        let pieces = vec![
            "Kiki-Jiki, Mirror Breaker".to_string(),
            "Deceiver Exarch".to_string(),
        ];
        let mut found = Vec::new();
        for seed in [lethal, safe] {
            let mut state = state.clone();
            state.rng = engine::types::game_state::GameRng::seed_from_u64(seed);
            let mut search = Search::new(
                P0,
                &pieces,
                Deadline::none(),
                1200,
                FinishRule::Reserved(&[]),
            );
            let outcome = search.run(&state, &HashSet::new());
            assert!(search.ledger.window > 0, "reach: the trial met the trigger");
            found.push(matches!(outcome, SearchOutcome::Found(_)));
        }
        assert_eq!(
            found[0], found[1],
            "the decision rested on the random stream"
        );
    }

    /// P0 at its first main phase with `hand` in hand and `board` on the
    /// battlefield beside three Islands and two Mountains, its library the real
    /// cards `library` (top first), every other seat `opponents` Wastes, each
    /// seat's deck list registered (CR 401.1).
    fn breach_table(
        players: u8,
        hand: &[&str],
        board: &[&str],
        library: &[&str],
        opponents: usize,
    ) -> GameState {
        breach_table_on(
            players,
            hand,
            board,
            library,
            opponents,
            &["Island", "Island", "Island", "Mountain", "Mountain"],
        )
    }

    /// [`breach_table`] with `lands` in place of its Islands and Mountains.
    fn breach_table_on(
        players: u8,
        hand: &[&str],
        board: &[&str],
        library: &[&str],
        opponents: usize,
        lands: &[&str],
    ) -> GameState {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = if players == 2 {
            GameScenario::new()
        } else {
            GameScenario::new_n_player(players, 7)
        };
        scenario.at_phase(Phase::PreCombatMain);
        for name in library {
            scenario.add_real_card(P0, name, Zone::Library, db);
        }
        let wastes = vec!["Wastes"; opponents];
        for seat in 1..players {
            scenario.with_library_top(PlayerId(seat), &wastes);
        }
        for name in hand {
            scenario.add_real_card(P0, name, Zone::Hand, db);
        }
        for name in lands.iter().chain(board) {
            scenario.add_real_card(P0, name, Zone::Battlefield, db);
        }
        let mut runner = scenario.build();
        let state = runner.state_mut();
        state.active_player = P0;
        state.priority_player = P0;
        state.loop_detection = LoopDetectionMode::Interactive;
        state.all_card_names = db.card_names();
        state.card_db = Some(crate::test_support::shared_integration_card_db_handle());
        crate::test_support::register_deck_lists(state, Some(db));
        runner.state().clone()
    }

    /// `count` Wastes with `card` at `at` (0 is the top).
    fn library_with(card: &'static str, at: usize, count: usize) -> Vec<&'static str> {
        let mut library = vec!["Wastes"; count];
        library.insert(at, card);
        library
    }

    fn drive_search(state: &GameState, pieces: &[&str], finish: FinishRule<'_>) -> LineSearch {
        let pieces: Vec<String> = pieces.iter().map(|piece| piece.to_string()).collect();
        search_line(
            state,
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK,
            finish,
            &HashSet::new(),
        )
    }

    const ORACLE: &str = "Thassa's Oracle";

    /// CR 702.138a + CR 702.40a + CR 104.2b: Underworld Breach and Brain Freeze
    /// in hand beside Lion's Eye Diamond or Lotus Petal, Thassa's Oracle at the
    /// top, the middle or the bottom of a library of 21: the line drives the
    /// copies into the seat's own library until it is empty, then casts the
    /// Oracle from the graveyard by escape, and wins, whatever the random
    /// stream.
    #[test]
    fn a_breach_line_mills_its_own_library_into_the_oracle() {
        let finish = [ORACLE.to_string()];
        for (mana, wastes, at, seed) in [
            ("Lion's Eye Diamond", 20, 0, 0),
            ("Lion's Eye Diamond", 20, 10, 1),
            ("Lion's Eye Diamond", 20, 20, 2),
            ("Lotus Petal", 30, 0, 3),
            ("Lotus Petal", 30, 15, 0),
            ("Lotus Petal", 30, 30, 1),
        ] {
            let mut state = breach_table(
                2,
                &["Underworld Breach", "Brain Freeze"],
                &[mana],
                &library_with(ORACLE, at, wastes),
                30,
            );
            state.rng = engine::types::game_state::GameRng::seed_from_u64(seed);
            let search = drive_search(
                &state,
                &["Underworld Breach", mana, "Brain Freeze"],
                FinishRule::Reserved(&finish),
            );
            let SearchOutcome::Found(steps) = &search.outcome else {
                panic!("{mana}, Oracle at {at}: no line");
            };
            assert!(search.drive_start.is_some(), "{mana}: the line drove");
            assert!(
                matches!(
                    replayed(state.clone(), steps),
                    WaitingFor::GameOver { winner: Some(P0) }
                ),
                "{mana}, Oracle at {at}: the line wins"
            );
        }
    }

    /// CR 106.4 + CR 104.2b: with Lion's Eye Diamond out and a card in the
    /// graveyard that only makes an opponent draw (white, as the storm spell is
    /// blue), the drive that mills the seat's own library makes blue with the
    /// Diamond each time: the other card finishes no line of an empty own
    /// library, so its colour asks for nothing.
    #[test]
    fn a_self_mill_drive_makes_the_storm_spells_colour() {
        let finish = [ORACLE.to_string()];
        let mut state = led_table(&library_with(ORACLE, 10, 20));
        let db = crate::test_support::shared_integration_card_db();
        let face = db.get_face_by_name("Bargain").expect("in the fixture");
        let bargain =
            engine::game::deck_loading::create_object_from_card_face(&mut state, face, P0);
        engine::game::zones::move_to_zone(&mut state, bargain, Zone::Graveyard, &mut Vec::new());
        crate::test_support::register_deck_lists(&mut state, Some(db));
        let search = drive_search(&state, &BREACH_LED, FinishRule::Reserved(&finish));
        let SearchOutcome::Found(steps) = &search.outcome else {
            panic!("no line");
        };
        let start = search.drive_start.expect("the line drove");
        let colours: Vec<&ManaChoice> = steps[start..]
            .iter()
            .filter_map(|step| match step.action() {
                GameAction::ChooseManaColor { choice, .. } => Some(choice),
                _ => None,
            })
            .collect();
        assert!(!colours.is_empty(), "reach guard: the drive made mana");
        assert!(
            colours
                .iter()
                .all(|choice| **choice == ManaChoice::SingleColor(ManaType::Blue)),
            "{colours:?}"
        );
    }

    /// CR 106.4 + CR 121.4: once the drive has milled the opponent out, the
    /// finisher's colour comes first. Underworld Breach and the Diamond out,
    /// Brain Freeze and Wheel of Fortune ("Each player discards their hand,
    /// then draws seven cards.", `{2}{R}`) in hand, and Islands the only
    /// lands: the Diamond makes blue for the storm spell, then red for the
    /// Wheel, and the line wins.
    #[test]
    fn a_drive_whose_aim_is_met_makes_the_finishers_colour() {
        let state = breach_table_on(
            2,
            &["Brain Freeze", "Wheel of Fortune"],
            &["Underworld Breach", "Lion's Eye Diamond"],
            &["Wastes"; 30],
            9,
            &["Island"; 5],
        );
        let search = drive_search(&state, &BREACH_LED, FinishRule::Reserved(&[]));
        let SearchOutcome::Found(steps) = &search.outcome else {
            panic!("no line");
        };
        let start = search.drive_start.expect("the line drove");
        let colours: Vec<&ManaChoice> = steps[start..]
            .iter()
            .filter_map(|step| match step.action() {
                GameAction::ChooseManaColor { choice, .. } => Some(choice),
                _ => None,
            })
            .collect();
        let position = |colour: ManaType| {
            colours
                .iter()
                .position(|choice| **choice == ManaChoice::SingleColor(colour))
        };
        let blue = position(ManaType::Blue).expect("reach guard: the storm spell's colour");
        let red = position(ManaType::Red).expect("the finisher's colour");
        assert!(blue < red, "the storm spell's colour first: {colours:?}");
        assert!(matches!(
            replayed(state, steps),
            WaitingFor::GameOver { winner: Some(P0) }
        ));
    }

    /// CR 603.3b + CR 702.40a: with Lotus Petal out and City of Brass
    /// ("Whenever City of Brass becomes tapped, it deals 1 damage to you.") the
    /// seat's only blue land, Brain Freeze is cast with the City tapped, and
    /// its trigger fires beside the storm trigger: the seat orders the two. The
    /// drive answers that prompt as the engine offers it and plays on, so the
    /// line is found well inside a rehearsal's work.
    #[test]
    fn a_breach_line_drives_through_a_land_trigger_beside_the_storm_trigger() {
        let finish = [ORACLE.to_string()];
        let pieces = ["Underworld Breach", "Lotus Petal", "Brain Freeze"];
        let state = breach_table_on(
            2,
            &["Underworld Breach", "Brain Freeze"],
            &["Lotus Petal"],
            &library_with(ORACLE, 15, 30),
            30,
            &[
                "Mountain",
                "Mountain",
                "Mountain",
                "Mountain",
                "City of Brass",
            ],
        );
        let pieces: Vec<String> = pieces.iter().map(|piece| piece.to_string()).collect();
        let search = search_line(
            &state,
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK / 4,
            FinishRule::Reserved(&finish),
            &HashSet::new(),
        );
        let SearchOutcome::Found(steps) = &search.outcome else {
            panic!("no line within {} work", MAX_WORK / 4);
        };
        assert!(search.drive_start.is_some(), "the line drove");
        assert!(
            steps
                .iter()
                .any(|step| matches!(step.action(), GameAction::OrderTriggers { .. })),
            "the line ordered the triggers that fired together"
        );
        assert!(matches!(
            replayed(state.clone(), steps),
            WaitingFor::GameOver { winner: Some(P0) }
        ));
    }

    const BREACH_LED: [&str; 3] = ["Underworld Breach", "Lion's Eye Diamond", "Brain Freeze"];

    /// The Lion's Eye Diamond table: Breach and Brain Freeze in hand, the
    /// Diamond out, `library` for P0.
    fn led_table(library: &[&str]) -> GameState {
        breach_table(
            2,
            &["Underworld Breach", "Brain Freeze"],
            &["Lion's Eye Diamond"],
            library,
            30,
        )
    }

    fn object_named(state: &GameState, name: &str) -> ObjectId {
        state
            .objects
            .values()
            .find(|object| object.name == name)
            .map(|object| object.id)
            .unwrap_or_else(|| panic!("no {name}"))
    }

    /// CR 702.40a + CR 707.10c: a line that mills the seat's own library
    /// keeps every copy of Brain Freeze on the seat: each copy's prompt is
    /// answered by keeping its targets, never by choosing another player.
    #[test]
    fn a_self_mill_keeps_every_copy_on_the_seat() {
        let finish = [ORACLE.to_string()];
        let state = led_table(&library_with(ORACLE, 10, 20));
        let search = drive_search(&state, &BREACH_LED, FinishRule::Reserved(&finish));
        let SearchOutcome::Found(steps) = &search.outcome else {
            panic!("no line");
        };
        let actions: Vec<&GameAction> = steps.iter().map(LineStep::action).collect();
        assert!(
            actions.contains(&&GameAction::KeepAllCopyTargets),
            "the copies were kept"
        );
        assert!(
            !actions.iter().any(|action| matches!(
                action,
                GameAction::ChooseTarget {
                    target: Some(TargetRef::Player(player))
                } if *player != P0
            )),
            "no copy was aimed elsewhere"
        );
    }

    /// CR 401.2 + CR 702.138a: Dark Ritual on top of the library and Thassa's
    /// Oracle at its bottom. The line mills both. It never exiles the Oracle
    /// to an escape cost, and never casts or targets the Ritual, a card the
    /// seat could not see where the search began, while any card is left in
    /// its library.
    #[test]
    fn a_drive_never_exiles_its_finisher_nor_names_a_card_it_milled_unseen() {
        let finish = [ORACLE.to_string()];
        let mut library = vec!["Dark Ritual"];
        library.extend(library_with(ORACLE, 19, 19));
        let state = led_table(&library);
        let ritual = object_named(&state, "Dark Ritual");
        let oracle = object_named(&state, ORACLE);
        let search = drive_search(&state, &BREACH_LED, FinishRule::Reserved(&finish));
        let SearchOutcome::Found(steps) = &search.outcome else {
            panic!("no line");
        };
        let mut game = state.clone();
        for step in steps {
            while let WaitingFor::Priority { player } = &game.waiting_for {
                if *player == P0 {
                    break;
                }
                act(&mut game, GameAction::PassPriority);
            }
            let fodder = matches!(
                game.waiting_for,
                WaitingFor::PayCost {
                    kind: PayCostKind::ExileFromZone { .. },
                    ..
                }
            );
            let named = step.action().related_object_ids();
            if fodder {
                assert!(!named.contains(&oracle), "the Oracle was exiled as fodder");
            } else if named.contains(&ritual) {
                assert!(
                    game.library_of(P0).is_empty(),
                    "the Ritual was named while the library held cards"
                );
            }
            act(&mut game, step.action().clone());
        }
        assert!(matches!(
            replayed(state, steps),
            WaitingFor::GameOver { winner: Some(P0) }
        ));
    }

    /// CR 401.2: Dark Ritual milled from where the seat could not see it, with
    /// Underworld Breach out and a Swamp to pay its escape. While the library
    /// holds a card the search never casts it, though the engine offers the
    /// cast. Once the library is empty a rehearsal may, and a game only when
    /// the Ritual is a reserved finisher.
    #[test]
    fn a_card_milled_unseen_is_cast_only_once_its_library_is_empty() {
        let root = breach_table(
            2,
            &[],
            &["Underworld Breach", "Swamp"],
            &["Dark Ritual", "Wastes", "Wastes", "Wastes", "Wastes"],
            30,
        );
        let ritual = object_named(&root, "Dark Ritual");
        let mill = |state: &mut GameState, count: usize| {
            let top: Vec<ObjectId> = state.library_of(P0).iter().copied().take(count).collect();
            for id in top {
                engine::game::zones::move_to_zone(state, id, Zone::Graveyard, &mut Vec::new());
            }
        };
        let mut milled = root.clone();
        mill(&mut milled, 4);
        let mut emptied = milled.clone();
        mill(&mut emptied, 1);
        let cast = |action: &GameAction| matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == ritual);
        let offered = |state: &GameState| {
            AiDecisionContract::issue(state, P0)
                .candidates
                .iter()
                .any(|candidate| cast(&candidate.action))
        };
        assert!(
            offered(&milled) && offered(&emptied),
            "reach: the engine offers the Ritual's escape"
        );
        let pieces = vec!["Underworld Breach".to_string()];
        let tried = |state: &GameState, finish: FinishRule<'_>| {
            let mut search = Search::new(P0, &pieces, Deadline::none(), MAX_WORK, finish);
            search.begin(&root, &HashSet::new());
            // A line that drove tries every cast the seat has.
            let path = Path {
                drive_start: Some(0),
                ..Path::default()
            };
            let reach = Reach {
                depth: DEPTHS[0],
                stages_left: STAGES,
                free_declarations: 0,
                stage_board: search.stage_board(state),
            };
            search
                .options(state, &path, &reach, None)
                .actions
                .iter()
                .any(cast)
        };
        let reserved = ["Dark Ritual".to_string()];
        assert!(!tried(&milled, FinishRule::Discover), "a card is left");
        assert!(
            tried(&emptied, FinishRule::Discover),
            "a rehearsal casts it"
        );
        assert!(!tried(&emptied, FinishRule::Reserved(&[])), "not reserved");
        assert!(
            tried(&emptied, FinishRule::Reserved(&reserved)),
            "a reserved finisher"
        );
    }

    /// CR 701.17a + CR 603.2: a card of the seat's deck list that notices
    /// being milled (Gaea's Blessing shuffles the graveyard into the library;
    /// Kozilek, Butcher of Truth and Ulamog, the Infinite Gyre shuffle it in
    /// too) rules out a drive that mills the seat's own library. Reach: a
    /// library of Wastes alone allows it, for a finisher the line may cast
    /// once milled unseen: a reserved one, or any in a rehearsal. A game that
    /// reserved no finisher never mills itself for one it could not cast.
    #[test]
    fn a_card_that_notices_a_mill_rules_out_milling_the_seat() {
        let reserved = [ORACLE.to_string()];
        let aims = |card: &'static str, finish: FinishRule<'_>| {
            let state = led_table(&library_with(card, 5, 10));
            let mut search = Search::new(P0, &[], Deadline::none(), MAX_WORK, finish);
            search.begin(&state, &HashSet::new());
            search.drive_aims(&state, &Path::default())
        };
        assert_eq!(
            aims(ORACLE, FinishRule::Reserved(&reserved)),
            vec![Aim::Own],
            "reach: an inert library"
        );
        assert_eq!(aims(ORACLE, FinishRule::Discover), vec![Aim::Own]);
        assert!(
            !aims(ORACLE, FinishRule::Reserved(&[])).contains(&Aim::Own),
            "an Oracle the game may not cast once milled"
        );
        for card in [
            "Gaea's Blessing",
            "Kozilek, Butcher of Truth",
            "Ulamog, the Infinite Gyre",
        ] {
            let mut library = library_with(card, 5, 10);
            library.push(ORACLE);
            let state = led_table(&library);
            let mut search = Search::new(
                P0,
                &[],
                Deadline::none(),
                MAX_WORK,
                FinishRule::Reserved(&reserved),
            );
            search.begin(&state, &HashSet::new());
            assert!(
                !search
                    .drive_aims(&state, &Path::default())
                    .contains(&Aim::Own),
                "{card} in the deck list"
            );
        }
    }

    /// CR 121.4 + CR 704.5b + CR 504.1: milling every opponent's library to
    /// nothing wins no game this turn: a player loses for drawing from an
    /// empty library, and the next draw is theirs, in their draw step. With
    /// no card that makes them draw this turn, the drive is not even tried,
    /// and a drive that empties their library leaves the game going.
    #[test]
    fn milling_the_opponents_out_alone_is_no_win() {
        let state = breach_table(
            2,
            &["Underworld Breach", "Brain Freeze"],
            &["Lion's Eye Diamond"],
            &["Wastes"; 30],
            9,
        );
        let pieces: Vec<String> = BREACH_LED.iter().map(|piece| piece.to_string()).collect();
        let mut search = Search::new(P0, &pieces, Deadline::none(), 600, FinishRule::Discover);
        search.begin(&state, &HashSet::new());
        assert!(
            search.drive_aims(&state, &Path::default()).is_empty(),
            "no finisher to drive for"
        );
        let drive = drive::run(
            &mut search,
            &state,
            &Path::default(),
            Aim::Opponents { keep: 1 },
        )
        .expect("reach: the drive mills");
        assert_eq!(drive.state.library_of(P1).len(), 0, "P1 milled out");
        assert!(
            !matches!(drive.state.waiting_for, WaitingFor::GameOver { .. }),
            "the game goes on"
        );
        let mut search = Search::new(P0, &pieces, Deadline::none(), 600, FinishRule::Discover);
        assert!(!matches!(
            search.run(&state, &HashSet::new()),
            SearchOutcome::Found(_)
        ));
    }

    /// CR 121.4 + CR 704.5b: four players, Faerie Mastermind ("{3}{U}: Each
    /// player draws a card.") out beside the Diamond. The copies empty the
    /// three opponents' libraries, and the seat's own only as far as the
    /// graveyard needs fuel; the Mastermind makes every player draw, the
    /// opponents lose together, and the seat wins with a card still in its
    /// library. The drive stays within its allowance.
    #[test]
    fn a_forced_draw_finishes_three_milled_opponents() {
        let state = breach_table(
            4,
            &["Underworld Breach", "Brain Freeze"],
            &["Lion's Eye Diamond", "Faerie Mastermind"],
            &["Wastes"; 40],
            20,
        );
        let search = drive_search(&state, &BREACH_LED, FinishRule::Reserved(&[]));
        let SearchOutcome::Found(steps) = &search.outcome else {
            panic!("no line");
        };
        assert!(search.drive_start.is_some(), "the line drove");
        let game = played(state, steps);
        assert!(matches!(
            game.waiting_for,
            WaitingFor::GameOver { winner: Some(P0) }
        ));
        assert!(!game.library_of(P0).is_empty(), "the seat kept a card");
    }

    /// Two players, the Diamond cast from hand beside Breach so the first
    /// Brain Freeze ("Target player mills three cards.") makes two copies,
    /// Faerie Mastermind out, P1 with one card in library and P0 with
    /// `seat_library`. The drive under the aim that keeps one card for P0's
    /// own draw, and the search's line.
    fn nearly_empty_opponent(seat_library: usize) -> (GameState, Option<Drive>, LineSearch) {
        let state = breach_table(
            2,
            &["Underworld Breach", "Lion's Eye Diamond", "Brain Freeze"],
            &["Faerie Mastermind"],
            &vec!["Wastes"; seat_library],
            1,
        );
        let pieces: Vec<String> = BREACH_LED.iter().map(|piece| piece.to_string()).collect();
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&[]),
        );
        search.begin(&state, &HashSet::new());
        let drive = drive::run(
            &mut search,
            &state,
            &Path::default(),
            Aim::Opponents { keep: 1 },
        );
        let line = drive_search(&state, &BREACH_LED, FinishRule::Reserved(&[]));
        (state, drive, line)
    }

    /// CR 702.40a + CR 121.4 + CR 704.5b: a copy aimed at P1's one card mills
    /// one, not three, so the drive measures a copy on the largest library it
    /// may mill (P0's four): one copy to P0 leaves it the card it keeps, the
    /// other goes to P1, and the Mastermind's draw wins.
    #[test]
    fn a_nearly_empty_opponent_never_undercounts_what_a_copy_mills() {
        let (state, drive, line) = nearly_empty_opponent(4);
        let drive = drive.expect("the drive mills");
        assert_eq!(drive.state.library_of(P1).len(), 0, "P1 milled out");
        assert_eq!(drive.state.library_of(P0).len(), 1, "P0 kept its card");
        let SearchOutcome::Found(steps) = &line.outcome else {
            panic!("no line");
        };
        assert!(line.drive_start.is_some(), "the line drove");
        assert!(matches!(
            replayed(state, steps),
            WaitingFor::GameOver { winner: Some(P0) }
        ));
    }

    /// CR 702.40a + CR 121.4 + CR 704.5b: P0 holds three cards, so even the
    /// measuring copy on its library empties it. A copy to P0 would leave it
    /// nothing to draw: every copy goes to P1, P0's library stays whole, and
    /// the Mastermind's draw wins.
    #[test]
    fn a_copy_that_empties_every_library_it_may_mill_never_mills_the_seat() {
        let (state, drive, line) = nearly_empty_opponent(3);
        let drive = drive.expect("the drive mills");
        assert_eq!(drive.state.library_of(P1).len(), 0, "P1 milled out");
        assert_eq!(drive.state.library_of(P0).len(), 3, "P0 milled nothing");
        let SearchOutcome::Found(steps) = &line.outcome else {
            panic!("no line");
        };
        assert!(matches!(
            replayed(state, steps),
            WaitingFor::GameOver { winner: Some(P0) }
        ));
    }

    /// Four players with a hundred cards each: the drive empties the three
    /// opponents' libraries within [`drive::MAX_DRIVE_WORK`].
    #[test]
    fn a_four_player_drive_through_hundred_card_libraries_stays_within_its_allowance() {
        let state = breach_table(
            4,
            &["Underworld Breach", "Brain Freeze"],
            &["Lion's Eye Diamond", "Faerie Mastermind"],
            &["Wastes"; 100],
            100,
        );
        let pieces: Vec<String> = BREACH_LED.iter().map(|piece| piece.to_string()).collect();
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&[]),
        );
        search.begin(&state, &HashSet::new());
        let drive = drive::run(
            &mut search,
            &state,
            &Path::default(),
            Aim::Opponents { keep: 1 },
        )
        .expect("the drive mills");
        assert!(search.work <= drive::MAX_DRIVE_WORK, "work {}", search.work);
        for opponent in 1..4 {
            assert_eq!(drive.state.library_of(PlayerId(opponent)).len(), 0);
        }
        assert!(!drive.state.library_of(P0).is_empty());
    }

    /// CR 121.4 + CR 704.5b: two players, Faerie Mastermind ("{3}{U}: Each
    /// player draws a card.") out beside the Diamond, so the drive mills the
    /// opponent out, keeping one card for the seat's own draw. Under Cursed
    /// Totem ("Activated abilities of creatures can't be activated.") the
    /// Mastermind cannot make the opponent draw: the drive still empties the
    /// opponent's library, and the game goes on, so no line is certified.
    /// Reach: without the Totem the line wins.
    #[test]
    fn milling_the_opponents_out_with_a_forced_draw_that_cannot_happen_is_no_win() {
        let pieces: Vec<String> = BREACH_LED.iter().map(|piece| piece.to_string()).collect();
        let table = |board: &[&str]| {
            breach_table(
                2,
                &["Underworld Breach", "Brain Freeze"],
                board,
                &["Wastes"; 30],
                9,
            )
        };
        let open = table(&["Lion's Eye Diamond", "Faerie Mastermind"]);
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&[]),
        );
        assert!(
            matches!(search.run(&open, &HashSet::new()), SearchOutcome::Found(_)),
            "reach: the Mastermind finishes"
        );
        let locked = table(&["Lion's Eye Diamond", "Faerie Mastermind", "Cursed Totem"]);
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&[]),
        );
        search.begin(&locked, &HashSet::new());
        assert_eq!(
            search.drive_aims(&locked, &Path::default()),
            vec![Aim::Opponents { keep: 1 }]
        );
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&[]),
        );
        let outcome = search.run(&locked, &HashSet::new());
        assert!(
            search
                .drives
                .values()
                .flatten()
                .any(|drive| drive.state.library_of(P1).is_empty()),
            "a drive milled P1 out"
        );
        assert!(!matches!(outcome, SearchOutcome::Found(_)));
    }

    /// A drive is kept by what the line may name where it starts: the same
    /// position reached with a card hidden ([`Path::hidden`]) is another
    /// drive, never the one played without it.
    #[test]
    fn a_drive_is_kept_apart_for_each_set_of_cards_the_line_may_name() {
        let finish = [ORACLE.to_string()];
        let state = led_table(&library_with(ORACLE, 10, 20));
        let pieces: Vec<String> = BREACH_LED.iter().map(|piece| piece.to_string()).collect();
        let mut search = Search::new(
            P0,
            &pieces,
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&finish),
        );
        search.begin(&state, &HashSet::new());
        let reach = Reach {
            depth: DEPTHS[0],
            stages_left: STAGES,
            free_declarations: 0,
            stage_board: search.stage_board(&state),
        };
        let walked = state.library_of(P0)[0];
        let hidden = Path {
            hidden: vec![walked],
            ..Path::default()
        };
        assert_ne!(
            DriveKey::of(&state, Aim::Own, &Path::default()),
            DriveKey::of(&state, Aim::Own, &hidden)
        );
        for (drives, hidden) in [(1, Vec::new()), (2, vec![walked])] {
            let mut path = Path {
                hidden,
                ..Path::default()
            };
            search.try_drives(&state, &reach, &mut path);
            assert_eq!(search.drives.len(), drives);
        }
    }

    /// `count` cards from the top of P0's library moved to its graveyard.
    fn mill_top(state: &mut GameState, count: usize) {
        let top: Vec<ObjectId> = state.library_of(P0).iter().copied().take(count).collect();
        for id in top {
            engine::game::zones::move_to_zone(state, id, Zone::Graveyard, &mut Vec::new());
        }
    }

    /// P0 in its first main phase with `hand`, `graveyard` and `board` beside
    /// three Islands, two Mountains and a Swamp, its library the real cards
    /// `library` (top first), P1 thirty Wastes, each deck list registered.
    fn exile_table(
        hand: &[&str],
        graveyard: &[&str],
        board: &[&str],
        library: &[&str],
    ) -> GameState {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        for name in library {
            scenario.add_real_card(P0, name, Zone::Library, db);
        }
        scenario.with_library_top(P1, &["Wastes"; 30]);
        for name in hand {
            scenario.add_real_card(P0, name, Zone::Hand, db);
        }
        for name in graveyard {
            scenario.add_real_card(P0, name, Zone::Graveyard, db);
        }
        for name in [
            "Island", "Island", "Island", "Mountain", "Mountain", "Swamp",
        ]
        .iter()
        .chain(board)
        {
            scenario.add_real_card(P0, name, Zone::Battlefield, db);
        }
        let mut runner = scenario.build();
        let state = runner.state_mut();
        state.active_player = P0;
        state.priority_player = P0;
        state.loop_detection = LoopDetectionMode::Interactive;
        state.all_card_names = db.card_names();
        state.card_db = Some(crate::test_support::shared_integration_card_db_handle());
        crate::test_support::register_deck_lists(state, Some(db));
        runner.state().clone()
    }

    /// `state` played on from casting `card` to its first exile cost prompt.
    fn at_exile_prompt(state: &GameState, card: ObjectId) -> GameState {
        fn answered(state: &GameState, depth: usize) -> Option<GameState> {
            if matches!(
                state.waiting_for,
                WaitingFor::PayCost {
                    kind: PayCostKind::ExileFromZone { .. },
                    ..
                }
            ) {
                return Some(state.clone());
            }
            if depth == 0 || matches!(state.waiting_for, WaitingFor::Priority { .. }) {
                return None;
            }
            AiDecisionContract::issue(state, P0)
                .candidates
                .into_iter()
                .filter(|candidate| !matches!(candidate.action, GameAction::CancelCast))
                .find_map(|candidate| {
                    let mut next = state.clone();
                    apply_as_current_for_simulation(&mut next, candidate.action).ok()?;
                    answered(&next, depth - 1)
                })
        }
        AiDecisionContract::issue(state, P0)
            .candidates
            .into_iter()
            .filter(|candidate| {
                matches!(&candidate.action, GameAction::CastSpell { object_id, .. } if *object_id == card)
            })
            .find_map(|candidate| {
                let mut next = state.clone();
                apply_as_current_for_simulation(&mut next, candidate.action).ok()?;
                answered(&next, 6)
            })
            .expect("reach: an exile cost prompt")
    }

    /// The answers the search keeps at `prompt` for a search from `root`.
    fn kept_answers(root: &GameState, prompt: &GameState) -> Vec<GameAction> {
        let mut search = Search::new(
            P0,
            &[],
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&[]),
        );
        search.begin(root, &HashSet::new());
        let reach = Reach {
            depth: DEPTHS[0],
            stages_left: STAGES,
            free_declarations: 0,
            stage_board: search.stage_board(prompt),
        };
        search
            .options(prompt, &Path::default(), &reach, None)
            .actions
    }

    fn selects(actions: &[GameAction], card: ObjectId) -> bool {
        actions.iter().any(
            |action| matches!(action, GameAction::SelectCards { cards } if cards.contains(&card)),
        )
    }

    fn offered(state: &GameState) -> Vec<GameAction> {
        AiDecisionContract::issue(state, P0)
            .candidates
            .into_iter()
            .map(|candidate| candidate.action)
            .collect()
    }

    /// CR 401.2 + CR 601.2h: Stitched Drake ("As an additional cost to cast
    /// this spell, exile a creature card from your graveyard.") with Grizzly
    /// Bears milled unseen, the one card in the graveyard. Whether the Bears
    /// can pay rests on what the card is, so the line never exiles it, though
    /// the engine offers it and it is every card the cost may take.
    #[test]
    fn a_filtered_graveyard_exile_cost_never_takes_a_card_milled_unseen() {
        let root = exile_table(&["Stitched Drake"], &[], &[], &["Grizzly Bears", "Wastes"]);
        let bears = object_named(&root, "Grizzly Bears");
        let drake = object_named(&root, "Stitched Drake");
        let mut milled = root.clone();
        mill_top(&mut milled, 1);
        let prompt = at_exile_prompt(&milled, drake);
        let WaitingFor::PayCost { choices, .. } = &prompt.waiting_for else {
            unreachable!();
        };
        assert_eq!(
            choices.as_slice(),
            &[bears],
            "reach: the Bears are the graveyard"
        );
        assert!(
            selects(&offered(&prompt), bears),
            "reach: the engine offers it"
        );
        assert!(!is_unfiltered_graveyard_fodder_prompt(&prompt, P0));
        assert!(!selects(&kept_answers(&root, &prompt), bears));
    }

    /// CR 401.2 + CR 702.74a: Fury's evoke cost ("Exile a red card from your
    /// hand.") with Lightning Bolt drawn unseen: which cards pay it rests on
    /// what they are, so the line never exiles the Bolt.
    #[test]
    fn a_hand_exile_cost_never_takes_a_card_drawn_unseen() {
        let root = exile_table(&["Fury"], &[], &[], &["Lightning Bolt", "Wastes"]);
        let bolt = object_named(&root, "Lightning Bolt");
        let fury = object_named(&root, "Fury");
        let mut drawn = root.clone();
        engine::game::zones::move_to_zone(&mut drawn, bolt, Zone::Hand, &mut Vec::new());
        let prompt = at_exile_prompt(&drawn, fury);
        assert!(matches!(
            prompt.waiting_for,
            WaitingFor::PayCost {
                kind: PayCostKind::ExileFromZone {
                    zone: ExileCostSourceZone::Hand
                },
                ..
            }
        ));
        assert!(
            selects(&offered(&prompt), bolt),
            "reach: the engine offers it"
        );
        assert!(!is_unfiltered_graveyard_fodder_prompt(&prompt, P0));
        assert!(!selects(&kept_answers(&root, &prompt), bolt));
    }

    /// CR 702.138a: Underworld Breach's escape ("exile three other cards from
    /// your graveyard") takes any other graveyard card alike, so three cards
    /// milled unseen pay it for Dark Ritual cast from the graveyard.
    #[test]
    fn an_unfiltered_escape_cost_takes_cards_milled_unseen() {
        let root = exile_table(
            &[],
            &["Dark Ritual"],
            &["Underworld Breach"],
            &["Wastes", "Wastes", "Wastes", "Wastes"],
        );
        let ritual = object_named(&root, "Dark Ritual");
        let mut milled = root.clone();
        mill_top(&mut milled, 3);
        let wastes = milled.graveyard_of(P0)[1];
        let prompt = at_exile_prompt(&milled, ritual);
        assert!(is_unfiltered_graveyard_fodder_prompt(&prompt, P0));
        assert!(selects(&kept_answers(&root, &prompt), wastes));
    }

    /// The cards `player` is told to exile at `state` by a line whose steps are
    /// `steps`, sorted.
    fn told_to_exile(steps: &[LineStep], state: &GameState) -> Option<Vec<ObjectId>> {
        match PlannedLine::new(steps.to_vec()).step_for(state, P0)? {
            GameAction::SelectCards { cards } => Some(sorted(&cards)),
            other => panic!("an exile cost is paid with cards, not {other:?}"),
        }
    }

    /// CR 401.2 + CR 702.138a: a line that mills and then escapes was planned
    /// over an order of the library the seat only imagined, so the graveyard
    /// holds other cards when the escape is paid. The seat exiles cards that are
    /// there, the planned ones first, never one the line still names, and gives
    /// the line up when too few are left.
    #[test]
    fn an_escape_in_a_line_exiles_from_the_graveyard_the_game_has() {
        let imagined = exile_table(
            &[],
            &["Dark Ritual"],
            &["Underworld Breach"],
            &[
                "Shock",
                "Lightning Bolt",
                "Opt",
                "Grizzly Bears",
                "Brain Freeze",
                "Doom Blade",
            ],
        );
        let named = |name: &str| object_named(&imagined, name);
        let ritual = named("Dark Ritual");
        // The library in the order `top` first, its top `top.len()` cards milled,
        // and Dark Ritual escaping.
        let escaping = |top: &[&str]| {
            let mut state = imagined.clone();
            let top: Vec<ObjectId> = top.iter().map(|name| named(name)).collect();
            let rest = state
                .library_of(P0)
                .iter()
                .copied()
                .filter(|id| !top.contains(id));
            let order = top.iter().copied().chain(rest).collect();
            *state.library_of_mut(P0) = order;
            mill_top(&mut state, top.len());
            at_exile_prompt(&state, ritual)
        };

        let planned = escaping(&["Shock", "Lightning Bolt", "Opt"]);
        let paid = GameAction::SelectCards {
            cards: ["Shock", "Lightning Bolt", "Opt"].map(named).to_vec(),
        };
        let freeze = GameAction::CastSpell {
            object_id: named("Brain Freeze"),
            card_id: imagined.objects[&named("Brain Freeze")].card_id,
            targets: Vec::new(),
            payment_mode: engine::types::game_state::CastPaymentMode::Auto,
        };
        let steps = [
            LineStep::at(&planned, P0, &paid),
            LineStep::at(&planned, P0, &freeze),
        ];
        assert!(steps[0].fodder, "reach: any other card pays");
        assert_eq!(
            told_to_exile(&steps, &planned),
            Some(sorted(&["Shock", "Lightning Bolt", "Opt"].map(named)))
        );

        let game = escaping(&["Brain Freeze", "Grizzly Bears", "Shock", "Doom Blade"]);
        let exiled = told_to_exile(&steps, &game).expect("three cards the line can spare");
        assert_eq!(
            exiled,
            sorted(&["Shock", "Grizzly Bears", "Doom Blade"].map(named))
        );
        let mut played = game.clone();
        apply_as_current_for_simulation(&mut played, GameAction::SelectCards { cards: exiled })
            .expect("the cost is paid");

        let short = escaping(&["Brain Freeze", "Grizzly Bears", "Shock"]);
        assert_eq!(told_to_exile(&steps, &short), None);
    }

    /// CR 401.2: a line that names a card out of the library its seat imagined
    /// is given up in a game that holds another card there.
    #[test]
    fn a_line_is_given_up_where_a_card_it_names_is_another() {
        let planned = exile_table(&["Lightning Bolt"], &[], &[], &["Dark Ritual"]);
        let bolt = object_named(&planned, "Lightning Bolt");
        let cast = offered(&planned)
            .into_iter()
            .find(
                |action| matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == bolt),
            )
            .expect("reach: the Bolt can be cast");
        let step = LineStep::at(&planned, P0, &cast);
        let taken = |state: &GameState| PlannedLine::new(vec![step.clone()]).step_for(state, P0);
        assert_eq!(taken(&planned), Some(cast.clone()));

        let mut game = planned.clone();
        let mut ritual = planned.objects[&object_named(&planned, "Dark Ritual")].clone();
        ritual.id = bolt;
        ritual.zone = Zone::Hand;
        game.objects.insert(bolt, ritual);
        assert_eq!(taken(&game), None);
    }

    /// The Lion's Eye Diamond table over `library`, with `copies` (an extra
    /// Brain Freeze and an extra Thassa's Oracle) on top or at the bottom of
    /// twenty Wastes.
    fn spare_copies_table(on_top: bool) -> GameState {
        let copies = ["Brain Freeze", ORACLE, ORACLE];
        let mut library = vec!["Wastes"; 20];
        if on_top {
            library.splice(0..0, copies);
        } else {
            library.extend(copies);
        }
        led_table(&library)
    }

    /// CR 401.2 + CR 702.138a: an extra Brain Freeze and an extra Oracle,
    /// milled first or still at the bottom of the library: the escape fodder
    /// the seat can count on is the same, since a card it could not see may be
    /// either in any order. So are the drive's copy plan and the line found.
    #[test]
    fn the_fodder_the_seat_counts_on_does_not_rest_on_its_library_order() {
        let finish = [ORACLE.to_string()];
        let pieces: Vec<String> = BREACH_LED.iter().map(|piece| piece.to_string()).collect();
        let worst = |on_top: bool| {
            let root = spare_copies_table(on_top);
            let mut milled = root.clone();
            mill_top(&mut milled, 4);
            let mut search = Search::new(
                P0,
                &pieces,
                Deadline::none(),
                MAX_WORK,
                FinishRule::Reserved(&finish),
            );
            search.begin(&root, &HashSet::new());
            let path = Path::default();
            (
                drive::worst_case_fodder(&search, &milled, None, &path),
                drive::fodder(&search, &milled, None, &path).len(),
            )
        };
        let (top, top_fodder) = worst(true);
        let (bottom, bottom_fodder) = worst(false);
        assert_eq!(
            (top_fodder, bottom_fodder),
            (1, 4),
            "reach: the orders differ"
        );
        // Four cards milled unseen, three unseen copies reserved.
        assert_eq!((top, bottom), (1, 1));

        let drove = |on_top: bool| {
            let state = spare_copies_table(on_top);
            let mut search = Search::new(
                P0,
                &pieces,
                Deadline::none(),
                MAX_WORK,
                FinishRule::Reserved(&finish),
            );
            search.begin(&state, &HashSet::new());
            let drive = drive::run(&mut search, &state, &Path::default(), Aim::Own)
                .expect("reach: the drive mills");
            (drive.steps.len(), drive.state.library_of(P0).len())
        };
        assert_eq!(drove(true), drove(false));

        let found = |on_top: bool| {
            let search = drive_search(
                &spare_copies_table(on_top),
                &BREACH_LED,
                FinishRule::Reserved(&finish),
            );
            match search.outcome {
                SearchOutcome::Found(steps) => Some((steps.len(), search.drive_start)),
                _ => None,
            }
        };
        let top = found(true);
        assert!(top.is_some(), "reach: the line wins");
        assert_eq!(top, found(false));
    }

    /// CR 701.23a + CR 104.2b: Demonic Tutor finds Thassa's Oracle wherever
    /// it is in the library (searching looks at every card), Demonic
    /// Consultation then exiles the library, and the Oracle wins. The line is
    /// the same with the Oracle on top and at the bottom.
    #[test]
    fn a_tutored_card_is_found_in_any_library_order() {
        let pieces = [ORACLE, "Demonic Consultation", "Demonic Tutor"];
        let line = |at: usize| {
            let state = tutor_table(at, false);
            let oracle = object_named(&state, ORACLE);
            let (outcome, _) = search(&state, &pieces);
            let SearchOutcome::Found(steps) = outcome else {
                panic!("Oracle at {at}: no line");
            };
            assert!(
                steps.iter().any(|step| matches!(
                    step.action(),
                    GameAction::SelectCards { cards } if cards == &vec![oracle]
                )),
                "the Tutor found the Oracle"
            );
            assert!(matches!(
                replayed(state, &steps),
                WaitingFor::GameOver { winner: Some(P0) }
            ));
            steps
                .iter()
                .map(|step| std::mem::discriminant(step.action()))
                .collect::<Vec<_>>()
        };
        assert_eq!(line(0), line(10));
    }

    /// CR 701.23a + CR 406.3: a card of the seat's exiled face down may be
    /// the one Thassa's Oracle the deck list holds, so the Oracle is no card
    /// surely in the library, and Demonic Tutor never picks it.
    #[test]
    fn a_search_never_picks_a_card_not_surely_in_the_library() {
        let state = tutor_table(5, true);
        let (outcome, _) = search(&state, &[ORACLE, "Demonic Consultation", "Demonic Tutor"]);
        assert!(!matches!(outcome, SearchOutcome::Found(_)));
    }

    /// Demonic Tutor and Demonic Consultation in hand beside three Islands and
    /// three Swamps, Thassa's Oracle at `at` among ten Wastes in the library,
    /// and, when `face_down`, one more Wastes exiled face down.
    fn tutor_table(at: usize, face_down: bool) -> GameState {
        let mut library = library_with(ORACLE, at, 10);
        if face_down {
            library.push("Wastes");
        }
        let mut state = pact_table(
            &["Demonic Tutor", "Demonic Consultation"],
            &["Swamp"],
            &[],
            &library,
            true,
        );
        if face_down {
            let last = *state.library_of(P0).last().expect("a library");
            engine::game::zones::move_to_zone(&mut state, last, Zone::Exile, &mut Vec::new());
            state
                .objects
                .get_mut(&last)
                .expect("the exiled card")
                .face_down = true;
        }
        state
    }

    /// CR 104.2b + CR 121.4: three forced-draw finishers that sort ahead of
    /// Thassa's Oracle in the deck list, unseen in the library beside it,
    /// leave the Oracle a finisher, and the line that mills the seat's own
    /// library into it is still found. Each of the four may be among the
    /// first cards milled, so none of those counts as escape fodder for sure
    /// ([`drive::worst_case_fodder`]): three cards already in the graveyard
    /// pay the first escape.
    #[test]
    fn forced_draw_finishers_never_crowd_out_the_oracle() {
        let finish = [ORACLE.to_string()];
        let mut library = vec!["Day's Undoing", "Echo of Eons", "Faerie Mastermind"];
        library.extend(library_with(ORACLE, 10, 20));
        let state = exile_table(
            &["Underworld Breach", "Brain Freeze"],
            &["Wastes"; 3],
            &["Lion's Eye Diamond"],
            &library,
        );
        let mut search = Search::new(
            P0,
            &[],
            Deadline::none(),
            MAX_WORK,
            FinishRule::Reserved(&finish),
        );
        search.begin(&state, &HashSet::new());
        assert!(search.is_finisher(ORACLE));
        assert_eq!(search.drive_aims(&state, &Path::default()), vec![Aim::Own]);
        let line = drive_search(&state, &BREACH_LED, FinishRule::Reserved(&finish));
        assert!(matches!(line.outcome, SearchOutcome::Found(_)));
    }

    /// CR 601.3 + CR 601.2a: an exiled card is the seat's to use only while a
    /// permission lets it cast the card from exile. Brain Freeze pitched to an
    /// alternative cost is gone; Misthollow Griffin ("You may cast this card
    /// from exile") is not, and a graveyard card stays its owner's.
    #[test]
    fn an_exiled_card_is_the_seats_only_while_it_may_cast_it_from_there() {
        let (state, ids) = table(
            &[
                ("Brain Freeze", Zone::Exile),
                ("Misthollow Griffin", Zone::Exile),
                ("Brain Freeze", Zone::Graveyard),
            ],
            [20; 4],
        );
        let object = |index: usize| &state.objects[&ids[index]];
        assert!(!mine(&state, object(0), P0), "a pitched card is no piece");
        assert!(mine(&state, object(1), P0), "a card castable from exile is");
        assert!(
            mine(&state, object(2), P0),
            "a graveyard card is its owner's"
        );
        assert!(
            !mine(&state, object(1), P1),
            "another seat's exiled card is not"
        );
    }

    /// CR 107.4 + CR 601.2h: mana pays a symbol only where its type does;
    /// generic mana, a two-generic hybrid, `{X}` and snow take any type.
    #[test]
    fn mana_pays_a_cost_where_its_type_pays_a_symbol() {
        let cost = |shards: Vec<ManaCostShard>, generic: u32| ManaCost::Cost { shards, generic };
        let black = cost(vec![ManaCostShard::Black], 0);
        assert!(cost_takes(&black, ManaType::Black));
        assert!(!cost_takes(&black, ManaType::Red));
        assert!(!cost_takes(&black, ManaType::Colorless));
        assert!(cost_takes(
            &cost(vec![ManaCostShard::Black], 1),
            ManaType::Red
        ));
        let hybrid = cost(vec![ManaCostShard::BlackRed], 0);
        assert!(cost_takes(&hybrid, ManaType::Red));
        assert!(!cost_takes(&hybrid, ManaType::Green));
        assert!(cost_takes(
            &cost(vec![ManaCostShard::TwoBlack], 0),
            ManaType::Green
        ));
        assert!(cost_takes(
            &cost(vec![ManaCostShard::PhyrexianBlack], 0),
            ManaType::Black
        ));
        assert!(!cost_takes(
            &cost(vec![ManaCostShard::PhyrexianBlack], 0),
            ManaType::Blue
        ));
        let colorless = cost(vec![ManaCostShard::Colorless], 0);
        assert!(cost_takes(&colorless, ManaType::Colorless));
        assert!(!cost_takes(&colorless, ManaType::Black));
        assert!(!cost_takes(&ManaCost::NoCost, ManaType::Black));
    }

    /// Dark Ritual announced with a Mountain, a Swamp and Lotus Petal to pay
    /// with: at its mana payment the Mountain's red pays none of `{B}`, and the
    /// search does not try it; the Swamp, and Lotus Petal (whose colour is
    /// chosen as it resolves), may pay.
    #[test]
    fn a_mana_ability_whose_mana_the_spell_cannot_use_is_not_tried() {
        let (mut state, ids) = table(
            &[
                ("Dark Ritual", Zone::Hand),
                ("Mountain", Zone::Battlefield),
                ("Swamp", Zone::Battlefield),
                ("Lotus Petal", Zone::Battlefield),
            ],
            [20; 4],
        );
        let ritual = ids[0];
        let card_id = state.objects[&ritual].card_id;
        act(
            &mut state,
            GameAction::CastSpell {
                object_id: ritual,
                card_id,
                targets: Vec::new(),
                payment_mode: engine::types::game_state::CastPaymentMode::Manual,
            },
        );
        assert!(
            matches!(state.waiting_for, WaitingFor::ManaPayment { .. }),
            "reach: Dark Ritual's mana payment, not {:?}",
            state.waiting_for
        );
        let owed = spell_mana_still_owed(&state, P0).expect("Dark Ritual owes {B}");
        let source_of = |action: &GameAction| match action {
            GameAction::TapLandForMana { selection }
            | GameAction::ActivateManaSource { selection } => Some(selection.source.object_id),
            GameAction::ActivateAbility { source_id, .. } => Some(*source_id),
            _ => None,
        };
        let pruned = |source: ObjectId| {
            engine::ai_support::candidate_actions(&state)
                .into_iter()
                .filter(|candidate| source_of(&candidate.action) == Some(source))
                .map(|candidate| pays_none_of(&state, &owed, &candidate.action))
                .collect::<Vec<_>>()
        };
        assert_eq!(pruned(ids[1]), vec![true], "the Mountain's red is no use");
        assert_eq!(pruned(ids[2]), vec![false], "the Swamp's black pays");
        assert!(
            pruned(ids[3]).iter().all(|pruned| !pruned),
            "Lotus Petal's colour is open"
        );
        // Not at another seat's payment.
        assert!(spell_mana_still_owed(&state, P1).is_none());
    }
}
