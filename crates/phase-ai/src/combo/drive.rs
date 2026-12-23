//! The drive: an Escape + Storm engine (Underworld Breach with Lion's Eye
//! Diamond or Lotus Petal and Brain Freeze) played out as one step of a
//! certified line.
//!
//! Such an engine is no loop the engine can shortcut: each lap exiles other
//! cards from the graveyard (CR 702.138a), and each cast of the storm spell
//! copies it once more than the last (CR 702.40a), so no two laps leave the
//! same board. A search that branched at each of its hundreds of choices would
//! never reach the end, and none of them is a real choice once the aim is
//! fixed. So the drive plays the engine forward without branching, on a copy
//! of the game, through the reducer: every apply is billed to the search's own
//! work ([`MAX_DRIVE_WORK`] at most), and every position it reaches passes the
//! search's firewall (a card the seat cannot see is only fodder; no library
//! grows; nothing rests on chance).
//!
//! At its priority, with the stack empty, the seat:
//!
//! 1. casts the pieces in hand that are permanents;
//! 2. casts the storm spell, from hand before any mana ability that discards
//!    the hand, or by escape from the graveyard;
//! 3. recasts by escape each piece that makes more mana than its escape
//!    costs (a converter, measured on a copy, never named);
//! 4. activates the converters (CR 605.3a);
//!
//! and stops when nothing more is castable. Once its aim is met it casts no
//! more storm spells but keeps recasting and activating converters, for the
//! mana the finisher needs, while it can spare their escape fodder: it always
//! keeps [`FINISH_FODDER`] cards the finisher can escape with. With anything
//! on the stack it passes, and the opponents pass (CR 117.3d). The aim says
//! whose library the copies mill: the seat's own for a finisher that wins with
//! an empty library, or the opponents' for one that makes each player draw.

use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};

use engine::ai_support::{castable_from_its_zone, AiDecisionContract};
use engine::analysis::loop_check::ShortcutResponse;
use engine::game::keywords::effective_escape_data;
use engine::game::mana_sources::activatable_mana_actions_for_player;
use engine::types::ability::TargetRef;
use engine::types::actions::GameAction;
use engine::types::card_type::CoreType;
use engine::types::game_state::{
    CopyTargetSlot, GameState, PayCostKind, StackEntryKind, SyntheticTriggerProvenance, WaitingFor,
};
use engine::types::identifiers::ObjectId;
use engine::types::keywords::Keyword;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;

use super::certify::{
    choice_demand, is_unfiltered_graveyard_fodder_prompt, library_sizes, own_offer, LineStep, Path,
    Search,
};
use super::payoff::FinishKind;
use super::plan::{LibraryAccount, Sight};

/// The work one drive may bill.
pub(super) const MAX_DRIVE_WORK: usize = 2000;

/// The graveyard cards the drive leaves for the finisher's own escape once the
/// seat's library can no longer refill the graveyard: three for an escape
/// cost like Underworld Breach's ("exile three other cards"), and three more
/// as margin for a second escape the finish may need.
pub(super) const FINISH_FODDER: usize = 6;

/// Whose library the storm copies mill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Aim {
    /// The seat's own, to empty: CR 104.2b, a finisher that wins with no
    /// cards in its controller's library.
    Own,
    /// The opponents', to empty, keeping `keep` cards in the seat's: CR 121.4
    /// + CR 704.5b, a finisher that makes each player draw. The seat mills
    ///   itself only for the fodder the engine burns.
    Opponents { keep: usize },
}

/// Which card that the seat could not see where the search began (a card
/// milled from its library) a line may cast once that library is empty.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FinishRule<'a> {
    /// A rehearsal: whichever card it finds. What it casts is recorded as the
    /// combo's finish ([`super::plan::Rehearsal::Wins`]).
    Discover,
    /// A game: only the cards an earlier rehearsal finished with.
    Reserved(&'a [String]),
}

/// A drive that made progress: where it stopped (the seat's priority with
/// the stack empty, or the game over), and the seat's steps to there.
#[derive(Debug, Clone)]
pub(super) struct Drive {
    pub(super) state: GameState,
    pub(super) steps: Vec<LineStep>,
}

