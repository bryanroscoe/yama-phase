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
//! ## What it does not do
//!
//! - The search never passes priority on an empty stack, so a combo whose win is
//!   an attack (a token loop) is not found here.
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

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::mem::{discriminant, Discriminant};
use std::rc::Rc;

use engine::ai_support::AiDecisionContract;
use engine::analysis::decision_template::ShortcutDecisionSchema;
use engine::analysis::loop_check::{LoopCertificate, ShortcutResponse};
use engine::analysis::{DecisionTemplate, IterationCount, ResourceAxis, WinKind};
use engine::game::engine::apply_as_current_for_simulation;
use engine::game::game_object::GameObject;
use engine::game::mana_sources::activatable_mana_actions_for_player;
use engine::types::ability::{AbilityCost, TargetRef};
use engine::types::actions::GameAction;
use engine::types::game_state::{GameState, LoopDetectionMode, ManaChoice, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaColor, ManaCost, ManaType};
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;
use engine::util::Deadline;

use crate::config::AiConfig;
use crate::session::AiSession;

use super::catalog::CatalogCombo;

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

/// Answers in a row at one prompt, inside one resolution, that cost the search
/// no depth once the first has been given: a process that asks the same thing
/// once per card (Tainted Pact's "you may put that card into your hand") is one
/// choice made many times. Each answer still costs work.
const FREE_REPEATS: usize = 128;

/// The share of a search's work it may spend, beside that work, playing a
/// prompt's card selections ahead to order them (one part in this many). Those
/// plays only order answers the search tries anyway, so they are billed apart
/// and never take work from the lines it explores: the search explores as much
/// as it would without them, and spends at most this share more in all.
const PROBE_SHARE: usize = 8;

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
}

impl LineStep {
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
                .and_then(|last| self.steps.get(last))
                .map(|step| step.action.clone());
        }
        let step = self.steps.get(self.next)?;
        if step.at != Fingerprint::of(state, player) {
            return None;
        }
        self.next += 1;
        self.issued_at = Some(state.state_revision);
        self.reasks = 0;
        Some(step.action.clone())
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
        !self.dropped && self.turn == at.turn && self.phase == at.phase && self.means == at.means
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
    // The search plays the real hidden zones, as every shipped preset's search
    // does; a preset that samples them instead is left to the ordinary paths.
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
    let outcome = find_winning_line(state, ai_player, &pieces, deadline);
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
        },
    );
    let SearchOutcome::Found(steps) = outcome else {
        return None;
    };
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
/// battlefield while the seat controls it; anywhere else but the library and
/// the stack, while the seat owns it.
pub(crate) fn usable(state: &GameState, ai_player: PlayerId, name: &str) -> bool {
    state.objects.values().any(|object| {
        object.name.eq_ignore_ascii_case(name)
            && match object.zone {
                Zone::Library | Zone::Stack => false,
                Zone::Battlefield => object.controller == ai_player,
                _ => object.owner == ai_player,
            }
    })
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
    // On the battlefield a card is the seat's to use while the seat controls it;
    // anywhere else, while the seat owns it.
    let mine = |object: &GameObject| match object.zone {
        Zone::Library | Zone::Stack => false,
        Zone::Battlefield => object.controller == ai_player,
        _ => object.owner == ai_player,
    };
    let usable = |name: &str| usable(state, ai_player, name);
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
            mine(object)
                && pieces
                    .iter()
                    .any(|piece| piece.eq_ignore_ascii_case(&object.name))
        })
        .map(|object| (object.name.to_lowercase(), object.zone))
        .collect();
    located.sort_unstable();
    located.dedup();
    let mut hasher = DefaultHasher::new();
    located.hash(&mut hasher);
    Some((pieces, hasher.finish()))
}

/// Search for a line that wins the game for `ai_player` from `state`, trying at
/// priority only the cards named in `pieces`. Every step of the returned line
/// was applied by the reducer, and the last one ended the game with `ai_player`
/// the winner.
pub(crate) fn find_winning_line(
    state: &GameState,
    ai_player: PlayerId,
    pieces: &[String],
    deadline: Deadline,
) -> SearchOutcome {
    search_line(state, ai_player, pieces, deadline, MAX_WORK).0
}

/// [`find_winning_line`] within `max_work`, and whether any line it tried took
/// an unbounded resource: a search that found no win but did hold one is a
/// combo with nothing to spend what it makes.
pub(crate) fn search_line(
    state: &GameState,
    ai_player: PlayerId,
    pieces: &[String],
    deadline: Deadline,
    max_work: usize,
) -> (SearchOutcome, bool) {
    let mut search = Search::new(ai_player, pieces, deadline, max_work);
    let outcome = search.run(state);
    (outcome, search.held_resource)
}