/// Whether a drive may start at `state`: a piece of the seat's with storm
/// (CR 702.40a) can be cast now from its hand or graveyard.
pub(super) fn eligible(state: &GameState, seat: PlayerId, pieces: &[String]) -> bool {
    let storm_piece = |id: &ObjectId| {
        state.objects.get(id).is_some_and(|object| {
            object.owner == seat
                && matches!(object.zone, Zone::Hand | Zone::Graveyard)
                && object.has_keyword(&Keyword::Storm)
                && named(pieces, &object.name)
        })
    };
    let held = state
        .players
        .iter()
        .filter(|player| player.id == seat)
        .flat_map(|player| player.hand.iter().chain(player.graveyard.iter()))
        .any(storm_piece);
    held && AiDecisionContract::issue(state, seat)
        .candidates
        .iter()
        .any(|candidate| matches!(&candidate.action, GameAction::CastSpell { object_id, .. } if storm_piece(object_id)))
}

/// Play the engine forward from `root` for `aim`. `None` when no library
/// shrank and the game was not won on the way.
pub(super) fn run(
    search: &mut Search<'_>,
    root: &GameState,
    path: &Path,
    aim: Aim,
) -> Option<Drive> {
    let self_mill = search.mill_proof(root);
    if aim == Aim::Own && !self_mill {
        return None;
    }
    let work_limit = search.work.saturating_add(MAX_DRIVE_WORK);
    let mut driver = Driver {
        search,
        aim,
        work_limit,
        path,
        self_mill,
        converters: HashMap::new(),
        per_copy: None,
        per_escape: 0,
        copy_plan: VecDeque::new(),
        answered_copy: None,
        copy_target: None,
    };
    let mut state = root.clone();
    let mut steps: Vec<LineStep> = Vec::new();
    // CR 117.4: the seat's priority with the stack empty, where the drive may
    // stop: passing there would end the step and empty the mana pool (CR 500.5).
    let mut checkpoint = (root.clone(), 0);
    loop {
        if matches!(state.waiting_for, WaitingFor::GameOver { .. }) {
            checkpoint = (state, steps.len());
            break;
        }
        let next = if state.stack.is_empty() {
            checkpoint = (state.clone(), steps.len());
            driver.next_move(&state)
        } else {
            driver.plan_copies(&state);
            // CR 117.4: the seat's spells and abilities resolve once all pass.
            driver.play(&state, GameAction::PassPriority)
        };
        let Some((next, moved)) = next else {
            break;
        };
        state = next;
        steps.extend(moved);
    }
    let (state, kept) = checkpoint;
    steps.truncate(kept);
    let before = library_sizes(root);
    let after = library_sizes(&state);
    let won = matches!(state.waiting_for, WaitingFor::GameOver { winner } if winner == Some(driver.search.player));
    let milled = after
        .iter()
        .zip(&before)
        .any(|(after, before)| after < before);
    (won || milled).then_some(Drive { state, steps })
}

/// The seat's graveyard cards it may exile to an escape cost (CR 702.138a),
/// among `choices` when given: no piece of the combo, no finisher, nothing the
/// line may not name ([`Path::hidden`]). Cards it could not cast from there
/// come first, then cards it could not see where the search began, then the
/// oldest.
pub(super) fn fodder(
    search: &Search<'_>,
    state: &GameState,
    choices: Option<&[ObjectId]>,
    path: &Path,
) -> Vec<ObjectId> {
    let seat = search.player;
    let mut fodder: Vec<(bool, bool, usize, ObjectId)> =
        eligible_graveyard(state, seat, choices, path)
            .filter(|(_, id)| {
                state.objects.get(id).is_some_and(|object| {
                    !search.is_piece(state, *id) && !search.is_finisher(&object.name)
                })
            })
            .map(|(age, id)| {
                (
                    castable_from_its_zone(state, id, seat),
                    !search.is_blind_on(path, id),
                    age,
                    id,
                )
            })
            .collect();
    fodder.sort_unstable();
    fodder.into_iter().map(|(.., id)| id).collect()
}

/// The seat's graveyard cards, with their age, among `choices` when given,
/// that the line may name ([`Path::hidden`]).
fn eligible_graveyard<'s>(
    state: &'s GameState,
    seat: PlayerId,
    choices: Option<&'s [ObjectId]>,
    path: &'s Path,
) -> impl Iterator<Item = (usize, ObjectId)> + 's {
    state
        .graveyard_of(seat)
        .iter()
        .copied()
        .enumerate()
        .filter(move |(_, id)| choices.is_none_or(|choices| choices.contains(id)))
        .filter(|(_, id)| !path.hidden.contains(id))
}

/// CR 401.2 + CR 702.138a: how many of [`fodder`]'s cards there are in every
/// order the seat's library could have been in. The seat knows which of its
/// graveyard cards it saw; one it could not see may be any card it does not
/// see anywhere, so as many of those as there are unseen copies of the
/// combo's pieces and finishers ([`LibraryAccount::unseen_named`]) may be
/// pieces or finishers, which are never fodder. Those unseen copies count
/// alike whether the library still holds them or the drive milled them, so
/// the count is the same for every order. Without a deck list no card the
/// seat could not see counts.
pub(super) fn worst_case_fodder(
    search: &Search<'_>,
    state: &GameState,
    choices: Option<&[ObjectId]>,
    path: &Path,
) -> usize {
    let seat = search.player;
    let unseen = search.unseen_on(state, path);
    let (blind, known): (Vec<ObjectId>, Vec<ObjectId>) =
        eligible_graveyard(state, seat, choices, path)
            .map(|(_, id)| id)
            .partition(|id| unseen.contains(id));
    let known_fodder = known
        .iter()
        .filter(|id| {
            state.objects.get(id).is_some_and(|object| {
                !search.is_piece(state, **id) && !search.is_finisher(&object.name)
            })
        })
        .count();
    let sight = Sight::with_blind(state, seat, &unseen);
    let blind_fodder = LibraryAccount::new(state, seat, &sight).map_or(0, |account| {
        let mut names: Vec<&str> = Vec::new();
        for name in search.reserved_names() {
            if !names.iter().any(|seen| seen.eq_ignore_ascii_case(name)) {
                names.push(name);
            }
        }
        let reserved: usize = names
            .iter()
            .map(|name| usize::try_from(account.unseen_named(name)).unwrap_or(usize::MAX))
            .fold(0, usize::saturating_add);
        blind.len().saturating_sub(reserved)
    });
    (known_fodder + blind_fodder).min(fodder(search, state, choices, path).len())
}

/// What the first copy of the storm spell to resolve milled (CR 702.40a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MillMeasure {
    /// Every card a copy mills: the library it milled kept some.
    Exact(usize),
    /// The cards of the library it emptied: a copy mills at least this many.
    Emptied(usize),
}

/// CR 707.10c: the answer that aims a copy's target slot at `target`: keep
/// it when it is already there, or choose it when that is legal.
fn aim_copy(slot: &CopyTargetSlot, can_keep_rest: bool, target: TargetRef) -> Option<GameAction> {
    if slot.current.as_ref() == Some(&target) {
        if can_keep_rest {
            return Some(GameAction::KeepAllCopyTargets);
        }
        return slot
            .can_keep
            .then_some(GameAction::ChooseTarget { target: None });
    }
    slot.legal_alternatives
        .contains(&target)
        .then_some(GameAction::ChooseTarget {
            target: Some(target),
        })
}

fn named(pieces: &[String], name: &str) -> bool {
    pieces.iter().any(|piece| piece.eq_ignore_ascii_case(name))
}

struct Driver<'d, 'a> {
    search: &'d mut Search<'a>,
    aim: Aim,
    /// The search's work at which the drive stops.
    work_limit: usize,
    /// The line the drive plays on: the cards it may not name
    /// ([`Path::hidden`]) and the ones a search found ([`Path::found`]).
    path: &'d Path,
    /// Whether milling the seat's own library is proven inert
    /// ([`super::plan::LibraryAccount::mill_proof`]).
    self_mill: bool,
    /// Each piece permanent measured so far, and whether it is a converter.
    converters: HashMap<ObjectId, bool>,
    /// How many cards one copy of the storm spell mills, once measured.
    per_copy: Option<usize>,
    /// How many cards the last escape cost exiled (CR 702.138a).
    per_escape: usize,
    /// The players the copies being made now are aimed at, in order.
    copy_plan: VecDeque<PlayerId>,
    /// The copy whose targets the seat is choosing now.
    answered_copy: Option<ObjectId>,
    /// The player that copy is aimed at.
    copy_target: Option<PlayerId>,
}

impl Driver<'_, '_> {
    fn seat(&self) -> PlayerId {
        self.search.player
    }

    fn library(&self, state: &GameState, player: PlayerId) -> usize {
        state.library_of(player).len()
    }