impl<'a> Search<'a> {
    fn new(player: PlayerId, pieces: &'a [String], deadline: Deadline, max_work: usize) -> Self {
        Search {
            player,
            pieces,
            work: 0,
            max_work,
            deadline,
            seen: HashMap::new(),
            stage_depth: 0,
            cut_short: false,
            held_resource: false,
            probe_takes: HashMap::new(),
            stage_baseline: None,
            ledger: Ledger::default(),
            probe_work: 0,
            probing: false,
            #[cfg(test)]
            take_stats: TakeStats::default(),
            #[cfg(test)]
            probes_off: false,
        }
    }

    /// The iterative-deepening passes of a search from `state`.
    fn run(&mut self, state: &GameState) -> SearchOutcome {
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
                repeat: None,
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
struct Offer<'a> {
    certificate: &'a LoopCertificate,
    schema: &'a ShortcutDecisionSchema,
    declaration: Option<&'a DecisionTemplate>,
}

/// CR 732.2a: the shortcut offer the game is waiting on `player` to answer as
/// its proposer, if that is what it is waiting on. The one place this module
/// reads an offer: it mints none, and what it declares against one goes through
/// the reducer like any other declaration.
fn own_offer(state: &GameState, player: PlayerId) -> Option<Offer<'_>> {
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

/// A shortcut declaration the seat can make at one of its offers.
struct Declaration {
    action: GameAction,
    /// The kinds of unbounded resource it takes; none for a win or a repeat.
    kinds: Vec<Discriminant<ResourceAxis>>,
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
struct Path {
    steps: Vec<LineStep>,
    /// The kinds of unbounded resource already taken on this line. A second
    /// offer of a kind the line already holds is declined: it has the mana, and
    /// more of it finds nothing new.
    taken: Vec<Discriminant<ResourceAxis>>,
    /// The answer the line gave at each prompt it answered, by the position's
    /// [`lap_key`], latest last. A lap ends where it began, so the next lap
    /// meets the same positions, and the answers that closed the last lap are
    /// tried first ([`AnswerRank::Replay`]). Rewound with the steps.
    answers: Vec<(u64, GameAction)>,
    /// Cards the line took into its hand from a process that walks its hidden
    /// library (Tainted Pact), each with its footprint then: which card that is
    /// rests on the library's order (CR 401.2), so the line may not use it in
    /// any way, named or not (a cost that discards the only land in hand).
    unseen: Vec<(ObjectId, Footprint)>,
}

/// How far a [`Path`] reached, to rewind it to.
#[derive(Clone, Copy)]
struct Mark {
    steps: usize,
    taken: usize,
    answers: usize,
    unseen: usize,
}

impl Path {
    fn mark(&self) -> Mark {
        Mark {
            steps: self.steps.len(),
            taken: self.taken.len(),
            answers: self.answers.len(),
            unseen: self.unseen.len(),
        }
    }