    fn living_opponents(&self, state: &GameState) -> Vec<PlayerId> {
        state
            .players
            .iter()
            .filter(|player| player.id != self.seat() && !player.is_eliminated)
            .map(|player| player.id)
            .collect()
    }

    fn aim_met(&self, state: &GameState) -> bool {
        match self.aim {
            Aim::Own => self.library(state, self.seat()) == 0,
            Aim::Opponents { .. } => self
                .living_opponents(state)
                .into_iter()
                .all(|opponent| self.library(state, opponent) == 0),
        }
    }

    /// Whether the seat's library may still refill its graveyard: it may be
    /// milled, and holds more than the aim keeps.
    fn can_refuel(&self, state: &GameState) -> bool {
        let keep = match self.aim {
            Aim::Own => 0,
            Aim::Opponents { keep } => keep,
        };
        self.self_mill && self.library(state, self.seat()) > keep
    }

    /// One apply, inside the drive's work and the search's firewall.
    fn apply(&mut self, state: &mut GameState, action: GameAction) -> bool {
        if self.search.work >= self.work_limit || self.search.spent() {
            return false;
        }
        let before = library_sizes(state);
        self.search.apply(state, action)
            && !self
                .search
                .breaches_firewall(state, self.path, Some(&before))
    }

    /// `action` at the seat's priority on a copy of `state`, every prompt it
    /// opens answered, played to the seat's next priority (or the game's end),
    /// with the seat's steps. `None` when a prompt has no answer here.
    fn play(
        &mut self,
        state: &GameState,
        action: GameAction,
    ) -> Option<(GameState, Vec<LineStep>)> {
        let seat = self.seat();
        let mut next = state.clone();
        let mut steps = vec![LineStep::at(&next, seat, &action)];
        if !self.apply(&mut next, action) {
            return None;
        }
        loop {
            let action = match &next.waiting_for {
                WaitingFor::GameOver { winner } => {
                    return (*winner == Some(seat)).then_some((next, steps));
                }
                WaitingFor::Priority { player } if *player == seat => {
                    return Some((next, steps));
                }
                // CR 117.3d: the line assumes each opponent passes.
                WaitingFor::Priority { .. } => GameAction::PassPriority,
                // CR 732.2c: and accepts a shortcut proposed to them.
                WaitingFor::RespondToShortcut { player, .. } if *player != seat => {
                    GameAction::RespondToShortcut {
                        response: ShortcutResponse::Accept,
                    }
                }
                // CR 732.2a: the drive takes no shortcut of its own.
                _ if own_offer(&next, seat).is_some() => {
                    steps.push(LineStep::at(&next, seat, &GameAction::DeclineShortcut));
                    GameAction::DeclineShortcut
                }
                waiting if waiting.acting_players() == [seat] => {
                    let answer = self.answer(&next)?;
                    steps.push(LineStep::at(&next, seat, &answer));
                    answer
                }
                _ => return None,
            };
            if !self.apply(&mut next, action) {
                return None;
            }
        }
    }

    /// The seat's answer at a prompt the drive opened.
    fn answer(&mut self, state: &GameState) -> Option<GameAction> {
        match &state.waiting_for {
            WaitingFor::CopyRetarget {
                copy_id,
                target_slots,
                current_slot,
                can_keep_rest,
                ..
            } => self.copy_answer(*copy_id, target_slots.get(*current_slot)?, *can_keep_rest),
            WaitingFor::PayCost { choices, count, .. }
                if is_unfiltered_graveyard_fodder_prompt(state, self.seat()) =>
            {
                self.fodder_answer(state, choices, *count)
            }
            // Lion's Eye Diamond: "Discard your hand" is the whole hand.
            WaitingFor::PayCost {
                kind: PayCostKind::Discard,
                choices,
                count,
                ..
            } => (choices.len() == *count).then(|| GameAction::SelectCards {
                cards: choices.clone(),
            }),
            WaitingFor::TargetSelection { .. } => {
                let target = self.spell_target(state)?;
                Some(GameAction::ChooseTarget {
                    target: Some(TargetRef::Player(target)),
                })
                .filter(|answer| self.issued(state).contains(answer))
            }
            WaitingFor::ChooseManaColor { .. } => self.colour_answer(state),
            // CR 603.3b: the seat's triggers that fired together (the storm
            // trigger beside a land's trigger on becoming tapped) go on the
            // stack in the order the engine offers: the drive does not branch.
            WaitingFor::OrderTriggers { triggers, .. } => Some(GameAction::OrderTriggers {
                order: (0..triggers.len()).collect(),
            })
            .filter(|answer| self.issued(state).contains(answer)),
            // CR 601.2h: the engine's answer that completes the payment.
            WaitingFor::ManaPayment { .. } => self
                .issued(state)
                .into_iter()
                .find(|answer| !matches!(answer, GameAction::CancelCast)),
            _ => None,
        }
    }

    fn issued(&self, state: &GameState) -> Vec<GameAction> {
        AiDecisionContract::issue(state, self.seat())
            .candidates
            .into_iter()
            .map(|candidate| candidate.action)
            .collect()
    }

    /// CR 601.2c: the player the storm spell cast now is aimed at: the seat,
    /// or the opponent with the most cards in library.
    fn spell_target(&self, state: &GameState) -> Option<PlayerId> {
        match self.aim {
            Aim::Own => Some(self.seat()),
            Aim::Opponents { .. } => self
                .living_opponents(state)
                .into_iter()
                .max_by_key(|opponent| (self.library(state, *opponent), Reverse(*opponent))),
        }
    }

    /// CR 707.10c: a copy of the storm spell keeps its target, or is aimed at
    /// the player the plan gives it.
    fn copy_answer(
        &mut self,
        copy: ObjectId,
        slot: &CopyTargetSlot,
        can_keep_rest: bool,
    ) -> Option<GameAction> {
        let want = match self.aim {
            Aim::Own => self.seat(),
            Aim::Opponents { .. } => {
                if self.answered_copy != Some(copy) {
                    self.answered_copy = Some(copy);
                    self.copy_target = self.copy_plan.pop_front();
                }
                match (self.copy_target, &slot.current) {
                    (Some(player), _) => player,
                    (None, Some(TargetRef::Player(player))) => *player,
                    (None, _) => return None,
                }
            }
        };
        aim_copy(slot, can_keep_rest, TargetRef::Player(want))
    }

    /// CR 702.40a: once the storm trigger is the next to resolve, the players
    /// its copies are aimed at. Each copy goes to the seat while the
    /// graveyard needs fuel, keeping the aim's cards in the seat's library,
    /// then to the opponent with the most cards left after the copies already
    /// aimed. None goes to the seat when one copy empties the largest library
    /// it may mill: the seat's holds no more.
    fn plan_copies(&mut self, state: &GameState) {
        let Aim::Opponents { keep } = self.aim else {
            return;
        };
        let Some(StackEntryKind::TriggeredAbility {
            provenance: Some(SyntheticTriggerProvenance::Storm { copy_count }),
            ..
        }) = state.stack.back().map(|entry| &entry.kind)
        else {
            return;
        };
        let copies = usize::try_from(*copy_count).unwrap_or(usize::MAX);
        self.copy_plan.clear();
        self.answered_copy = None;
        if copies == 0 {
            return;
        }
        let Some(measure) = self
            .per_copy
            .map(MillMeasure::Exact)
            .or_else(|| self.measure_per_copy(state, copies))
        else {
            return;
        };
        let (per_copy, may_mill_seat) = match measure {
            MillMeasure::Exact(per_copy) => {
                self.per_copy = Some(per_copy);
                (per_copy, true)
            }
            // Every library a copy may mill holds no more than it mills, so
            // one copy empties each opponent's, and would empty the seat's.
            MillMeasure::Emptied(at_least) => (at_least, false),
        };
        let seat = self.seat();
        let mut to_seat = 0;
        if may_mill_seat && self.self_mill && per_copy > 0 {
            let converters = self.converters.values().filter(|is| **is).count();
            let fuel = self.per_escape * (1 + converters) + FINISH_FODDER;
            let wanted = fuel
                .saturating_sub(worst_case_fodder(self.search, state, None, self.path))
                .div_ceil(per_copy);
            let room = self.library(state, seat).saturating_sub(keep) / per_copy;
            to_seat = wanted.min(room).min(copies);
        }
        let mut left: Vec<(PlayerId, usize)> = self
            .living_opponents(state)
            .into_iter()
            .map(|opponent| (opponent, self.library(state, opponent)))
            .collect();
        let original = self.spell_target(state);
        for (opponent, cards) in &mut left {
            if Some(*opponent) == original {
                *cards = cards.saturating_sub(per_copy);
            }
        }
        self.copy_plan.extend(std::iter::repeat_n(seat, to_seat));
        for _ in to_seat..copies {
            let Some((opponent, cards)) = left
                .iter_mut()
                .max_by_key(|(opponent, cards)| (*cards, Reverse(*opponent)))
            else {
                break;
            };
            *cards = cards.saturating_sub(per_copy);
            self.copy_plan.push_back(*opponent);
        }
    }