    fn rewind(&mut self, mark: Mark) {
        self.steps.truncate(mark.steps);
        self.taken.truncate(mark.taken);
        self.answers.truncate(mark.answers);
        self.unseen.truncate(mark.unseen);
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

/// What a line could do to a card in its hand, as far as using it shows: where
/// it is, whether it is tapped, face down or controlled by another player, and
/// whether it has been revealed. A card taken from hidden order whose footprint
/// changes has been used.
#[derive(Clone, PartialEq, Eq)]
struct Footprint {
    zone: Option<Zone>,
    tapped: bool,
    face_down: bool,
    controller: Option<PlayerId>,
    revealed: bool,
}

impl Footprint {
    fn of(state: &GameState, id: ObjectId) -> Self {
        let object = state.objects.get(&id);
        Footprint {
            zone: object.map(|object| object.zone),
            tapped: object.is_some_and(|object| object.tapped),
            face_down: object.is_some_and(|object| object.face_down),
            controller: object.map(|object| object.controller),
            revealed: state.revealed_cards.contains(&id)
                || state.public_revealed_cards.contains(&id),
        }
    }
}

/// A seat prompt, as far as telling one answered again inside the same
/// resolution goes: its kind and the stack it waits over.
#[derive(Clone, PartialEq, Eq)]
struct PromptSite {
    prompt: &'static str,
    stack: usize,
    top: Option<ObjectId>,
}

impl PromptSite {
    fn of(state: &GameState) -> Self {
        PromptSite {
            prompt: state.waiting_for.variant_name(),
            stack: state.stack.len(),
            top: state.stack.last().map(|entry| entry.id),
        }
    }
}

/// The answer the step before gave at the same prompt site, and how many times
/// in a row it has been given there.
#[derive(Clone)]
struct Repeat {
    site: PromptSite,
    answer: GameAction,
    run: usize,
}

/// Where a branch of the search stands: what it may still spend, and what the
/// steps before it leave it to repeat.
#[derive(Clone)]
struct Reach {
    /// Choices left in this stage.
    depth: usize,
    stages_left: usize,
    /// Shortcut declarations taken in a row just before this position.
    free_declarations: usize,
    /// The seat's permanents when the stage began, by name.
    stage_board: Rc<Vec<String>>,
    /// The prompt answered just before this position, when nothing but that
    /// resolution came between.
    repeat: Option<Repeat>,
}

/// How early the search tries an answer: earlier variants first, and within
/// one variant the lower key first, then the order the engine issued them in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AnswerRank {
    /// What the line answered the last time it stood at this position, or just
    /// answered at the same prompt in the same resolution: the next lap of a
    /// loop played as the last one was.
    Replay,
    /// At priority, a cast or activation that returns a permanent the stage
    /// began with: a lap ends where it began. (At a prompt, an answer that
    /// leaves its card castable again only breaks ties within its rank.)
    Restore,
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
    /// Answers given without depth as repeats at one prompt.
    free_repeats: usize,
    /// Positions where an answer the line gave on its last lap was tried first.
    replays: usize,
}

struct Search<'a> {
    player: PlayerId,
    pieces: &'a [String],
    work: usize,
    /// The work this search may spend.
    max_work: usize,
    deadline: Deadline,
    /// Priority positions already searched, with the most depth each was
    /// searched to.
    seen: HashMap<u64, usize>,
    /// The depth a new stage starts with.
    stage_depth: usize,
    /// Whether this pass stopped at its depth limit with choices still open.
    cut_short: bool,
    /// Whether any line tried took an unbounded resource.
    held_resource: bool,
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
    /// Whether applies are billed to `probe_work` now.
    probing: bool,
    #[cfg(test)]
    take_stats: TakeStats,
    /// Test-only: never play selections ahead, as the search did before it
    /// ranked them by what they leave castable.
    #[cfg(test)]
    probes_off: bool,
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
    fn spent(&self) -> bool {
        self.work >= self.max_work || self.deadline.expired()
    }

    fn apply(&mut self, state: &mut GameState, action: GameAction) -> bool {
        let mut cost = 1 + state.battlefield.len() / PERMANENTS_PER_WORK;
        if let GameAction::DeclareShortcut {
            count: IterationCount::Fixed(count),
            ..
        } = &action
        {
            cost += (count / REPETITIONS_PER_WORK) as usize;
            #[cfg(test)]
            {
                let key = (position_key(state), *count);
                // A take played again, by a probe or a declaration, at a
                // position and count the probe already played.
                if self.take_stats.probed.contains(&key) {
                    self.take_stats.replayed += 1;
                } else if self.take_stats.probing {
                    self.take_stats.probed.insert(key);
                }
            }
        }
        if self.probing {
            self.probe_work += cost;
        } else {
            self.work += cost;
        }
        *self
            .ledger
            .work
            .entry(if self.probing {
                "probe"
            } else {
                state.waiting_for.variant_name()
            })
            .or_default() += cost;
        apply_as_current_for_simulation(state, action).is_ok()
    }