    /// CR 702.40a: how many cards one copy of the storm spell mills: the
    /// storm trigger resolved on a copy of `state`, each copy aimed at the
    /// largest library it may mill, until the first copy resolves.
    fn measure_per_copy(&mut self, state: &GameState, copies: usize) -> Option<MillMeasure> {
        let seat = self.seat();
        let mut trial = state.clone();
        for _ in 0..(copies + 4) * state.players.len().max(1) {
            let before = library_sizes(&trial);
            let action = match &trial.waiting_for {
                WaitingFor::Priority { .. } => GameAction::PassPriority,
                WaitingFor::CopyRetarget {
                    player,
                    target_slots,
                    current_slot,
                    can_keep_rest,
                    ..
                } if *player == seat => {
                    self.measuring_answer(&trial, target_slots.get(*current_slot)?, *can_keep_rest)?
                }
                _ => return None,
            };
            if !self.apply(&mut trial, action) {
                return None;
            }
            let largest_mill = library_sizes(&trial)
                .iter()
                .zip(&before)
                .map(|(after, before)| (before.saturating_sub(*after), *after))
                .filter(|(milled, _)| *milled > 0)
                .max_by_key(|(milled, _)| *milled);
            if let Some((milled, left)) = largest_mill {
                return Some(if left == 0 {
                    MillMeasure::Emptied(milled)
                } else {
                    MillMeasure::Exact(milled)
                });
            }
        }
        None
    }

    /// CR 707.10c: a measuring copy is aimed at the player with the most cards
    /// in library it may mill: the seat only when milling it is inert.
    fn measuring_answer(
        &self,
        state: &GameState,
        slot: &CopyTargetSlot,
        can_keep_rest: bool,
    ) -> Option<GameAction> {
        let seat = self.seat();
        let largest = slot
            .current
            .iter()
            .chain(&slot.legal_alternatives)
            .filter_map(|target| match target {
                TargetRef::Player(player) => Some(*player),
                TargetRef::Object(_) => None,
            })
            .filter(|player| self.self_mill || *player != seat)
            .max_by_key(|player| (self.library(state, *player), Reverse(*player)))?;
        aim_copy(slot, can_keep_rest, TargetRef::Player(largest))
    }

    /// CR 702.138a: the cards an escape cost exiles, if enough stay in every
    /// order of the seat's library ([`worst_case_fodder`]). Once the seat can
    /// no longer refill its graveyard, [`FINISH_FODDER`] cards stay for the
    /// finisher.
    fn fodder_answer(
        &mut self,
        state: &GameState,
        choices: &[ObjectId],
        count: usize,
    ) -> Option<GameAction> {
        self.per_escape = count;
        let fodder = fodder(self.search, state, Some(choices), self.path);
        let worst = worst_case_fodder(self.search, state, Some(choices), self.path);
        let reserve = if self.can_refuel(state) && !self.aim_met(state) {
            0
        } else {
            FINISH_FODDER
        };
        (worst >= count + reserve).then(|| GameAction::SelectCards {
            cards: fodder[..count].to_vec(),
        })
    }

    /// CR 106.4: the colour the drive spends next. Before its aim is met that
    /// is what the pieces ask for (the storm spell it casts again), then what
    /// the aim's finishers ask for; once the aim is met, the finishers first.
    /// A finisher that finishes another way asks for nothing: a card that
    /// makes each opponent draw does not win once the seat's own library is
    /// empty.
    fn colour_answer(&self, state: &GameState) -> Option<GameAction> {
        let visible = engine::ai_support::visible_identity_test(state, self.seat());
        let kind = match self.aim {
            Aim::Own => FinishKind::EmptyLibrary,
            Aim::Opponents { .. } => FinishKind::ForcedDraw,
        };
        let pieces = self
            .search
            .colour_demand(state, &visible, &|name| self.search.names_piece(name));
        let finishers = self
            .search
            .colour_demand(state, &visible, &|name| self.search.finishes_as(name, kind));
        let (first, then) = if self.aim_met(state) {
            (finishers, pieces)
        } else {
            (pieces, finishers)
        };
        let rank = |answer: &GameAction| match answer {
            GameAction::ChooseManaColor { choice, .. } => {
                Some((choice_demand(&first, choice), choice_demand(&then, choice)))
            }
            _ => None,
        };
        let issued = self.issued(state);
        let best = issued.iter().filter_map(rank).max()?;
        issued.into_iter().find(|answer| rank(answer) == Some(best))
    }

    /// The first move, in the drive's order, that plays to the seat's next
    /// priority. Once the aim is met the storm spell is cast no more, and the
    /// converters charge the mana pool for the finisher (CR 500.5: it empties
    /// only as the step ends) while [`FINISH_FODDER`] cards stay.
    fn next_move(&mut self, state: &GameState) -> Option<(GameState, Vec<LineStep>)> {
        let finishing = self.aim_met(state);
        let seat = self.seat();
        let casts: Vec<(ObjectId, GameAction)> = self
            .issued(state)
            .into_iter()
            .filter_map(|action| match &action {
                GameAction::CastSpell { object_id, .. }
                    if self.search.is_piece(state, *object_id)
                        && !self.search.is_blind_on(self.path, *object_id)
                        && !self.path.hidden.contains(object_id) =>
                {
                    Some((*object_id, action))
                }
                _ => None,
            })
            .collect();
        let object = |id: &ObjectId| state.objects.get(id);
        let storm =
            |id: &ObjectId| object(id).is_some_and(|object| object.has_keyword(&Keyword::Storm));
        let deploys = casts.iter().filter(|(id, _)| {
            object(id).is_some_and(|object| {
                object.zone == Zone::Hand
                    && !object.card_types.core_types.contains(&CoreType::Instant)
                    && !object.card_types.core_types.contains(&CoreType::Sorcery)
            }) && !storm(id)
        });
        for (_, action) in deploys {
            if let Some(moved) = self.play(state, action.clone()) {
                return Some(moved);
            }
        }
        self.measure_converters(state);
        let storms = casts.iter().filter(|(id, _)| !finishing && storm(id));
        let recasts = casts.iter().filter(|(id, _)| {
            object(id).is_some_and(|object| object.zone == Zone::Graveyard)
                && self.converters.get(id) == Some(&true)
        });
        let mut moves: Vec<GameAction> = storms
            .chain(recasts)
            .map(|(_, action)| action.clone())
            .collect();
        // CR 605.3a: a converter's mana ability, at the seat's priority.
        moves.extend(
            activatable_mana_actions_for_player(state, seat)
                .into_iter()
                .filter(|action| {
                    matches!(action, GameAction::ActivateAbility { source_id, .. }
                        if self.converters.get(source_id) == Some(&true))
                }),
        );
        for action in moves {
            if let Some(moved) = self.play(state, action) {
                return Some(moved);
            }
        }
        None
    }

    /// Measure each piece permanent the seat has not measured yet: whether its
    /// mana ability, played on a copy, puts it into the graveyard with more
    /// mana than its escape costs (CR 702.138a). A converter is read off what
    /// the reducer does, never off its name.
    fn measure_converters(&mut self, state: &GameState) {
        let seat = self.seat();
        let pool = |state: &GameState| {
            state
                .players
                .iter()
                .find(|player| player.id == seat)
                .map_or(0, |player| player.mana_pool.total())
        };
        for action in activatable_mana_actions_for_player(state, seat) {
            let GameAction::ActivateAbility { source_id, .. } = &action else {
                continue;
            };
            let source = *source_id;
            if self.converters.contains_key(&source) || !self.search.is_piece(state, source) {
                continue;
            }
            let converts = self.play(state, action.clone()).is_some_and(|(after, _)| {
                let in_graveyard = after
                    .objects
                    .get(&source)
                    .is_some_and(|object| object.zone == Zone::Graveyard);
                let gained = pool(&after).saturating_sub(pool(state));
                let escape = effective_escape_data(&after, source)
                    .map(|(mana, _)| usize::try_from(mana.mana_value()).unwrap_or(usize::MAX));
                in_graveyard && escape.is_some_and(|cost| gained > cost)
            });
            self.converters.insert(source, converts);
        }
    }
}