    fn is_piece(&self, state: &GameState, id: ObjectId) -> bool {
        state.objects.get(&id).is_some_and(|object| {
            self.pieces
                .iter()
                .any(|piece| piece.eq_ignore_ascii_case(&object.name))
        })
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
        path.steps.push(LineStep {
            action: action.clone(),
            at: Fingerprint::of(state, self.player),
        });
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
        (count > 0).then(|| Declaration {
            action: GameAction::DeclareShortcut {
                count: IterationCount::Fixed(count),
                template,
            },
            kinds,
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
        let mut probe = state.clone();
        let declare = GameAction::DeclareShortcut {
            count: IterationCount::Fixed(laps),
            template: template.clone(),
        };
        #[cfg(test)]
        {
            self.take_stats.probing = true;
        }
        let declared = self.apply(&mut probe, declare);
        #[cfg(test)]
        {
            self.take_stats.probing = false;
        }
        // The engine refuses a declaration by handing priority back (the apply
        // still succeeds), so what follows the apply is read, not assumed.
        if !declared
            || !matches!(
                probe.waiting_for,
                WaitingFor::RespondToShortcut { .. } | WaitingFor::GameOver { .. }
            )
        {
            return None;
        }
        while let WaitingFor::RespondToShortcut { player, .. } = &probe.waiting_for {
            if *player == self.player || self.spent() {
                return None;
            }
            let accept = GameAction::RespondToShortcut {
                response: ShortcutResponse::Accept,
            };
            if !self.apply(&mut probe, accept) {
                return None;
            }
        }
        // A take that ends the game eliminates no one the line goes on from; it
        // is kept like any other, so its declaration doesn't play it again.
        let eliminates = !matches!(probe.waiting_for, WaitingFor::GameOver { .. })
            && self.opponents_alive(&probe) < alive;
        self.probe_takes.insert(laps, Box::new(probe));
        Some(eliminates)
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
        let mut awaited: Option<(Vec<Discriminant<ResourceAxis>>, u64)> = None;
        // The declaration `settle` stops at for the search to weigh.
        let mut held_offer: Option<Box<Declaration>> = None;
        loop {
            // CR 104.2: only a game the seat won certifies a line. Read before the
            // budget, so the apply that won the game is not thrown away.
            // CR 401.2: a line that used a card taken from hidden order, by any
            // action or cost, rests on that order: it is no line.
            if !untouched(&state, &path.unseen) {
                return Settled::Dead;
            }
            if let WaitingFor::GameOver { winner } = &state.waiting_for {
                return if *winner == Some(self.player) {
                    Settled::Won
                } else {
                    Settled::Dead
                };
            }
            if self.spent() {
                return Settled::Dead;
            }
            let action = match &state.waiting_for {
                _ if own_offer(&state, self.player).is_some() => {
                    self.ledger.offers += 1;
                    let offer = self.declaration(&state, path);
                    if offer.as_ref().is_some_and(|offer| !offer.by_rule) {
                        // To repeat or not is the seat's choice.
                        held_offer = offer.map(Box::new);
                        break;
                    }
                    if let Some(Declaration {
                        action: declare,
                        kinds,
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
                                if let Some((earlier, _)) = awaited.take() {
                                    path.taken.extend(earlier);
                                    self.held_resource = true;
                                    new_stage = true;
                                }
                                let mut declined = state.clone();
                                if self.apply(&mut declined, GameAction::DeclineShortcut) {
                                    awaited = Some((kinds, position_key(&declined)));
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
        if let Some((kinds, refused)) = awaited {
            if position_key(&state) != refused {
                path.taken.extend(kinds);
                self.held_resource = true;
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
        let holds_resource = !path.taken.is_empty();
        let at_priority = matches!(state.waiting_for, WaitingFor::Priority { .. });
        let mut actions: Vec<GameAction> = AiDecisionContract::issue(state, self.player)
            .candidates
            .into_iter()
            .map(|candidate| candidate.action)
            .collect();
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
        let me = self.player;
        let opponent = |player: &PlayerId| {
            *player != me
                && state
                    .players
                    .iter()
                    .any(|seat| seat.id == *player && !seat.is_eliminated)
        };
        // CR 201.4: at an open card-name prompt the line's own names come first,
        // in their order (a name the seat owns no card of, the combo's cards
        // still in the library, the best library card); the decision contract
        // admits any name in the Oracle card reference. The reducer decides
        // which one wins.
        // CR 401.2: at a reveal of the seat's library until the name, the issued
        // sample's names with a copy in that library rest on hidden order too.
        let named = crate::name_choice::line_answers(state, self.player, self.pieces);
        actions.retain(|action| match action {
            GameAction::ChooseOption { choice } => {
                !named.contains(choice)
                    && crate::name_choice::order_free(state, self.player, choice)
            }
            _ => true,
        });
        // CR 401.2 + CR 608.2c: in a "repeat this process until …" exile of the
        // seat's own library (Tainted Pact), the line declines an offer only
        // where declining every one exiles the whole library in any order: then
        // how many cards are left when it stops is known, whatever the order.
        // Which card an offer shows is not, so a card taken there is one the
        // line may not use (`Path::unseen`).
        if engine::ai_support::declining_exiles_whole_library(state, self.player) == Some(false) {
            actions.retain(|action| *action != GameAction::DecideOptionalEffect { accept: false });
        }
        let unseen: Vec<ObjectId> = path.unseen.iter().map(|(id, _)| *id).collect();
        actions.retain(|action| !uses_any(action, &unseen));
        // CR 406.3: the ranking reads of an object only what the seat can see
        // of it; a card exiled face down by an opponent's effect is no piece.
        let visible = engine::ai_support::visible_identity_test(state, self.player);
        let piece = |id: ObjectId| visible(id) && self.is_piece(state, id);
        let mut ranked: Vec<((AnswerRank, u32), GameAction)> = actions
            .into_iter()
            .filter_map(|action| {
                let rank = match &action {
                    GameAction::PassPriority => return None,
                    // Before the line holds a resource only the named cards are
                    // tried: they are what makes the loop. Once it holds one, any
                    // card may be what spends it, so every cast and activation
                    // the seat has is tried, the named cards first.
                    GameAction::ActivateAbility { source_id, .. } if at_priority => {
                        match (piece(*source_id), holds_resource) {
                            (true, _) => AnswerRank::Piece,
                            (false, true) => AnswerRank::Last,
                            (false, false) => return None,
                        }
                    }
                    GameAction::CastSpell { object_id, .. } if at_priority => {
                        // With a resource in hand the payoff comes first; before
                        // that, the loop does.
                        match (piece(*object_id), holds_resource) {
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
        // The answer to give again: the one given at this very prompt in this
        // resolution, else the one the line gave at this position last lap.
        let replay = if at_priority {
            None
        } else {
            reach
                .repeat
                .as_ref()
                .filter(|repeat| repeat.site == PromptSite::of(state))
                .map(|repeat| repeat.answer.clone())
                .or_else(|| {
                    path.answered_at(lap_key(state, self.player, &visible))
                        .cloned()
                })
                .filter(|answer| ranked.iter().any(|(_, action)| action == answer))
        };
        if replay.is_some() {
            self.ledger.replays += 1;
        }
        let demand = matches!(state.waiting_for, WaitingFor::ChooseManaColor { .. })
            .then(|| self.colour_demand(state, &visible));
        let kept: Vec<GameAction> = ranked.iter().map(|(_, action)| action.clone()).collect();
        let played = if at_priority {
            Vec::new()
        } else {
            self.play_selections(state, &kept, reach.depth)
        };
        // The final order. A replay comes first, and at priority so does a
        // return of what the stage began with. At a prompt the other orders only
        // break ties within a rank: a card the answer leaves castable again
        // (CR 601.2a), then the colour the pieces ask for (CR 106.4: mana a lap
        // makes is spent in that lap), then the order the ranking gave.
        let mut ordered: Vec<((AnswerRank, bool, u32), GameAction)> = ranked
            .into_iter()
            .map(|((rank, key), action)| {
                if replay.as_ref() == Some(&action) {
                    return ((AnswerRank::Replay, false, 0), action);
                }
                if at_priority && self.restores(state, &action, &reach.stage_board) {
                    return ((AnswerRank::Restore, false, 0), action);
                }
                let returns = played
                    .iter()
                    .any(|(selection, _, returns)| *returns && *selection == action);
                let key = match (&action, demand.as_ref()) {
                    (GameAction::ChooseManaColor { choice, .. }, Some(demand)) => {
                        u32::MAX - choice_demand(demand, choice)
                    }
                    _ => key,
                };
                ((rank, !returns, key), action)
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
        #[cfg(test)]
        if self.probes_off {
            return Vec::new();
        }
        let allowance = self.max_work / PROBE_SHARE;
        let mut played = Vec::new();
        for action in selections {
            if self.probe_work >= allowance || self.deadline.expired() {
                break;
            }
            let GameAction::SelectCards { cards } = action else {
                continue;
            };
            let mut next = state.clone();
            self.probing = true;
            let applied = self.apply(&mut next, action.clone());
            self.probing = false;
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

    /// CR 106.4: the coloured mana the named pieces ask for, in WUBRG order:
    /// the coloured symbols of each piece's mana cost where the seat could
    /// cast it from (any zone it owns it in but the battlefield, the library
    /// and the stack), and of its activated abilities' costs where it controls
    /// it on the battlefield. CR 406.3: only cards whose identity the seat can
    /// see (`visible`) are read.
    fn colour_demand(&self, state: &GameState, visible: &dyn Fn(ObjectId) -> bool) -> [u32; 5] {
        let mut demand = [0u32; 5];
        let pieces = state.objects.values().filter(|object| {
            visible(object.id)
                && self
                    .pieces
                    .iter()
                    .any(|piece| piece.eq_ignore_ascii_case(&object.name))
        });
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
        // Giving the answer just given at the same prompt in the same resolution
        // is not a step deeper either, up to [`FREE_REPEATS`] in a row.
        let at_prompt = own_offer(&state, self.player).is_none()
            && !matches!(state.waiting_for, WaitingFor::Priority { .. });
        let site = at_prompt.then(|| PromptSite::of(&state));
        let repeatable = reach
            .repeat
            .as_ref()
            .filter(|repeat| Some(&repeat.site) == site.as_ref() && repeat.run < FREE_REPEATS);
        if depth == 0 && !at_offer && repeatable.is_none() {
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
        }
        let lap = at_prompt.then(|| {
            let visible = engine::ai_support::visible_identity_test(&state, self.player);
            lap_key(&state, self.player, &visible)
        });
        // An answer here may take a card out of the hidden library.
        let walks_library = at_prompt
            && engine::ai_support::declining_exiles_whole_library(&state, self.player).is_some();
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
            let mut next = state.clone();
            let declaration = at_offer && matches!(action, GameAction::DeclareShortcut { .. });
            let repeated = repeatable.is_some_and(|repeat| repeat.answer == action);
            let (below, declarations) = if declaration {
                (depth, reach.free_declarations + 1)
            } else if repeated {
                self.ledger.free_repeats += 1;
                (depth, 0)
            } else if depth == 0 {
                // Only a free declaration or repeat is open at the depth limit.
                self.cut_short = true;
                path.rewind(step);
                continue;
            } else {
                (depth - 1, 0)
            };
            let repeat = site.clone().map(|site| Repeat {
                run: if repeated {
                    repeatable.map_or(1, |repeat| repeat.run + 1)
                } else {
                    1
                },
                site,
                answer: action.clone(),
            });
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
            if applied && walks_library {
                let held = |state: &GameState| -> Vec<ObjectId> {
                    state
                        .players
                        .iter()
                        .find(|seat| seat.id == self.player)
                        .map(|seat| seat.hand.iter().copied().collect())
                        .unwrap_or_default()
                };
                let before = held(&state);
                path.unseen.extend(
                    held(&next)
                        .into_iter()
                        .filter(|id| !before.contains(id))
                        .map(|id| (id, Footprint::of(&next, id))),
                );
            }
            let below = Reach {
                depth: below,
                free_declarations: declarations,
                repeat,
                ..reach.clone()
            };
            if applied && self.descend(next, below, path) {
                return true;
            }
            path.rewind(step);
        }
        path.rewind(mark);
        false
    }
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

/// Whether every card in `unseen` still has the footprint it was taken with.
fn untouched(state: &GameState, unseen: &[(ObjectId, Footprint)]) -> bool {
    unseen
        .iter()
        .all(|(id, footprint)| Footprint::of(state, *id) == *footprint)
}

/// Whether `action` names any of `objects` in any way (cast, activate, target,
/// select, splice, pay with), by the engine's own exhaustive reading of an
/// action's objects (`GameAction::related_object_ids`).
fn uses_any(action: &GameAction, objects: &[ObjectId]) -> bool {
    !objects.is_empty()
        && action
            .related_object_ids()
            .iter()
            .any(|id| objects.contains(id))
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
fn choice_demand(demand: &[u32; 5], choice: &ManaChoice) -> u32 {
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
/// seat's other zones by name, and its mana pool. CR 406.3: an object whose
/// identity the seat cannot see (`visible`) is keyed without its name.
fn lap_key(state: &GameState, player: PlayerId, visible: &dyn Fn(ObjectId) -> bool) -> u64 {
    fn one(value: impl Hash) -> u64 {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    }
    let mut hasher = DefaultHasher::new();
    state.waiting_for.variant_name().hash(&mut hasher);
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
    use engine::game::scenario::{GameScenario, P0};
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

    fn search(state: &GameState, pieces: &[&str]) -> (SearchOutcome, TakeStats) {
        let pieces: Vec<String> = pieces.iter().map(|piece| piece.to_string()).collect();
        let mut search = Search::new(P0, &pieces, Deadline::none(), MAX_WORK);
        let outcome = search.run(state);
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

    /// Apply `action` as the player the game waits on, as the search does.
    fn act(state: &mut GameState, action: GameAction) {
        apply_as_current_for_simulation(state, action.clone())
            .unwrap_or_else(|error| panic!("{action:?}: {error:?}"));
    }

    /// The answers the search tries first at `state`, from the root of a search
    /// for `pieces`.
    fn ranked(state: &GameState, pieces: &[&str]) -> Vec<GameAction> {
        let pieces: Vec<String> = pieces.iter().map(|piece| piece.to_string()).collect();
        let mut search = Search::new(P0, &pieces, Deadline::none(), MAX_WORK);
        let reach = Reach {
            depth: DEPTHS[0],
            stages_left: STAGES,
            free_declarations: 0,
            stage_board: search.stage_board(state),
            repeat: None,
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

    /// Thassa's Oracle and Tainted Pact in a two-seat game, P0's library `library`
    /// top first, with lands enough to cast both.
    fn oracle_and_pact(library: &[&str]) -> GameState {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        scenario.with_library_top(P0, library);
        scenario.with_library_top(engine::game::scenario::P1, &["Wastes"; 30]);
        for (name, zone) in [
            ("Thassa's Oracle", Zone::Hand),
            ("Tainted Pact", Zone::Hand),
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
        runner.state().clone()
    }

    /// CR 401.2 + CR 608.2c: Tainted Pact stops at the second card of a name.
    /// Over distinct names, declining every offer exiles the library in any
    /// order, and the search finds the Oracle win through the Pact's repeats.
    /// Over a library whose only repeated name is its first and last card,
    /// declining every offer also empties it, but only in this order: in most
    /// others the Pact stops with cards left. The search, which plays the real
    /// order, must not certify that line.
    #[test]
    fn a_tainted_pact_line_rests_on_no_hidden_order() {
        let names: Vec<String> = (1..=12).map(|n| format!("Library Card {n:02}")).collect();
        let mut library: Vec<&str> = names.iter().map(String::as_str).collect();
        let pieces = ["Thassa's Oracle", "Tainted Pact"];

        let (distinct, _) = search(&oracle_and_pact(&library), &pieces);
        assert!(
            matches!(distinct, SearchOutcome::Found(_)),
            "reach: over distinct names the Pact line wins"
        );

        library.push(names[0].as_str());
        let (repeated, _) = search(&oracle_and_pact(&library), &pieces);
        assert!(
            !matches!(repeated, SearchOutcome::Found(_)),
            "a line that needs the repeated name to lie last was certified"
        );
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

    /// CR 401.2: a card Tainted Pact puts into the hand is the one that lay on
    /// top, so a line may not use it, however it uses it. Lava Spike (3) with
    /// Glacial Ray spliced onto it (2) kills an opponent at 5. With the Ray in
    /// hand the line is found; with the Ray on top of the library under the
    /// Pact, or under a Swamp, it is not: the splice names the taken card too.
    #[test]
    fn a_card_tainted_pact_takes_is_not_used_even_by_a_splice() {
        let own = [
            ("Tainted Pact", Zone::Hand),
            ("Lava Spike", Zone::Hand),
            ("Swamp", Zone::Battlefield),
            ("Swamp", Zone::Battlefield),
            ("Mountain", Zone::Battlefield),
            ("Mountain", Zone::Battlefield),
            ("Mountain", Zone::Battlefield),
        ];
        let pieces = ["Lava Spike", "Glacial Ray", "Tainted Pact"];
        let mut in_hand = own.to_vec();
        in_hand.push(("Glacial Ray", Zone::Hand));
        let (state, _, _) = two_seat(&in_hand, &[], 5);
        let (outcome, _) = search(&state, &pieces);
        assert!(
            matches!(outcome, SearchOutcome::Found(_)),
            "reach: Lava Spike with Glacial Ray spliced on wins from hand"
        );
        for library in [["Glacial Ray", "Swamp"], ["Swamp", "Glacial Ray"]] {
            let (state, _, _) = two_seat(&own, &library, 5);
            let (outcome, _) = search(&state, &pieces);
            assert!(
                !matches!(outcome, SearchOutcome::Found(_)),
                "a line used the card the Pact took ({library:?} on top)"
            );
        }
    }

    /// CR 406.3: a card an opponent's effect exiled face down (Gonti, Lord of
    /// Luxury) is one its owner cannot see. Two positions that differ only in
    /// which card that is look the same to the seat, so the search ranks the
    /// Altar's colours the same in both; and the seat no longer knows its
    /// library exactly, so Tainted Pact may not be declined through.
    #[test]
    fn a_card_exiled_face_down_changes_no_ranking_and_no_pact_proof() {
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

        for hidden in [None, Some("Gravecrawler"), Some("Grizzly Bears")] {
            let mut own = vec![
                ("Tainted Pact", Zone::Hand),
                ("Swamp", Zone::Battlefield),
                ("Swamp", Zone::Battlefield),
            ];
            own.extend(hidden.map(|name| (name, Zone::Exile)));
            let (mut state, ids, _) = two_seat(&own, &[], 20);
            if hidden.is_some() {
                exiled_face_down(&mut state, ids[3]);
            }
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
            while matches!(state.waiting_for, WaitingFor::Priority { .. }) {
                act(&mut state, GameAction::PassPriority);
            }
            assert!(
                matches!(state.waiting_for, WaitingFor::OptionalEffectChoice { .. }),
                "reach: the Pact offers its first card, got {:?}",
                state.waiting_for
            );
            assert_eq!(
                engine::ai_support::declining_exiles_whole_library(&state, P0),
                Some(hidden.is_none()),
                "with {hidden:?} exiled face down"
            );
        }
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

    /// The same prompt on a board of five hundred permanents, where every apply
    /// costs 32 work: playing the selections ahead is billed apart, so at no
    /// budget does it cost the search the kill it finds without them.
    #[test]
    fn playing_selections_ahead_never_starves_the_line_on_a_wide_board() {
        let (state, _) = at_flings_sacrifice(480);
        assert!(
            1 + state.battlefield.len() / PERMANENTS_PER_WORK >= 30,
            "reach: an apply costs about 32 work"
        );
        let pieces = vec!["Fling".to_string(), "Craw Wurm".to_string()];
        let found = |budget: usize, probes_off: bool| {
            let mut search = Search::new(P0, &pieces, Deadline::none(), budget);
            search.probes_off = probes_off;
            matches!(search.run(&state), SearchOutcome::Found(_))
        };
        let budgets: Vec<usize> = (1..=24).map(|step| step * 32).collect();
        assert!(
            budgets.iter().any(|budget| found(*budget, true)),
            "reach: the kill is found within the budgets tried"
        );
        for budget in budgets {
            if found(budget, true) {
                assert!(
                    found(budget, false),
                    "playing ahead lost the kill at {budget}"
                );
            }
        }
    }

    /// Playing a prompt's selections ahead must not cost a line it would
    /// otherwise find: Goblin Bombardment ("Sacrifice a creature: This
    /// enchantment deals 1 damage to any target.") with two creatures to
    /// sacrifice and the opponent at 1. At every budget where the search finds
    /// the kill without playing ahead, it finds it playing ahead.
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
        let pieces = vec!["Goblin Bombardment".to_string()];
        let found = |budget: usize, probes_off: bool| {
            let mut search = Search::new(P0, &pieces, Deadline::none(), budget);
            search.probes_off = probes_off;
            matches!(search.run(&state), SearchOutcome::Found(_))
        };
        let budgets = 1..=96;
        assert!(
            budgets.clone().any(|budget| found(budget, true)),
            "reach: the kill is found within the budgets tried"
        );
        for budget in budgets {
            if found(budget, true) {
                assert!(
                    found(budget, false),
                    "playing ahead lost the kill at {budget}"
                );
            }
        }
    }

    /// CR 401.2: a card taken from hidden order may not be used by a cost the
    /// line never names either. Mox Diamond ("If this artifact would enter, you
    /// may discard a land card instead. If you do, put this artifact onto the
    /// battlefield.") discards the only land in hand by an index answer, and
    /// Reckless Fireweaver ("Whenever an artifact you control enters, this
    /// creature deals 1 damage to each opponent.") kills an opponent at 1 when
    /// it enters. Tainted Pact over a library with a repeated name takes its
    /// first card: with a Forest on top the Mox would discard it and enter, with
    /// Grizzly Bears on top it could not. Neither order is certified; a Forest
    /// already in hand is.
    #[test]
    fn a_card_tainted_pact_takes_is_not_spent_by_an_unnamed_cost() {
        let own = [
            ("Tainted Pact", Zone::Hand),
            ("Mox Diamond", Zone::Hand),
            ("Reckless Fireweaver", Zone::Battlefield),
            ("Swamp", Zone::Battlefield),
            ("Swamp", Zone::Battlefield),
        ];
        let pieces = ["Tainted Pact", "Mox Diamond", "Reckless Fireweaver"];
        let mut forest_in_hand = own.to_vec();
        forest_in_hand.push(("Forest", Zone::Hand));
        let (state, _, _) = two_seat(&forest_in_hand, &[], 1);
        let (outcome, _) = search(&state, &pieces);
        assert!(
            matches!(outcome, SearchOutcome::Found(_)),
            "reach: Mox Diamond discarding a Forest from hand enters and the Fireweaver kills"
        );
        for top in ["Forest", "Grizzly Bears"] {
            let (state, _, _) = two_seat(&own, &[top, "Swamp", "Swamp"], 1);
            let (outcome, _) = search(&state, &pieces);
            assert!(
                !matches!(outcome, SearchOutcome::Found(_)),
                "a line spent the card the Pact took ({top} on top)"
            );
        }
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
            let mut search = Search::new(P0, &pieces, Deadline::none(), MAX_WORK);
            let reach = Reach {
                depth: DEPTHS[0],
                stages_left: STAGES,
                free_declarations: 0,
                stage_board: search.stage_board(&state),
                repeat: None,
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
}
