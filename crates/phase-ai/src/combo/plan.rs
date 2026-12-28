//! The deck plan: what a seat has learned about its own combos, and what it is
//! looking for because of it.
//!
//! ## Learning (once per game)
//!
//! A catalog says which cards combine. It does not say whether this AI can win
//! with them. So the seat rehearses: on a copy of the game it puts a combo's
//! cards out as though earlier turns had played them
//! ([`engine::ai_support::practice_position`]), with a few of its own lands,
//! and runs the same search it would run in the real game
//! ([`super::certify`]). A combo is kept as a goal only if that search wins.
//! If it does not, the combo is tried once more with every card in hand, for a
//! combo that wins as a card is cast or enters.
//!
//! The copy holds only what the seat knows ([`engine::ai_support::known_position`]):
//! every card it may not look at is blank there. A card the seat holds where it
//! can see it is set out as it is; one that may still be in its library, as
//! its registered deck list infers (CR 401.1), is set out as the list's printed
//! card. So the rehearsal, and every decision that reads what it showed, is the
//! same in two games that differ only in which hidden card is which.
//!
//! A combo that makes an unbounded resource and stops (a mana loop with nothing
//! to spend it on) is rehearsed once more with the deck's X spells in hand. If
//! that wins, the X spell that did it is remembered as part of the goal. If it
//! does not, the deck's permanents that may spend what the loop made from the
//! battlefield ([`super::payoff`]: a repeatable mana sink, a drain on deaths,
//! damage on entries) are set out ahead of the loop one at a time, the ones the
//! seat sees first; the first that wins is remembered as the combo's `setup`.
//! What the loop made is kept either way, as the engine's loop certificates
//! named it ([`Rehearsal`]).
//!
//! Before the first turn, at the seat's first keep decision or opening-hand
//! bottoming (CR 103.5), every combo not yet rehearsed is rehearsed on a copy
//! of the game set to the seat's own main phase ([`rehearse_pregame`]), so the
//! keep decision and the cards it bottoms read what the seat can win with.
//! The battlefield is empty then, so each search is as cheap as it will ever
//! be. Each combo is tried there once a game. One the clock cut short is
//! rehearsed in the game instead, one a turn, at the seat's first decision in
//! its own main phase; the cut-short try is not counted. Either way a seat
//! rehearses at most [`MAX_REHEARSALS`] a game. A host that has rehearsed a
//! deck before can hand the results in
//! ([`crate::session::AiSession::with_rehearsals`]) and none are run.
//!
//! ## Playing (every decision)
//!
//! Each decision reads what the seats learned once, into a [`PursuitView`]
//! carried by the decision's context. Everything below asks the view.
//!
//! [`PursuitView::wanted`] names the cards of those combos the seat does not
//! have yet and could still find in its library, their payoffs included. A
//! search of the library takes one of them ahead of any other card, and a
//! spell that searches is worth more while there is one to find
//! (`policies/tutor.rs`).
//!
//! While it puts a combo together, and once it holds it, [`PursuitView::holds`]
//! names the cards it should not cast for what they do alone: the ones the
//! rehearsal's winning line cast (the payoff, an Aura, the spell or creature
//! whose arrival is the combo). Cast early, they would be gone when the line
//! could be played (`policies/combo_hold.rs`). A payoff the rehearsal set out
//! on the battlefield ahead of the loop is not held: it has to be in play
//! before the line, and ordinary play casts it.
//!
//! A combo is pursued while every card it is missing may still be in the
//! library. The seat infers that from its registered deck list (CR 401.1) and
//! the cards it sees: a card whose every copy it sees in the graveyard or
//! exile cannot be cast from there, and a card it cannot see leaves the count
//! open. Without a registered deck list nothing is pursued.
//!
//! Where the seat gives cards up by a fixed order rather than by searching (a
//! cleanup discard, a dig or surveil, a sacrifice, the cards
//! bottomed after a mulligan), [`PursuitView::roles`] puts the cards of a live
//! combo, its payoff and the tutors that can find a missing card above every
//! other card ([`PieceRole`]). The order is only ever a choice among the
//! answers the engine offers.
//!
//! The keep decision (CR 103.5) asks [`PursuitView::hand_access`] what an
//! opening hand offers toward a live combo: how many of its cards are still
//! short once the hand's pieces and the tutors that can find a missing card
//! are counted ([`HandAccess`]). `policies/mulligan/combo_access.rs` scores
//! the hand by it.
//!
//! ## What it does not do yet
//!
//! - It does not keep a piece out of a block or an attack. The position score
//!   counts progress toward a pursued combo ([`super::progress`]), so a
//!   discard the evaluator chooses keeps a piece; a piece is not otherwise
//!   held back.
//! - The payoffs it looks for are X spells in hand and permanents that spend a
//!   resource by themselves. A payoff that needs a third card (a sacrifice
//!   outlet for tokens) or a land is not tried.
//! - The live search ([`super::certify`]) does not rank a rehearsed payoff
//!   ahead of the seat's other cards, and starts once the combo's own cards
//!   are out, whether or not the payoff is.
//! - A rehearsal is one position: what an opponent has in play when it runs
//!   (a card that stops the combo) decides the answer for the game.

use std::collections::{BTreeSet, HashMap, HashSet};

use engine::ai_support::{practice_position, print_library_card, PracticeSetup};
use engine::analysis::ability_graph::AxisKey;
use engine::database::card_db::CardDatabase;
use engine::game::deck_loading::DeckEntry;
use engine::game::filter::{matches_target_filter, FilterContext};
use engine::game::game_object::GameObject;
use engine::types::ability::{
    AbilityDefinition, AbilityKind, Effect, LibraryPosition, TargetFilter, ThisWayCause,
};
use engine::types::card::{CardFace, LayoutKind, PrintedCardRef};
use engine::types::card_type::{CardType, CoreType};
use engine::types::game_state::{GameState, LoopDetectionMode, PlayerDeckPool, WaitingFor};
use engine::types::identifiers::{CardId, ObjectId};
use engine::types::mana::ManaCost;
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;
use engine::util::Deadline;
use serde::{Deserialize, Serialize};

use crate::ability_chain::sacrifices_itself_at_end_step;
use crate::config::AiConfig;
use crate::session::AiSession;

use super::catalog::CatalogCombo;
use super::certify::{self, SearchOutcome};
use super::drive::FinishRule;
use super::payoff;
use super::progress::RootSight;

/// Rehearsals one seat runs in one game.
const MAX_REHEARSALS: usize = 4;

/// The work one rehearsal search may spend. A line the live search can find is
/// found well inside this; a combo that needs more is one the seat could not
/// play in a real game either.
const REHEARSAL_WORK: usize = 3500;

/// Wall-clock budget of one rehearsal outside measurement mode.
const REHEARSAL_BUDGET_MS: u32 = 1500;

/// Wall-clock budget, outside measurement mode, shared by every rehearsal one
/// decision before the first turn runs ([`rehearse_pregame`]): it bounds how
/// long a keep decision waits on them.
const PREGAME_BUDGET_MS: u32 = 3000;

/// The least of [`PREGAME_BUDGET_MS`] a rehearsal before the first turn is
/// started with: a search given less shows nothing.
const MIN_PREGAME_SLICE_MS: u32 = 10;

/// Lands a practice position has beyond the mana value of the cards it puts in
/// hand: enough for an activation or two.
const SPARE_LANDS: usize = 6;

/// Lands a practice position has for each card in hand that is cast for X,
/// whose mana value counts nothing: enough for an X of two.
const X_SPELL_LANDS: usize = 4;

/// The most lands a practice position has.
const MAX_LANDS: usize = 14;

/// X spells tried as the payoff of a combo that only makes a resource; and the
/// permanents a host's rehearsal ([`rehearse`]) sets out on the battlefield
/// for one, one at a time.
const MAX_PAYOFFS: usize = 6;

/// The permanents a rehearsal in a game ([`rehearse_due`], on the clock) sets
/// out on the battlefield as a payoff, one at a time.
const GAME_SET_OUT_PAYOFFS: usize = 2;

/// The share of its weight a wanted card gains for each further live combo
/// missing it ([`PursuitView::wanted`]): a tie-break between cards equally far
/// from a win. Small enough that the last piece of a combo still outranks one
/// of two pieces shared by up to ten combos.
const SHARED_COMBO_WEIGHT_STEP: f64 = 0.1;

/// What rehearsing a combo showed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rehearsal {
    /// The seat won the practice game. `with` names cards outside the combo
    /// that the win needed: the spell that spent what the combo made. `cast`
    /// names the combo's own cards the winning line cast from hand (an Aura, a
    /// spell, a creature whose entering is the combo). Those and `with` are
    /// held in hand until the line can be played.
    Wins {
        with: Vec<String>,
        #[serde(default)]
        cast: Vec<String>,
        /// The card outside the combo that the win needed on the battlefield
        /// before the loop ran: a permanent whose ability spent what the loop
        /// made (a drain on deaths, a repeatable mana sink). It is looked for
        /// like the combo's cards and played like any other permanent: it has
        /// to be in play before the loop, so it is not held.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        setup: Vec<String>,
        /// What the winning line made without bound on the way, as the engine's
        /// loop certificates named it (CR 732.2a).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        makes: Vec<AxisKey>,
        /// The cards outside the combo, cast for no X, that the winning line
        /// cast after it began to mill (Thassa's Oracle cast from the
        /// graveyard): its finish. Never looked for, held or scored as
        /// progress, since the line mills them up; a live search may cast one
        /// of them once the library it was in is empty
        /// ([`super::drive::FinishRule::Reserved`]).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        finish: Vec<String>,
    },
    /// The combo's loop ran and made `makes` without bound, and no payoff the
    /// rehearsal tried turned that into a win.
    Makes { makes: Vec<AxisKey> },
    /// The seat did not find a win, and the combo made nothing without bound.
    NoWin,
}

/// What one seat has learned about its combos in this game.
#[derive(Debug, Clone, Default)]
pub(crate) struct DeckPlan {
    /// By the combo's catalog id.
    pub(crate) known: HashMap<String, Rehearsal>,
    /// The turn of the last rehearsal: one is run a turn.
    last_turn: Option<u32>,
    /// Rehearsals run in this game.
    run: usize,
    /// Rehearsals run in the game, by the combo's catalog id: a combo whose
    /// rehearsal showed nothing waits behind those tried fewer times.
    game_tries: HashMap<String, usize>,
    /// The combos a rehearsal before the first turn has tried, by catalog id:
    /// each is tried there once a game, so a clock that cut one short is not
    /// spent on it again at the next keep decision.
    pregame_tried: HashSet<String>,
    /// The turns on which the seat held back a certified line it had found,
    /// waiting for a turn in which an opponent is less likely to answer it
    /// ([`super::timing`]).
    pub(crate) held_back: Vec<u32>,
}

/// Rehearse `combo` for `player` from `state`. `None` when `state` is not a
/// position a rehearsal can start from (the player's own main phase, the stack
/// empty, the player to act, loop detection interactive), the player has no
/// registered deck list, or the player can neither see nor infer a card of one
/// of the combo's names. `None` too when the rehearsal was cut short
/// ([`Rehearsed::cut_short`]): it showed nothing either way, so a host that
/// keeps the answer ([`crate::session::AiSession::with_rehearsals`]) leaves
/// the game to rehearse the combo itself.
///
/// The rehearsal reads only what `player` knows ([`PracticeBase`]), so two games
/// that differ only in which hidden card is which rehearse alike.
///
/// This is a host's rehearsal, off the clock: it sets out up to
/// [`MAX_PAYOFFS`] permanents as a payoff, where a game's own sets out
/// [`GAME_SET_OUT_PAYOFFS`].
pub fn rehearse(state: &GameState, player: PlayerId, combo: &CatalogCombo) -> Option<Rehearsal> {
    host_rehearsal(state, player, combo, RehearsalClock::of(Deadline::none()))
}

/// [`rehearse`] on `clock`: only a rehearsal that was not cut short answers.
fn host_rehearsal(
    state: &GameState,
    player: PlayerId,
    combo: &CatalogCombo,
    clock: RehearsalClock,
) -> Option<Rehearsal> {
    rehearse_within(state, player, combo, clock, MAX_PAYOFFS)
        .filter(|rehearsed| !rehearsed.cut_short)
        .map(|rehearsed| rehearsed.outcome)
}

/// The deadlines a rehearsal runs on: one for the searches main's rehearsal
/// runs, one for the payoffs set out after them. A game's rehearsal reads one
/// deadline for both ([`RehearsalClock::of`]). `work` is what each search may
/// spend ([`REHEARSAL_WORK`]).
#[derive(Debug, Clone, Copy)]
struct RehearsalClock {
    searches: Deadline,
    payoffs: Deadline,
    work: usize,
}

impl RehearsalClock {
    fn of(deadline: Deadline) -> Self {
        Self {
            searches: deadline,
            payoffs: deadline,
            work: REHEARSAL_WORK,
        }
    }
}

/// What a rehearsal showed, and whether the clock cut it short.
#[derive(Debug)]
struct Rehearsed {
    outcome: Rehearsal,
    /// The clock ran out before the searches main's rehearsal runs were done,
    /// or one of them spent its work before it had tried every line without
    /// finding the combo's loop ([`SetOut::rehearse`]), and nothing won: the
    /// outcome shows nothing either way. A payoff pass the clock cut off does
    /// not cut the rehearsal short: what came before it (`Makes`, `NoWin`)
    /// stands, as main's answer did.
    cut_short: bool,
}

fn rehearse_within(
    state: &GameState,
    player: PlayerId,
    combo: &CatalogCombo,
    clock: RehearsalClock,
    set_out_payoffs: usize,
) -> Option<Rehearsed> {
    if !certify::search_may_start(state, player) || combo.cards.is_empty() {
        return None;
    }
    let base = PracticeBase::new(state, player, combo)?;
    // First with what stays in play already in play. If that makes nothing,
    // with every card in hand: a combo that wins as a card is cast or enters
    // (CR 603.6a) has to cast it.
    let ahead: Vec<ObjectId> = base
        .staged
        .iter()
        .copied()
        .filter(|id| enters_ahead(&base.game.objects[id]))
        .collect();
    let all_in_hand = (!ahead.is_empty()).then(Vec::new);
    // Every search main's rehearsal runs comes first, in its order, so a win it
    // finds is found here the same way and within the same clock.
    let mut unspent: Vec<(Vec<ObjectId>, Vec<ObjectId>, Unspent)> = Vec::new();
    let mut out_of_work = false;
    for battlefield in std::iter::once(ahead).chain(all_in_hand) {
        let hand: Vec<ObjectId> = base
            .staged
            .iter()
            .copied()
            .filter(|id| !battlefield.contains(id))
            .collect();
        let set_out = SetOut {
            base: &base,
            player,
            combo,
            battlefield: &battlefield,
            in_hand: &hand,
            deadline: clock.searches,
            work: clock.work,
        };
        match set_out.rehearse(&mut out_of_work) {
            SetOutResult::Won(outcome) => {
                return Some(Rehearsed {
                    outcome,
                    cut_short: false,
                })
            }
            SetOutResult::Unspent(unspent_here) => {
                // A combo that makes its resource and has nothing to spend
                // it on would make it again from hand.
                let made = !unspent_here.made.is_empty();
                unspent.push((battlefield, hand, unspent_here));
                if made {
                    break;
                }
            }
            SetOutResult::Nothing => {}
        }
    }

    // Whether main's own searches ran within the clock and their work decides
    // whether this rehearsal stands; the payoff pass below can only add a win.
    let cut_short = clock.searches.expired() || out_of_work;

    // Then the permanents that may spend what each way made, set out on the
    // battlefield ahead of the loop, up to `set_out_payoffs` in all.
    let mut payoffs_left = set_out_payoffs;
    let mut made_any = None;
    for (battlefield, hand, unspent) in unspent {
        let set_out = SetOut {
            base: &base,
            player,
            combo,
            battlefield: &battlefield,
            in_hand: &hand,
            deadline: clock.payoffs,
            work: clock.work,
        };
        // What the certificate says the loop makes, then what the combo's
        // abilities make happen each time around, then what the spells it casts
        // over again do.
        let mut tried = Vec::new();
        for axes in [&unspent.made, &set_out.events(), &unspent.recast] {
            if let Some(outcome) =
                set_out.set_out_payoffs(axes, unspent.lands, &mut tried, &mut payoffs_left)
            {
                return Some(Rehearsed {
                    outcome,
                    cut_short: false,
                });
            }
        }
        if !unspent.made.is_empty() {
            made_any = Some(unspent.made);
        }
    }
    let outcome = match made_any {
        Some(made) => Rehearsal::Makes {
            makes: made.into_iter().collect(),
        },
        None => Rehearsal::NoWin,
    };
    Some(Rehearsed { outcome, cut_short })
}

/// One way of setting a combo out: which of its cards start on the
/// battlefield and which in hand.
struct SetOut<'a> {
    base: &'a PracticeBase,
    player: PlayerId,
    combo: &'a CatalogCombo,
    battlefield: &'a [ObjectId],
    in_hand: &'a [ObjectId],
    deadline: Deadline,
    work: usize,
}

/// How one way of setting a combo out went, before any permanent is set out
/// beside it as a payoff.
enum SetOutResult {
    /// The seat won: [`line_cards`].
    Won(Rehearsal),
    /// The combo looped and nothing spent it.
    Unspent(Unspent),
    /// The combo did not loop, or its cards could not be set out this way.
    Nothing,
}

/// A loop nothing spent: it found no win, as the combo stands or with the
/// deck's X spells in hand.
struct Unspent {
    /// What the loop made without bound. Empty when the engine offered it only
    /// as a plain repeat (CR 732.2a): its certificate named nothing, as nothing
    /// in play cares yet about what it does each time around.
    made: BTreeSet<AxisKey>,
    /// What the spells the loop casts over again make happen each time around
    /// ([`certify::LineSearch::recast`]).
    recast: BTreeSet<AxisKey>,
    /// The lands its practice positions had.
    lands: usize,
}

impl SetOut<'_> {
    /// Search the combo set out this way, as main's rehearsal does: alone,
    /// then, if it makes something and does not win, with the deck's X spells
    /// in hand. A search that spends its work before it has tried every line
    /// ([`SearchOutcome::OutOfBudget`]) and finds no loop shows nothing either
    /// way: it sets `out_of_work`. One that found the loop leaves the payoff
    /// to the payoffs set out beside it ([`Self::set_out_payoffs`]).
    fn rehearse(&self, out_of_work: &mut bool) -> SetOutResult {
        let Some(lands) = self.lands() else {
            return SetOutResult::Nothing;
        };
        let first = match self.search(self.battlefield, self.in_hand, lands) {
            Some(search) => search,
            // A combo that cannot be set out is one this rehearsal cannot vouch for.
            None => return SetOutResult::Nothing,
        };
        if let SearchOutcome::Found(steps) = &first.outcome {
            return self.won(steps, &first, None);
        }
        if first.made.is_empty() {
            if first.looped {
                return SetOutResult::Unspent(Unspent {
                    made: first.made,
                    recast: first.recast,
                    lands,
                });
            }
            *out_of_work |= matches!(first.outcome, SearchOutcome::OutOfBudget);
            return SetOutResult::Nothing;
        }

        // The combo makes something and has nothing to spend it on. Try again
        // with the deck's X spells in hand.
        if !self.base.payoffs.is_empty() {
            let mut hand = self.in_hand.to_vec();
            hand.extend(&self.base.payoffs);
            // The resource may not be mana.
            let lands = (lands + X_SPELL_LANDS).min(MAX_LANDS);
            if let Some(search) = self.search(self.battlefield, &hand, lands) {
                if let SearchOutcome::Found(steps) = &search.outcome {
                    return self.won(steps, &search, None);
                }
            }
        }
        SetOutResult::Unspent(Unspent {
            made: first.made,
            recast: first.recast,
            lands,
        })
    }

    /// The events the combo's own cards make happen each time around
    /// ([`payoff::events_of`]), read from the seat's deck list.
    fn events(&self) -> BTreeSet<AxisKey> {
        let Some(pool) = self.base.game.deck_pool_of(self.player) else {
            return BTreeSet::new();
        };
        let named = |face: &&CardFace| {
            self.combo
                .cards
                .iter()
                .any(|card| card.eq_ignore_ascii_case(&face.name))
        };
        payoff::events_of(deck_entries(pool).map(|entry| &entry.card).filter(named))
    }

    /// The combo set out again with each of up to `payoffs_left` permanents
    /// that may spend `made` ([`battlefield_payoffs`]) and that `tried` does
    /// not name on the battlefield beside it, one at a time, until one wins;
    /// `None` when none does. Each one tried is added to `tried`. A permanent
    /// that cannot be set out takes no try.
    fn set_out_payoffs(
        &self,
        made: &BTreeSet<AxisKey>,
        lands: usize,
        tried: &mut Vec<String>,
        payoffs_left: &mut usize,
    ) -> Option<Rehearsal> {
        if made.is_empty() || *payoffs_left == 0 || self.deadline.expired() {
            return None;
        }
        let named = [self.combo.cards.as_slice(), tried.as_slice()].concat();
        let payoffs = battlefield_payoffs(self.base, self.player, &named, made, usize::MAX);
        for (name, payoff) in payoffs {
            if *payoffs_left == 0 || self.deadline.expired() {
                break;
            }
            let reprinted;
            let (game, id) = match payoff {
                StagedPayoff::At(id) => (&self.base.game, id),
                StagedPayoff::Reprinted { slot, face } => {
                    let mut game = self.base.game.clone();
                    let Some(id) = print_library_card(&mut game, self.player, slot, &face) else {
                        continue;
                    };
                    reprinted = game;
                    (&reprinted, id)
                }
            };
            let mut battlefield = self.battlefield.to_vec();
            battlefield.push(id);
            let Some(search) = self.search_in(game, &battlefield, self.in_hand, lands) else {
                continue;
            };
            *payoffs_left -= 1;
            if let SearchOutcome::Found(steps) = &search.outcome {
                return Some(self.won_in(game, steps, &search, Some(name)));
            }
            tried.push(name);
        }
        None
    }

    /// The lands a practice position has: enough for the mana value of the
    /// cards in hand ([`SPARE_LANDS`], [`X_SPELL_LANDS`], [`MAX_LANDS`]).
    fn lands(&self) -> Option<usize> {
        let hand_cost: usize = self
            .in_hand
            .iter()
            .map(|id| {
                let cost = &self.base.game.objects.get(id)?.mana_cost;
                Some(cost.mana_value() as usize + if cost.has_x() { X_SPELL_LANDS } else { 0 })
            })
            .sum::<Option<usize>>()?;
        Some((hand_cost + SPARE_LANDS).min(MAX_LANDS))
    }

    /// The certify search on a practice position with `battlefield` out,
    /// `hand` in hand and `lands` lands; `None` when the position cannot be
    /// set out.
    fn search(
        &self,
        battlefield: &[ObjectId],
        hand: &[ObjectId],
        lands: usize,
    ) -> Option<certify::LineSearch> {
        self.search_in(&self.base.game, battlefield, hand, lands)
    }

    /// [`Self::search`] from `game`, the practice base or a copy of it.
    fn search_in(
        &self,
        game: &GameState,
        battlefield: &[ObjectId],
        hand: &[ObjectId],
        lands: usize,
    ) -> Option<certify::LineSearch> {
        let setup = PracticeSetup {
            battlefield,
            hand,
            lands,
        };
        let practice = practice_position(game, self.player, &setup)?;
        // The library cards printed from the deck list are guesses: the line
        // may mill them, and casts one only once its library is empty.
        Some(certify::search_line(
            &practice,
            self.player,
            &self.combo.cards,
            self.deadline,
            self.work,
            FinishRule::Discover,
            &self.base.printed,
        ))
    }

    fn won(
        &self,
        steps: &[certify::LineStep],
        search: &certify::LineSearch,
        setup: Option<String>,
    ) -> SetOutResult {
        SetOutResult::Won(self.won_in(&self.base.game, steps, search, setup))
    }

    /// The win of a line found from `game`, which names what it cast.
    fn won_in(
        &self,
        game: &GameState,
        steps: &[certify::LineStep],
        search: &certify::LineSearch,
        setup: Option<String>,
    ) -> Rehearsal {
        let (with, cast) = line_cards(game, steps, &self.combo.cards);
        let finish = search
            .drive_start
            .map(|start| finish_cards(game, &steps[start..], &self.combo.cards))
            .unwrap_or_default();
        Rehearsal::Wins {
            with,
            cast,
            setup: setup.into_iter().collect(),
            makes: search.line_made.iter().copied().collect(),
            finish,
        }
    }
}

/// A permanent a rehearsal sets out on the battlefield as a payoff.
enum StagedPayoff {
    /// A card of the practice base: one the seat sees in its hand or library,
    /// or one printed into a library card it does not see.
    At(ObjectId),
    /// A card the deck list may still hold that no library card was printed
    /// as, printed for this attempt in place of the base's last arbitrary
    /// guess ([`PracticeBase::last_guess`]).
    Reprinted { slot: ObjectId, face: Box<CardFace> },
}

/// The deck's permanents a rehearsal sets out on the battlefield, one at a
/// time, as the payoff of a combo whose loop made `made` and found no win: at
/// most `most`, one of each name, that `named` does not list and that may spend
/// what the loop made ([`payoff::battlefield_payoff`]).
///
/// They are read from the practice base alone, which holds only what the seat
/// knows: its hand, the library cards it sees, and the deck-list cards printed
/// into the library cards it does not see ([`PracticeBase`]). A deck-list card
/// printed nowhere takes the place of the last arbitrary guess, so a guess
/// never takes a place the library has no unknown card for. The ones the seat
/// sees come first, then the guesses; within each, the surer payoffs first,
/// then by name.
fn battlefield_payoffs(
    base: &PracticeBase,
    player: PlayerId,
    named: &[String],
    made: &BTreeSet<AxisKey>,
    most: usize,
) -> Vec<(String, StagedPayoff)> {
    let Some(pool) = base.game.deck_pool_of(player) else {
        return Vec::new();
    };
    let axes = payoff::spendable(made);
    let unnamed = |name: &str| !named.iter().any(|card| card.eq_ignore_ascii_case(name));
    let mut faces: Vec<(&CardFace, payoff::PayoffRank)> = Vec::new();
    for entry in deck_entries(pool) {
        let face = &entry.card;
        if !unnamed(&face.name) || faces.iter().any(|(seen, _)| seen.name == face.name) {
            continue;
        }
        let ahead = |face: &CardFace| {
            set_out_ahead(
                &face.card_type,
                &face.mana_cost,
                sacrifices_itself_at_end_step(&face.triggers),
            )
        };
        if let Some(rank) = payoff::battlefield_payoff(face, &axes, ahead) {
            faces.push((face, rank));
        }
    }
    if faces.is_empty() {
        return Vec::new();
    }
    // (a guess, its rank, its name, a tie-break, where it is)
    let mut found: Vec<(bool, payoff::PayoffRank, String, u64, StagedPayoff)> = base
        .game
        .objects
        .values()
        .filter(|object| {
            object.owner == player && matches!(object.zone, Zone::Hand | Zone::Library)
        })
        .filter_map(|object| {
            let (face, rank) = faces.iter().find(|(face, _)| is_printed(object, face))?;
            Some((
                base.printed.contains(&object.id),
                *rank,
                face.name.clone(),
                object.id.0,
                StagedPayoff::At(object.id),
            ))
        })
        .collect();
    if let Some(slot) = base.last_guess {
        for face in base.unprinted.faces() {
            if let Some((_, rank)) = faces.iter().find(|(payoff, _)| payoff.name == face.name) {
                found.push((
                    true,
                    *rank,
                    face.name.clone(),
                    u64::MAX,
                    StagedPayoff::Reprinted {
                        slot,
                        face: Box::new(face.clone()),
                    },
                ));
            }
        }
    }
    // One of each name: a copy the seat sees before a guess, the lowest id of
    // equals, so the answer does not depend on map order.
    found.sort_unstable_by(|a, b| (&a.2, a.0, a.3).cmp(&(&b.2, b.0, b.3)));
    found.dedup_by(|later, earlier| later.2 == earlier.2);
    found.sort_unstable_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    found.truncate(most);
    found
        .into_iter()
        .map(|(_, _, name, _, staged)| (name, staged))
        .collect()
}

/// What a winning line cast: the combo's own cards (`cast`), and the cards
/// outside it that are cast for X (`with`: the spells that spent what the combo
/// made). Named as `game`, the position the practice was set out from, names
/// them; a practice copy keeps the ids of the game it was made from.
fn line_cards(
    game: &GameState,
    steps: &[certify::LineStep],
    named: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut with: Vec<String> = Vec::new();
    let mut cast: Vec<String> = Vec::new();
    for id in steps.iter().filter_map(certify::LineStep::cast) {
        let Some(object) = game.objects.get(&id) else {
            continue;
        };
        let piece = named
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&object.name));
        let list = if piece {
            &mut cast
        } else if object.mana_cost.has_x() {
            &mut with
        } else {
            continue;
        };
        if !list.contains(&object.name) {
            list.push(object.name.clone());
        }
    }
    (with, cast)
}

/// The cards outside the combo, cast for no X, that `steps` (the part of a
/// winning line from where it began to mill) cast: the line's finish.
fn finish_cards(game: &GameState, steps: &[certify::LineStep], named: &[String]) -> Vec<String> {
    let mut finish: Vec<String> = Vec::new();
    for id in steps.iter().filter_map(certify::LineStep::cast) {
        let Some(object) = game.objects.get(&id) else {
            continue;
        };
        let piece = named
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&object.name));
        if !piece && !object.mana_cost.has_x() && !finish.contains(&object.name) {
            finish.push(object.name.clone());
        }
    }
    finish
}

/// The position a rehearsal sets a combo out from: the game as `player` knows
/// it, its library filled from its deck list.
///
/// The game is [`engine::ai_support::known_position`]: every card `player` may
/// not look at is blank there (its library, CR 401.2; other players' hands,
/// CR 400.2; a card exiled face down, CR 406.3; a face-down permanent another
/// player controls, CR 708.5). Each blank card of its library then becomes a
/// printed card of its deck list that may still be there ([`LibraryAccount`],
/// CR 401.1), less the library cards it sees: first the combo's cards it does
/// not hold where it can see them, then the X spells that may spend what the
/// combo makes, then lands, then the rest in deck-list order. The library keeps
/// its size, which every player may count (CR 401.3): a combo card with no
/// blank left for it is not staged, and a combo that needs it is not
/// rehearsed. A practice set out from this, and every line played on that
/// practice, can read nothing the seat does not know: which card sits where is
/// a function of the deck list and of what the seat sees alone.
struct PracticeBase {
    game: GameState,
    /// The combo's cards a practice puts in hand or onto the battlefield: the
    /// seat's own hand cards and library cards. A card the seat already has on
    /// the battlefield, or in another zone it can see, stays.
    staged: Vec<ObjectId>,
    /// The X spells tried as the payoff of a combo that only makes a resource,
    /// one of each name, in name order.
    payoffs: Vec<ObjectId>,
    /// The library cards printed from the deck list into cards the seat does
    /// not see: guesses, where every other card of the seat's is one it sees.
    printed: std::collections::HashSet<ObjectId>,
    /// The last library card printed after the combo's cards and the X spells
    /// (the last of the rest of the deck list, else the last land): an
    /// arbitrary guess, which a payoff the deck list may still hold can take
    /// the place of. Where it is a land, the practice that sets that payoff
    /// out has one land fewer to put onto the battlefield.
    last_guess: Option<ObjectId>,
    /// What the deck list may still hold that no library card was printed as:
    /// more cards may be unseen than the library has unknown cards for.
    unprinted: DeckStock,
}

impl PracticeBase {
    /// `None` when `player` has no registered deck list, or a card of `combo`
    /// is neither where `player` sees it nor possibly in its library.
    fn new(state: &GameState, player: PlayerId, combo: &CatalogCombo) -> Option<Self> {
        let sight = Sight::new(state, player);
        let account = LibraryAccount::new(state, player, &sight)?;
        let mut stock = account.stock();
        let mut library = LibrarySlots {
            game: engine::ai_support::known_position(state, player),
            player,
            blanks: std::collections::VecDeque::new(),
            printed: std::collections::HashSet::new(),
        };
        // A library card the seat sees (one it looked at) stays as it is and
        // is not printed again; the others are blank in the known position.
        for id in state.library_of(player) {
            let Some(object) = state.objects.get(id) else {
                continue;
            };
            if sight.sees(object) {
                stock.remove_printed(object);
            } else {
                library.blanks.push_back(*id);
            }
        }
        let mut staged = Vec::new();
        for card in &combo.cards {
            match seen_copy(&library.game, player, card) {
                // A permanent it controls is in play already.
                Some((_, Zone::Battlefield)) => {}
                Some((id, Zone::Hand | Zone::Library)) => staged.push(id),
                // One it does not see may be in a library card it does not
                // see, if one is left for it.
                seen => match stock
                    .take(|face| face.name.eq_ignore_ascii_case(card))
                    .and_then(|face| library.print(&face))
                {
                    Some(id) => staged.push(id),
                    // A copy it sees in a zone a line may use it from stays.
                    None if seen.is_some() => {}
                    None => return None,
                },
            }
        }
        let payoffs = payoffs(&mut library, &mut stock, &combo.cards);
        // Then the cards that may finish a mill line from the graveyard
        // ([`payoff::graveyard_finishers`]), so a line that mills its own
        // library can be rehearsed to its win.
        let finishers: Vec<String> = payoff::graveyard_finishers(stock.faces())
            .into_iter()
            .map(|(face, _)| face.name.clone())
            .collect();
        for name in finishers {
            let Some(face) = stock.take(|face| face.name == name) else {
                continue;
            };
            if library.print(&face).is_none() {
                stock.put_back(&face);
                break;
            }
        }
        // The lands a practice may put onto the battlefield beside them, then
        // the rest of what may be in the library.
        let is_land = |face: &CardFace| face.card_type.core_types.contains(&CoreType::Land);
        let mut last_guess = None;
        while let Some(face) = stock.take(is_land) {
            match library.print(&face) {
                Some(id) => last_guess = Some(id),
                None => {
                    stock.put_back(&face);
                    break;
                }
            }
        }
        while let Some(face) = stock.take(|_| true) {
            match library.print(&face) {
                Some(id) => last_guess = Some(id),
                None => {
                    stock.put_back(&face);
                    break;
                }
            }
        }
        Some(Self {
            game: library.game,
            staged,
            payoffs,
            printed: library.printed,
            last_guess,
            unprinted: stock,
        })
    }
}

/// A known position whose blank library cards are being replaced by printed
/// cards of the deck list ([`PracticeBase`]).
struct LibrarySlots {
    game: GameState,
    player: PlayerId,
    /// The blank cards of the library, top first.
    blanks: std::collections::VecDeque<ObjectId>,
    /// The cards printed so far.
    printed: std::collections::HashSet<ObjectId>,
}

impl LibrarySlots {
    /// Put the printed card `face` of the deck list into the library in place
    /// of the next blank card; `None`, and nothing put, when no blank is left:
    /// the library never grows (CR 401.3). The card gets its other face from
    /// the game's card database where there is one (an adventure, a modal or
    /// transforming double-faced card, CR 712 + CR 715).
    fn print(&mut self, face: &CardFace) -> Option<ObjectId> {
        let slot = self.blanks.pop_front()?;
        print_library_card(&mut self.game, self.player, slot, face)?;
        self.printed.insert(slot);
        Some(slot)
    }
}

/// `player`'s copy of the card named `name` that `game` shows, with its zone:
/// one on the battlefield under its control if there is one, then one in its
/// hand, then one in its library, then one it owns in another zone outside the
/// stack. The lowest id of equals, so the answer does not depend on map order.
/// `game` is a [`engine::ai_support::known_position`], where a card the seat
/// may not look at has no name.
fn seen_copy(game: &GameState, player: PlayerId, name: &str) -> Option<(ObjectId, Zone)> {
    let rank = |object: &GameObject| match object.zone {
        Zone::Battlefield => 0,
        Zone::Hand => 1,
        Zone::Library => 2,
        _ => 3,
    };
    game.objects
        .values()
        .filter(|object| {
            object.name.eq_ignore_ascii_case(name)
                && match object.zone {
                    Zone::Stack => false,
                    Zone::Battlefield => object.controller == player,
                    _ => object.owner == player,
                }
        })
        .min_by_key(|object| (rank(object), object.id))
        .map(|object| (object.id, object.zone))
}

/// The X spells a rehearsal may try as a payoff, at most [`MAX_PAYOFFS`], one
/// of each name, that `named` does not already list: first the ones the seat
/// sees in its hand or its library (a revealed top card), in name order; then,
/// in name order, the ones its deck list may still have in a library card it
/// does not see, printed there from `stock`. Only a card that can be set out
/// takes a place: a guess with no unknown library card left for it takes none,
/// so it never crowds out a payoff the seat sees.
fn payoffs(library: &mut LibrarySlots, stock: &mut DeckStock, named: &[String]) -> Vec<ObjectId> {
    let player = library.player;
    let unnamed = |name: &str| !named.iter().any(|card| card.eq_ignore_ascii_case(name));
    // In the known position a library card the seat does not see is blank,
    // and the combo's own printed cards are named, so this reads only cards it
    // sees.
    let mut seen: Vec<(String, ObjectId)> = library
        .game
        .objects
        .values()
        .filter(|object| {
            object.owner == player
                && matches!(object.zone, Zone::Hand | Zone::Library)
                && object.mana_cost.has_x()
                && unnamed(&object.name)
        })
        .map(|object| (object.name.clone(), object.id))
        .collect();
    seen.sort_unstable();
    seen.dedup_by(|later, earlier| later.0 == earlier.0);
    seen.truncate(MAX_PAYOFFS);
    let mut guessed: Vec<String> = stock
        .faces()
        .filter(|face| {
            face.mana_cost.has_x()
                && unnamed(&face.name)
                && !seen.iter().any(|(name, _)| *name == face.name)
        })
        .map(|face| face.name.clone())
        .collect();
    guessed.sort_unstable();
    guessed.dedup();
    let mut payoffs: Vec<ObjectId> = seen.into_iter().map(|(_, id)| id).collect();
    for name in guessed {
        if payoffs.len() == MAX_PAYOFFS {
            break;
        }
        let Some(face) = stock.take(|face| face.name == name) else {
            continue;
        };
        match library.print(&face) {
            Some(id) => payoffs.push(id),
            // No unknown library card is left for any guess.
            None => break,
        }
    }
    payoffs
}

/// Whether a practice position puts this card onto the battlefield rather than
/// in hand. A card that is cast for X has to be cast; an Aura has to be cast at
/// something; an instant or sorcery is only ever cast.
fn enters_ahead(object: &GameObject) -> bool {
    set_out_ahead(
        &object.card_types,
        &object.mana_cost,
        sacrifices_itself_at_end_step(
            object
                .trigger_definitions
                .iter_unchecked()
                .map(|entry| &entry.definition),
        ),
    )
}

/// [`enters_ahead`] for a card of these types and this mana cost. A permanent
/// that sacrifices itself at the beginning of the end step (CR 513.1: Underworld
/// Breach) cannot have stayed from an earlier turn, so it is cast in the line.
fn set_out_ahead(types: &CardType, cost: &ManaCost, gone_at_end_step: bool) -> bool {
    !types.core_types.contains(&CoreType::Instant)
        && !types.core_types.contains(&CoreType::Sorcery)
        && !types.subtypes.iter().any(|subtype| subtype == "Aura")
        && !cost.has_x()
        && !gone_at_end_step
}

/// The combo this seat would rehearse now, if one is due: none this turn yet,
/// fewer than [`MAX_REHEARSALS`] this game, and a combo not yet rehearsed whose
/// cards are not all out (the live search answers for one that is). Of those,
/// the one tried fewest times in the game, then the first in the catalog, so a
/// combo whose rehearsals keep running out of work does not take every turn's.
fn next_to_rehearse<'a>(
    state: &GameState,
    player: PlayerId,
    session: &AiSession,
    combos: &'a [CatalogCombo],
) -> Option<&'a CatalogCombo> {
    let plans = session.combo_plans.read().ok()?;
    let plan = plans.get(&player);
    if plan
        .is_some_and(|plan| plan.last_turn == Some(state.turn_number) || plan.run >= MAX_REHEARSALS)
    {
        return None;
    }
    let mut unknown: Vec<&CatalogCombo> = combos
        .iter()
        .filter(|combo| !plan.is_some_and(|plan| plan.known.contains_key(&combo.id)))
        .collect();
    // A stable sort keeps the catalog order among combos tried as often.
    unknown.sort_by_key(|combo| {
        plan.and_then(|plan| plan.game_tries.get(&combo.id))
            .copied()
            .unwrap_or(0)
    });
    let sight = Sight::new(state, player);
    unknown.into_iter().find(|combo| {
        !combo
            .cards
            .iter()
            .all(|card| certify::usable(&sight, player, card))
    })
}

/// Rehearse the next combo of `player`'s that is due, and keep what it showed.
/// The caller has checked that a search may start here.
pub(crate) fn rehearse_due(
    state: &GameState,
    player: PlayerId,
    config: &AiConfig,
    session: &AiSession,
    combos: &[CatalogCombo],
) {
    let Some(combo) = next_to_rehearse(state, player, session, combos) else {
        return;
    };
    let Some(budget) = rehearsal_budget(config) else {
        return;
    };
    let deadline = match budget {
        RehearsalBudget::Unbounded => Deadline::none(),
        RehearsalBudget::Ms(ms) => Deadline::after(ms),
    };
    keep_rehearsal(state, player, session, combo, RehearsalClock::of(deadline));
}

/// The wall-clock budget of one rehearsal.
#[derive(Debug, Clone, Copy)]
enum RehearsalBudget {
    /// Measurement mode: bounded by work alone, so a run is reproducible.
    Unbounded,
    /// At most this many milliseconds.
    Ms(u32),
}

/// The budget of one rehearsal `config` allows; `None` for a decision given no
/// time to search outside measurement mode.
fn rehearsal_budget(config: &AiConfig) -> Option<RehearsalBudget> {
    if config.execution_mode.is_measurement() {
        return Some(RehearsalBudget::Unbounded);
    }
    match config.search.time_budget_ms {
        Some(0) => None,
        Some(budget) => Some(RehearsalBudget::Ms(budget.min(REHEARSAL_BUDGET_MS))),
        None => Some(RehearsalBudget::Ms(REHEARSAL_BUDGET_MS)),
    }
}

/// The budget of one rehearsal for a configuration that searches for combo
/// lines at all (`certify`: it looks ahead, over the one position the seat sees
/// rather than determinized samples); `None` for one that never does, or that gives a
/// decision no time to search ([`rehearsal_budget`]).
fn combo_search_budget(config: &AiConfig) -> Option<RehearsalBudget> {
    if !config.play_lookahead || config.search.determinization_samples != 0 {
        return None;
    }
    rehearsal_budget(config)
}

/// Rehearse, before the first turn (CR 103.5: while players decide whether to
/// keep their opening hands, and put cards on the bottom), each of `player`'s
/// combos not yet rehearsed, up to [`MAX_REHEARSALS`] a game, and keep what
/// each showed, so the keep decision and the cards bottomed read the seat's
/// wins. A combo whose cards are all in the opening hand is rehearsed too:
/// there is no live search before the first turn to answer for it.
///
/// Each runs on [`pregame_practice_root`], where the battlefield is empty, and
/// each combo is tried there once a game. Outside measurement mode they share
/// one clock ([`PREGAME_BUDGET_MS`]); none starts with less than
/// [`MIN_PREGAME_SLICE_MS`] of it left, and a combo the clock cut short is left
/// for a rehearsal in the game without spending one of the game's
/// [`MAX_REHEARSALS`]. Nothing is run for a configuration that never searches
/// for a combo line ([`combo_search_budget`]).
pub(crate) fn rehearse_pregame(
    state: &GameState,
    player: PlayerId,
    config: &AiConfig,
    session: &AiSession,
) {
    if !matches!(
        state.waiting_for,
        WaitingFor::MulliganDecision { .. } | WaitingFor::OpeningHandBottomCards { .. }
    ) {
        return;
    }
    let Some(combos) = session.combos.get(&player) else {
        return;
    };
    let Some(budget) = combo_search_budget(config) else {
        return;
    };
    rehearse_pregame_within(
        state,
        player,
        session,
        combos,
        budget,
        Deadline::after(PREGAME_BUDGET_MS),
    );
}

/// [`rehearse_pregame`]'s rehearsals, each held to `budget` and, outside
/// measurement mode, all to the `shared` clock.
fn rehearse_pregame_within(
    state: &GameState,
    player: PlayerId,
    session: &AiSession,
    combos: &[CatalogCombo],
    budget: RehearsalBudget,
    shared: Deadline,
) {
    let due = untried_before_the_first_turn(player, session, combos);
    if due.is_empty() {
        return;
    }
    let root = pregame_practice_root(state, player);
    for combo in due {
        let deadline = match budget {
            RehearsalBudget::Unbounded => Deadline::none(),
            RehearsalBudget::Ms(each) => {
                let left = shared.remaining().map_or(0, |left| {
                    u32::try_from(left.as_millis()).unwrap_or(u32::MAX)
                });
                if left < MIN_PREGAME_SLICE_MS {
                    break;
                }
                Deadline::after(each.min(left))
            }
        };
        let rehearsed = rehearse_on(&root, player, combo, RehearsalClock::of(deadline));
        record_rehearsal(session, player, combo, rehearsed, None);
    }
}

/// `player`'s combos it has neither rehearsed nor tried before the first turn,
/// at most as many as it may still run this game ([`MAX_REHEARSALS`]), in
/// catalog order.
fn untried_before_the_first_turn<'a>(
    player: PlayerId,
    session: &AiSession,
    combos: &'a [CatalogCombo],
) -> Vec<&'a CatalogCombo> {
    let Ok(plans) = session.combo_plans.read() else {
        return Vec::new();
    };
    let plan = plans.get(&player);
    let left = MAX_REHEARSALS.saturating_sub(plan.map_or(0, |plan| plan.run));
    combos
        .iter()
        .filter(|combo| {
            !plan.is_some_and(|plan| {
                plan.known.contains_key(&combo.id) || plan.pregame_tried.contains(&combo.id)
            })
        })
        .take(left)
        .collect()
}

/// The position a rehearsal before the first turn starts from: `state` with
/// `player` active and to act in its precombat main phase on the first turn,
/// the stack empty and loop detection interactive (CR 117.1a, CR 732.2a), so a
/// rehearsal may start there ([`certify::search_may_start`]). Every card stays
/// where it is: the opening hand in hand, the rest in the library.
fn pregame_practice_root(state: &GameState, player: PlayerId) -> GameState {
    let mut root = state.clone();
    root.active_player = player;
    root.priority_player = player;
    root.phase = Phase::PreCombatMain;
    root.turn_number = state.turn_number.max(1);
    root.waiting_for = WaitingFor::Priority { player };
    root.loop_detection = LoopDetectionMode::Interactive;
    root.stack.clear();
    root
}

/// Rehearse `combo` for `player` on `clock` and keep what it showed, a game's
/// rehearsal ([`GAME_SET_OUT_PAYOFFS`]).
fn keep_rehearsal(
    state: &GameState,
    player: PlayerId,
    session: &AiSession,
    combo: &CatalogCombo,
    clock: RehearsalClock,
) {
    let rehearsed = rehearse_on(state, player, combo, clock);
    record_rehearsal(session, player, combo, rehearsed, Some(state.turn_number));
}

/// Rehearse `combo` for `player` from `state` on `clock`, a game's rehearsal
/// ([`GAME_SET_OUT_PAYOFFS`]). A position no rehearsal can start from shows no
/// win.
fn rehearse_on(
    state: &GameState,
    player: PlayerId,
    combo: &CatalogCombo,
    clock: RehearsalClock,
) -> Rehearsed {
    rehearse_within(state, player, combo, clock, GAME_SET_OUT_PAYOFFS).unwrap_or_else(|| {
        Rehearsed {
            outcome: Rehearsal::NoWin,
            cut_short: clock.searches.expired(),
        }
    })
}

/// Keep what rehearsing `combo` showed in `player`'s plan, counting the
/// rehearsal against [`MAX_REHEARSALS`]. A rehearsal in the game names its
/// `turn`, so the seat runs no other that turn; one before the first turn names
/// none, is marked tried before the first turn, and counts only if the clock
/// did not cut it short, so a slow machine or a short budget before the first
/// turn leaves the game its rehearsals.
fn record_rehearsal(
    session: &AiSession,
    player: PlayerId,
    combo: &CatalogCombo,
    Rehearsed { outcome, cut_short }: Rehearsed,
    turn: Option<u32>,
) {
    // A rehearsal the clock cut short before main's own searches were done, or
    // one whose search spent its work first, showed nothing either way
    // ([`Rehearsed::cut_short`]). It is not kept as an answer, so a later turn
    // may try the combo again. A payoff pass the clock cuts off still keeps
    // main's answer (`Makes` / `NoWin`), so a later combo is not starved of
    // rehearsals; a faster machine might have found the payoff's `Wins`, so
    // that answer can depend on this machine's speed.
    tracing::debug!(?player, combo = %combo.id, ?outcome, cut_short, ?turn, "combo rehearsed");
    if let Ok(mut plans) = session.combo_plans.write() {
        let plan = plans.entry(player).or_default();
        if !cut_short {
            plan.known.insert(combo.id.clone(), outcome);
        }
        match turn {
            Some(turn) => {
                plan.last_turn = Some(turn);
                plan.run += 1;
                *plan.game_tries.entry(combo.id.clone()).or_default() += 1;
            }
            None => {
                plan.pregame_tried.insert(combo.id.clone());
                if !cut_short {
                    plan.run += 1;
                }
            }
        }
    }
}

/// Whether `player`'s next decision at `state`, made with `config`, would
/// rehearse a combo or search for a combo line in its own main phase. Both
/// need the game's loop detection to be interactive, so a host that shows the
/// AI a copy of the game with detection off (it is slower) asks this first and
/// hands over the game itself when it is true. The rehearsals before the first
/// turn ([`rehearse_pregame`]) need no such care: they run on a practice copy
/// with detection on. Nor do the later steps of a line already found: they
/// are read from the session.
pub fn combo_work_due(
    state: &GameState,
    session: &AiSession,
    player: PlayerId,
    config: &AiConfig,
) -> bool {
    let Some(combos) = session.combos.get(&player) else {
        return false;
    };
    if combo_search_budget(config).is_none() {
        return false;
    }
    !combos.is_empty()
        && certify::at_open_main(state, player)
        && (next_to_rehearse(state, player, session, combos).is_some()
            || certify::search_pending(state, player, session, combos))
}

/// What the deciding seat is putting together: the combos a rehearsal won
/// with, by card name. Built once per decision from the session
/// ([`crate::context::AiContext::pursuit`]), so a decision reads the session's
/// lock once instead of once per candidate. Only names are kept; every query
/// takes the state it is asked about, so the same view answers for the root
/// and for positions inside the search.
///
/// The view is the deciding seat's alone. A rehearsal is a seat's private
/// analysis of its own hidden library (CR 401.2, CR 402.3: another player
/// cannot see it), so when the deciding seat's search asks about another seat
/// (scoring an opponent's reply), the view answers that the other seat pursues
/// nothing.
#[derive(Debug, Clone, Default)]
pub(crate) struct PursuitView {
    /// The deciding seat.
    pub(super) player: PlayerId,
    pub(super) combos: Vec<PursuedCombo>,
    /// What the seat saw at the position the decision is made from, for scoring
    /// positions inside the search ([`super::progress`]). `None` for a view not
    /// built for a decision ([`Self::seen_from`]): it scores no progress.
    pub(super) root: Option<RootSight>,
}

/// A combo the deciding seat rehearsed and won with.
#[derive(Debug, Clone)]
pub(super) struct PursuedCombo {
    /// The combo's catalog cards.
    pieces: Vec<String>,
    /// Cards outside the combo that the win needed ([`Rehearsal::Wins`]): the
    /// spell that spent what the combo made, cast after it.
    with: Vec<String>,
    /// The permanent outside the combo that the win needed on the battlefield
    /// before the loop ([`Rehearsal::Wins`]). Looked for, never held.
    setup: Vec<String>,
    /// Lowercased, the cards held in hand until the line can be played: what
    /// the winning line cast, and `with`.
    held: Vec<String>,
}

impl PursuedCombo {
    /// The combo's cards, its `with` and its `setup`: every card its win needs.
    pub(super) fn cards(&self) -> impl Iterator<Item = &str> {
        self.pieces
            .iter()
            .chain(&self.with)
            .chain(&self.setup)
            .map(String::as_str)
    }

    /// The mana value (CR 202.3) of the cards its win needs that `player` does
    /// not yet control on the battlefield, each priced by its cheapest copy
    /// `player` holds outside the battlefield and library. A `with` card whose
    /// cost has an X (CR 107.3a) is left out: it spends what the combo makes.
    fn cost_to_deploy(&self, state: &GameState, player: PlayerId) -> u32 {
        let named = |object: &GameObject, card: &str| object.name.eq_ignore_ascii_case(card);
        self.cards()
            .filter(|card| {
                !state
                    .battlefield
                    .iter()
                    .filter_map(|id| state.objects.get(id))
                    .any(|object| object.controller == player && named(object, card))
            })
            .filter_map(|card| {
                let payoff = self.with.iter().any(|with| with.eq_ignore_ascii_case(card));
                state
                    .objects
                    .values()
                    .filter(|object| {
                        object.owner == player
                            && !matches!(object.zone, Zone::Battlefield | Zone::Library)
                            && named(object, card)
                            && !(payoff && object.mana_cost.has_x())
                    })
                    .map(|object| object.mana_cost.mana_value())
                    .min()
            })
            .sum()
    }
}

impl PursuitView {
    /// `player`'s rehearsed wins, read from `session` once.
    pub(crate) fn of(session: &AiSession, player: PlayerId) -> Self {
        let empty = Self {
            player,
            combos: Vec::new(),
            root: None,
        };
        let Some(catalog) = session.combos.get(&player) else {
            return empty;
        };
        let Ok(plans) = session.combo_plans.read() else {
            return empty;
        };
        let Some(plan) = plans.get(&player) else {
            return empty;
        };
        let mut combos = Vec::new();
        for combo in catalog.iter() {
            let Some(Rehearsal::Wins {
                with, cast, setup, ..
            }) = plan.known.get(&combo.id)
            else {
                continue;
            };
            let mut held: Vec<String> = with
                .iter()
                .chain(cast)
                .map(|card| card.to_lowercase())
                .collect();
            held.sort_unstable();
            held.dedup();
            combos.push(PursuedCombo {
                pieces: combo.cards.clone(),
                with: with.clone(),
                setup: setup.clone(),
                held,
            });
        }
        Self {
            player,
            combos,
            root: None,
        }
    }

    /// The view of a decision made at `state`: it also keeps what the seat sees
    /// there ([`RootSight`]), so the search can score its progress toward a combo
    /// at the positions its lines reach ([`Self::progress`]) without reading
    /// anything the seat did not know when it decided. Nothing is kept for a
    /// seat with nothing to pursue.
    pub(crate) fn seen_from(mut self, state: &GameState) -> Self {
        if !self.combos.is_empty() {
            self.root = Some(RootSight::of(&self, state));
        }
        self
    }

    /// Whether the seat pursues no combo: a seat without a catalog, or one none
    /// of whose combos a rehearsal won with.
    pub(crate) fn is_empty(&self) -> bool {
        self.combos.is_empty()
    }

    /// The deciding seat's combos when asked about `player`; none for any
    /// other seat, whose rehearsals the deciding seat does not know.
    pub(super) fn combos_of(&self, player: PlayerId) -> &[PursuedCombo] {
        if player == self.player {
            &self.combos
        } else {
            &[]
        }
    }

    /// For every combo `player` is putting together or holds together at
    /// `state`, the cards it still has to find ([`Reach::missing`]).
    fn live<'a>(
        &'a self,
        state: &'a GameState,
        player: PlayerId,
    ) -> impl Iterator<Item = Vec<&'a str>> + 'a {
        let combos = self.combos_of(player);
        // A seat with nothing to pursue builds nothing.
        let reach = if combos.is_empty() {
            None
        } else {
            Reach::new(state, player, None)
        };
        combos
            .iter()
            .filter_map(move |combo| reach.as_ref()?.missing(combo))
    }

    /// How much `player` wants each card it does not have yet, by lowercased
    /// name: 1 for the last card a combo is missing, a half for one of two, and
    /// so on, raised by [`SHARED_COMBO_WEIGHT_STEP`] of that for each further
    /// live combo that is also missing it — a card two combos share finishes
    /// either, so of two cards equally far from a win the shared one is wanted
    /// more. Only combos a rehearsal won with count, and only while every
    /// missing card is still in the library to be found.
    pub(crate) fn wanted(&self, state: &GameState, player: PlayerId) -> HashMap<String, f64> {
        // Per card: its best weight and how many live combos are missing it.
        let mut wanted: HashMap<String, (f64, u32)> = HashMap::new();
        for missing in self.live(state, player) {
            // A combo listing a name twice (a piece that is also its payoff)
            // is still one combo missing it.
            let mut names: Vec<String> = missing.iter().map(|card| card.to_lowercase()).collect();
            names.sort_unstable();
            names.dedup();
            if names.is_empty() {
                continue;
            }
            let weight = 1.0 / names.len() as f64;
            for card in names {
                let entry = wanted.entry(card).or_insert((0.0, 0));
                entry.0 = entry.0.max(weight);
                entry.1 += 1;
            }
        }
        wanted
            .into_iter()
            .map(|(card, (weight, combos))| {
                let shared = f64::from(combos.saturating_sub(1));
                (card, weight * (1.0 + SHARED_COMBO_WEIGHT_STEP * shared))
            })
            .collect()
    }

    /// Whether a live combo of `player`'s names the card `name` (one of its
    /// pieces, its payoff, its setup, or a card its winning line cast), with
    /// that card counted as present: a card already on the stack is out of
    /// reach, but it is still that combo being played. The combo is live while
    /// every other card it needs is in reach or may still be in the library
    /// ([`Reach::missing_besides`]). None for any seat but the deciding one,
    /// whose rehearsals no other seat knows.
    pub(crate) fn names(&self, state: &GameState, player: PlayerId, name: &str) -> bool {
        let name = name.to_lowercase();
        let mut naming = self
            .combos_of(player)
            .iter()
            .filter(|combo| {
                combo
                    .cards()
                    .map(str::to_lowercase)
                    .chain(combo.held.iter().cloned())
                    .any(|card| card == name)
            })
            .peekable();
        if naming.peek().is_none() {
            return false;
        }
        let Some(reach) = Reach::new(state, player, None) else {
            return false;
        };
        naming.any(|combo| reach.missing_besides(combo, Some(&name)).is_some())
    }

    /// Whether `player` should not cast the card named `name` yet: for some
    /// combo it is putting together or holds together, the rehearsal's winning
    /// line cast it (one of the combo's own cards, or the spell that spent what
    /// it made). Cast early for what it does alone, it is gone when the line
    /// could be played. The line itself casts it: its steps are taken before
    /// any policy is asked.
    pub(crate) fn holds(&self, state: &GameState, player: PlayerId, name: &str) -> bool {
        let name = name.to_lowercase();
        let mut holding = self
            .combos_of(player)
            .iter()
            .filter(|combo| combo.held.contains(&name))
            .peekable();
        if holding.peek().is_none() {
            return false;
        }
        let Some(reach) = Reach::new(state, player, None) else {
            return false;
        };
        holding.any(|combo| reach.missing(combo).is_some())
    }

    /// What each of the deciding seat's cards is to a combo it is putting
    /// together at `state`, for a decision that gives cards up ([`ComboRoles`]).
    /// `None` when no combo of the seat's is live there, so a seat without a
    /// rehearsed win (and every seat without a catalog) decides exactly as it
    /// did without one.
    pub(crate) fn roles<'a>(&'a self, state: &'a GameState) -> Option<ComboRoles<'a>> {
        let player = self.player;
        let mut pieces: Vec<&'a str> = Vec::new();
        let mut payoffs: Vec<&'a str> = Vec::new();
        let mut to_find: Vec<&'a str> = Vec::new();
        if self.combos.is_empty() {
            return None;
        }
        let reach = Reach::new(state, player, None)?;
        for combo in &self.combos {
            let Some(still_missing) = reach.missing(combo) else {
                continue;
            };
            pieces.extend(combo.pieces.iter().map(String::as_str));
            payoffs.extend(combo.with.iter().chain(&combo.setup).map(String::as_str));
            to_find.extend(still_missing);
        }
        if pieces.is_empty() {
            return None;
        }
        Some(ComboRoles {
            state,
            player,
            pieces,
            payoffs,
            missing: to_find,
            visible: Box::new(engine::ai_support::visible_identity_test(state, player)),
            probe: std::cell::OnceCell::new(),
        })
    }

    /// The cards of every combo the deciding seat holds together at `state`
    /// and could play soon: each card its rehearsed win needs (the combo's own,
    /// its payoff, its setup) is in reach ([`Reach::missing`] is empty), and
    /// those not yet on the battlefield cost at most one mana more than the
    /// seat's mana sources make ([`PursuedCombo::cost_to_deploy`],
    /// [`crate::zone_eval::mana_capacity`]): a land drop away. Empty when none
    /// is, and for a seat with nothing to pursue.
    pub(crate) fn complete_cards<'a>(&'a self, state: &'a GameState) -> Vec<&'a str> {
        if self.combos.is_empty() {
            return Vec::new();
        }
        let Some(reach) = Reach::new(state, self.player, None) else {
            return Vec::new();
        };
        let capacity = std::cell::OnceCell::new();
        let mut cards: Vec<&str> = Vec::new();
        for combo in &self.combos {
            if reach
                .missing(combo)
                .is_some_and(|missing| missing.is_empty())
                && combo.cost_to_deploy(state, self.player)
                    <= capacity
                        .get_or_init(|| crate::zone_eval::mana_capacity(state, self.player))
                        .saturating_add(1)
            {
                for card in combo.cards() {
                    if !cards.iter().any(|known| known.eq_ignore_ascii_case(card)) {
                        cards.push(card);
                    }
                }
            }
        }
        cards
    }

    /// What the deciding seat's opening `hand` offers toward its live combos,
    /// for the keep decision (CR 103.5). A combo counts while it is live (a
    /// rehearsal won with it and every card it is missing may still be in the
    /// library, [`Reach::missing`]). Each tutor in `hand` stands in for at
    /// most one missing card, one its library search can find
    /// ([`ComboRoles::finds`]): two tutors that can only find the same card
    /// count once. Empty when the seat pursues nothing.
    pub(crate) fn hand_access(&self, state: &GameState, hand: &[ObjectId]) -> HandAccess {
        let Some(roles) = self.roles(state) else {
            return HandAccess::default();
        };
        let Some(reach) = Reach::new(state, self.player, None) else {
            return HandAccess::default();
        };
        // The missing cards each card of the hand can find, for the hand's
        // own cards only (CR 402.3: its hand is what the seat sees).
        let finders: Vec<(&GameObject, Vec<&str>)> = hand
            .iter()
            .filter_map(|id| state.objects.get(id))
            .filter(|card| card.zone == Zone::Hand && card.owner == self.player)
            .map(|card| (card, roles.finds(card)))
            .filter(|(_, found)| !found.is_empty())
            .collect();
        let mut access = HandAccess::default();
        for combo in &self.combos {
            let Some(missing) = reach.missing(combo) else {
                continue;
            };
            let mut cards: Vec<&str> = Vec::new();
            for card in combo.cards() {
                if !cards.iter().any(|known| known.eq_ignore_ascii_case(card)) {
                    cards.push(card);
                }
            }
            let mut short: Vec<&str> = Vec::new();
            for card in missing {
                if !short.iter().any(|known| known.eq_ignore_ascii_case(card)) {
                    short.push(card);
                }
            }
            // A card of the combo itself is a piece, never its tutor.
            let tutors: Vec<Vec<usize>> = finders
                .iter()
                .filter(|(card, _)| {
                    !cards
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(&card.name))
                })
                .map(|(_, found)| {
                    short
                        .iter()
                        .enumerate()
                        .filter(|(_, name)| found.iter().any(|f| f.eq_ignore_ascii_case(name)))
                        .map(|(index, _)| index)
                        .collect()
                })
                .collect();
            let tutored = max_matching(&tutors, short.len());
            access
                .live
                .push(cards.iter().map(|card| card.to_string()).collect());
            let entry = ComboAccess {
                short: (short.len() - tutored) as u8,
                size: cards.len() as u8,
                pieces_in_hand: (cards.len() - short.len()) as u8,
                tutors_in_hand: tutored as u8,
            };
            access.add(entry);
        }
        access
    }

    /// How much `player` wants the card it wants most among those a library
    /// search by `source` with one of `filters` could find (CR 701.23a); zero
    /// when it wants none of them.
    pub(crate) fn most_wanted_findable(
        &self,
        state: &GameState,
        player: PlayerId,
        source: ObjectId,
        filters: &[&TargetFilter],
    ) -> f64 {
        let wanted = self.wanted(state, player);
        if wanted.is_empty() || filters.is_empty() {
            return 0.0;
        }
        let Some(probe) = DeckProbe::new(state, player, wanted.keys().map(String::as_str)) else {
            return 0.0;
        };
        wanted
            .iter()
            .filter(|(name, _)| probe.finds(source, filters, name))
            .map(|(_, weight)| *weight)
            .fold(0.0, f64::max)
    }
}

/// What an opening hand offers toward the deciding seat's live combos
/// ([`PursuitView::hand_access`]). Default: the seat pursues no live combo.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HandAccess {
    /// The live combo the hand is closest to: the smallest
    /// [`ComboAccess::short`], ties to the most of its cards in reach.
    best: Option<ComboAccess>,
    /// Whether the hand has a card of some live combo, or a tutor that can
    /// find one of its missing cards.
    any: bool,
    /// The cards of each live combo, its `with` payoff included.
    live: Vec<Vec<String>>,
}

impl HandAccess {
    /// The seat pursues no live combo.
    pub(crate) const NONE: Self = Self {
        best: None,
        any: false,
        live: Vec::new(),
    };

    /// [`Self::NONE`], for a borrow that outlives any one caller.
    pub(crate) fn none() -> &'static Self {
        static NONE: HandAccess = HandAccess::NONE;
        &NONE
    }

    /// Whether some live combo holds every card of `cards`: the catalog then
    /// speaks for a combo of those cards, and no other list of combos need.
    pub(crate) fn covers(&self, cards: &[&str]) -> bool {
        !cards.is_empty()
            && self.live.iter().any(|combo| {
                cards
                    .iter()
                    .all(|card| combo.iter().any(|known| known.eq_ignore_ascii_case(card)))
            })
    }

    /// The live combo the hand is closest to; `None` when the seat pursues no
    /// live combo.
    pub(crate) fn best(&self) -> Option<ComboAccess> {
        self.best
    }

    /// Whether the seat pursues a live combo and the hand offers nothing
    /// toward any of them: no card of one, and no tutor that can find one.
    pub(crate) fn has_no_access(&self) -> bool {
        self.best.is_some() && !self.any
    }

    fn add(&mut self, entry: ComboAccess) {
        self.any |= entry.pieces_in_hand > 0 || entry.tutors_in_hand > 0;
        let closer = |best: &ComboAccess| {
            (entry.short, std::cmp::Reverse(entry.pieces_in_hand))
                < (best.short, std::cmp::Reverse(best.pieces_in_hand))
        };
        if self.best.as_ref().is_none_or(closer) {
            self.best = Some(entry);
        }
    }
}

/// What an opening hand offers toward one live combo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ComboAccess {
    /// Cards of the combo and of what its rehearsed win needed with it that
    /// the seat does not have in reach, less the ones a tutor in the hand
    /// stands in for (each tutor once).
    pub(crate) short: u8,
    /// Cards of the combo and of what its win needed with it.
    pub(crate) size: u8,
    /// Of those, the ones in reach: in hand, or in the command zone.
    pub(crate) pieces_in_hand: u8,
    /// Tutors in the hand counted against a missing card.
    pub(crate) tutors_in_hand: u8,
}

/// The size of a largest matching between the tutors (each listing the
/// indices of the `cards` missing cards it can find) and those cards: how many
/// missing cards the tutors can stand in for, each tutor and each card used
/// once. Augmenting paths (Kuhn's algorithm); an opening hand has a handful of
/// tutors at most.
fn max_matching(tutors: &[Vec<usize>], cards: usize) -> usize {
    fn augment(
        tutor: usize,
        tutors: &[Vec<usize>],
        seen: &mut [bool],
        card_of: &mut [Option<usize>],
    ) -> bool {
        for &card in &tutors[tutor] {
            if seen[card] {
                continue;
            }
            seen[card] = true;
            if card_of[card].is_none_or(|other| augment(other, tutors, seen, card_of)) {
                card_of[card] = Some(tutor);
                return true;
            }
        }
        false
    }
    let mut card_of = vec![None; cards];
    (0..tutors.len())
        .filter(|&tutor| augment(tutor, tutors, &mut vec![false; cards], &mut card_of))
        .count()
}

/// What a card is to a combo the deciding seat is putting together. `Ord` is
/// the give-up contract, as for the tiers that read it
/// ([`crate::card_value::KeepTier`], `strategy_helpers::SacrificeTier`): a
/// higher role is kept longer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PieceRole {
    /// A spell in hand whose library search (CR 701.23a) can find a card the
    /// combo is missing.
    Tutor,
    /// A card outside the combo that its rehearsed win needed: the spell that
    /// spent what the combo made, or the permanent that did from the
    /// battlefield ([`Rehearsal::Wins`]).
    Payoff,
    /// One of the combo's own cards.
    Piece,
}

/// The deciding seat's live combos at one state, for the decisions that give
/// cards up: a cleanup discard, a dig or surveil, a sacrifice, the
/// cards bottomed after a mulligan. Built once per decision by
/// [`PursuitView::roles`].
///
/// It reads only what the seat may know (CR 406.3): its own cards, and of
/// those only the ones whose identity its own view shows
/// ([`engine::ai_support::visible_identity_test`]): its hand, its permanents,
/// and the library cards it is looking at. A card's role never depends on
/// where in the library a card sits, or on which of its hidden cards is
/// which: what may still be in the library is inferred from its deck list
/// ([`LibraryAccount`]), and a tutor is tested against that list's printed
/// cards ([`DeckProbe`]).
pub(crate) struct ComboRoles<'a> {
    state: &'a GameState,
    player: PlayerId,
    /// Cards of the live combos.
    pieces: Vec<&'a str>,
    /// Cards outside them that their wins needed.
    payoffs: Vec<&'a str>,
    /// Of both, the ones not in reach yet: what a tutor would fetch.
    missing: Vec<&'a str>,
    visible: Box<dyn Fn(ObjectId) -> bool + 'a>,
    /// The missing cards' printed definitions, staged once on first use.
    probe: std::cell::OnceCell<Option<DeckProbe>>,
}

impl ComboRoles<'_> {
    /// The role of `object` for one of the seat's live combos, if it has one.
    /// Only the seat's own cards have roles: its permanents, and the cards it
    /// owns elsewhere. A card of another player's, or one whose identity the
    /// seat cannot see, has none.
    pub(crate) fn of(&self, object: ObjectId) -> Option<PieceRole> {
        let card = self.state.objects.get(&object)?;
        let own = match card.zone {
            Zone::Battlefield => card.controller == self.player,
            _ => card.owner == self.player,
        };
        if !own || !(self.visible)(object) {
            return None;
        }
        let named = |names: &[&str]| {
            names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&card.name))
        };
        if named(&self.pieces) {
            return Some(PieceRole::Piece);
        }
        if named(&self.payoffs) {
            return Some(PieceRole::Payoff);
        }
        // CR 701.25a: a tutor in the library is one the seat is looking at now
        // (a surveil or a dig), so it can still be kept.
        let can_be_cast_later = matches!(card.zone, Zone::Hand | Zone::Library);
        (can_be_cast_later && !self.finds(card).is_empty()).then_some(PieceRole::Tutor)
    }

    /// The missing cards `card`'s library search (CR 701.23a) can find, tested
    /// against the printed cards of the seat's deck list ([`DeckProbe`]): what
    /// makes it a tutor.
    pub(super) fn finds(&self, card: &GameObject) -> Vec<&str> {
        if self.missing.is_empty() {
            return Vec::new();
        }
        let filters = library_search_filters(card);
        if filters.is_empty() {
            return Vec::new();
        }
        let probe = self
            .probe
            .get_or_init(|| DeckProbe::new(self.state, self.player, self.missing.iter().copied()));
        let Some(probe) = probe.as_ref() else {
            return Vec::new();
        };
        self.missing
            .iter()
            .copied()
            .filter(|name| probe.finds(card.id, &filters, name))
            .collect()
    }
}

/// The filters of the searches `card` makes of its caster's own library when
/// it resolves as a spell (CR 701.23a) and then delivers the card it found
/// where the caster can use it: what a tutor fetches for its caster. Every
/// search of the spell counts, a later one too (Increasing Ambition: "If this
/// spell was cast from a graveyard, instead search your library for two
/// cards"). A search of another player's library (Praetor's Grasp: "Search
/// target opponent's library for a card") finds nothing of the caster's; a
/// search that only reveals the card and shuffles it back (Grim Reminder) or
/// puts it into a graveyard (CR 404.1: Entomb) delivers nothing a combo can be
/// cast from.
pub(crate) fn library_search_filters(card: &GameObject) -> Vec<&TargetFilter> {
    own_library_searches(card)
        .map(|(filter, _)| filter)
        .collect()
}

/// The zones `card`'s tutoring searches ([`library_search_filters`]) move the
/// card they found into out of the library ([`search_deliveries`]), one of
/// each.
pub(super) fn library_search_deliveries(card: &GameObject) -> Vec<Zone> {
    let mut zones: Vec<Zone> = Vec::new();
    for zone in own_library_searches(card).flat_map(|(_, zones)| zones) {
        if !zones.contains(&zone) {
            zones.push(zone);
        }
    }
    zones
}

/// Each search of its caster's own library `card` makes when it resolves as a
/// spell that delivers what it found ([`library_search_filters`]), with the
/// zones it moves that card into out of the library.
fn own_library_searches(card: &GameObject) -> impl Iterator<Item = (&TargetFilter, Vec<Zone>)> {
    let mut pending: Vec<&AbilityDefinition> = card
        .abilities
        .iter()
        .filter(|ability| ability.kind == AbilityKind::Spell)
        .collect();
    std::iter::from_fn(move || {
        while let Some(ability) = pending.pop() {
            pending.extend(ability.sub_ability.as_deref());
            pending.extend(ability.else_ability.as_deref());
            if let Effect::SearchLibrary {
                filter,
                target_player,
                ..
            } = &*ability.effect
            {
                if searches_own_library(target_player.as_ref()) {
                    let zones = search_deliveries(ability);
                    if !zones.is_empty() {
                        return Some((filter, zones));
                    }
                }
            }
        }
        None
    })
}

/// Whether a search's player binding is its caster's own library: no binding,
/// or the controller (CR 701.23a: "search your library").
fn searches_own_library(target_player: Option<&TargetFilter>) -> bool {
    matches!(target_player, None | Some(TargetFilter::Controller))
}

/// The zones a search moves the card it found into out of the library, on the
/// branches that deliver it where its caster can play it. Empty when the search
/// delivers nothing.
///
/// - A search that splits what it found between two zones (CR 608.2c: Final
///   Parting, "Put one into your hand and the other into your graveyard") lets
///   the searcher choose which card goes where, so it delivers one when either
///   zone is a hand or the battlefield.
/// - Otherwise the found card is followed through the instructions after the
///   search ([`follows_to_use`]). It is delivered by a move of that card into a
///   hand or onto the battlefield (including from where an earlier step parked
///   it), a cast of it from where it was put (Beseech the Mirror exiles the
///   card, then casts it or, if it isn't cast, puts it into the hand), or a move
///   of it onto the top of the library, where the next draw takes it (CR 121.1:
///   Vampiric Tutor). A search that only reveals the card and shuffles it back
///   (Grim Reminder), or puts it into a graveyard or exile and no further,
///   delivers nothing; nor does a later move or cast of some other card.
///
/// The zones returned are a hand or the battlefield where the card is moved
/// there at once, the zone an earlier step parked it in (Beseech the Mirror's
/// exile), the stack for a card cast straight from the library, and the library
/// itself for a card put on top of it.
fn search_deliveries(search: &AbilityDefinition) -> Vec<Zone> {
    if let Effect::SearchLibrary {
        split: Some(split), ..
    } = &*search.effect
    {
        return [split.primary_destination, split.rest_destination]
            .into_iter()
            .filter(|zone| usable_zone(*zone))
            .collect();
    }
    let found = FoundCard {
        zone: Zone::Library,
        left_library_to: Zone::Library,
        bound: true,
        tracked: None,
    };
    let mut zones = Vec::new();
    if let Some(next) = search.sub_ability.as_deref() {
        follows_to_use(next, found, &mut zones);
    }
    zones
}

/// A zone a card can be played or used from once it is there: a hand, or the
/// battlefield.
fn usable_zone(zone: Zone) -> bool {
    matches!(zone, Zone::Hand | Zone::Battlefield)
}

/// Where a search's found card is, as the instructions after the search
/// resolve in order (CR 608.2c).
#[derive(Debug, Clone, Copy)]
struct FoundCard {
    /// The zone it is in.
    zone: Zone,
    /// The zone it was first moved into out of the library; the library while
    /// it has not left.
    left_library_to: Zone,
    /// Whether "it" in the next instruction is still the found card: no
    /// instruction since chose objects of its own.
    bound: bool,
    /// Whether a move of the chain put the found card into the resolution's
    /// tracked set, and the producer action it was stamped with
    /// ([`engine::ai_support::this_way_cause`]): `Some(Some(Exiled))` once it
    /// was exiled this way. `None` while it is not a member.
    tracked: Option<Option<ThisWayCause>>,
}

impl FoundCard {
    /// "it", "that card": the object the search bound for what follows.
    fn named_by(self, target: &TargetFilter) -> bool {
        self.bound
            && matches!(
                target,
                TargetFilter::Any
                    | TargetFilter::ParentTarget
                    | TargetFilter::ParentTargetSlot { .. }
            )
    }

    /// CR 608.2c: "the exiled card", "those cards": a reference to the
    /// resolution's own tracked set (the parser's sentinel id 0, which the
    /// resolver binds to the chain's set) that the found card is a member of,
    /// with the producer action it was stamped with where the reference names
    /// one (`caused_by`). A named set of some other resolution is not this one.
    fn in_set(self, target: &TargetFilter) -> bool {
        let Some(cause) = self.tracked else {
            return false;
        };
        match target {
            TargetFilter::TrackedSet { id } => id.0 == 0,
            TargetFilter::TrackedSetFiltered { id, caused_by, .. } => {
                id.0 == 0 && caused_by.is_none_or(|wanted| cause == Some(wanted))
            }
            _ => false,
        }
    }

    /// The card after `effect` moved it to `destination`: it is there, and a
    /// member of the tracked set with the producer action `effect` stamps.
    fn moved(self, effect: &Effect, destination: Zone) -> Self {
        Self {
            zone: destination,
            left_library_to: self.delivered_to(destination),
            tracked: Some(engine::ai_support::this_way_cause(effect)),
            ..self
        }
    }

    /// The zone the card went into out of the library, once a move takes it
    /// from where it is to `destination`.
    fn delivered_to(self, destination: Zone) -> Zone {
        if self.zone == Zone::Library {
            destination
        } else {
            self.left_library_to
        }
    }
}

/// The zones `ability`, or an instruction after it on any branch, delivers the
/// found card from ([`search_deliveries`]), the card standing as `found` says
/// when `ability` starts, added to `zones`. `ability`'s continuation follows it
/// with the card as `ability` left it; the branch an "if you don't" or
/// "otherwise" takes runs instead of `ability`, so it starts with the card as
/// `ability` found it.
fn follows_to_use(ability: &AbilityDefinition, found: FoundCard, zones: &mut Vec<Zone>) {
    let from_where_it_is = |origin: &Option<Zone>| origin.is_none_or(|zone| zone == found.zone);
    let mut after = Some(found);
    match &*ability.effect {
        Effect::ChangeZone {
            origin,
            destination,
            target,
            ..
        } if found.named_by(target) && from_where_it_is(origin) => {
            if usable_zone(*destination) {
                zones.push(found.delivered_to(*destination));
                after = None;
            } else {
                after = Some(found.moved(&ability.effect, *destination));
            }
        }
        Effect::ChangeZoneAll {
            origin,
            destination,
            target,
            ..
        } if found.in_set(target) && from_where_it_is(origin) => {
            if usable_zone(*destination) {
                zones.push(found.delivered_to(*destination));
                after = None;
            } else {
                after = Some(found.moved(&ability.effect, *destination));
            }
        }
        Effect::CastFromZone { target, .. } if found.named_by(target) || found.in_set(target) => {
            zones.push(found.delivered_to(Zone::Stack));
            after = None;
        }
        Effect::PutAtLibraryPosition {
            target,
            position: LibraryPosition::Top,
            ..
        } if found.named_by(target) && found.zone == Zone::Library => {
            zones.push(Zone::Library);
            after = None;
        }
        // A later search binds what follows it to the cards it finds
        // ([`library_search_filters`] asks about those). Only the branch that
        // skips it, where it is done "instead" on a condition, goes on with
        // this card (Increasing Ambition).
        Effect::SearchLibrary { .. } => {
            if ability.condition.is_some() {
                if let Some(skipped) = ability.else_ability.as_deref() {
                    follows_to_use(skipped, found, zones);
                }
            }
            return;
        }
        _ => {}
    }
    if let Some(mut after) = after {
        // An instruction that chooses objects of its own rebinds "it".
        let chooses_own = engine::types::ability::extract_target_filter_from_effect(
            &ability.effect,
        )
        .is_some_and(|target| {
            !target.is_context_ref() && !found.named_by(target) && !found.in_set(target)
        });
        if chooses_own {
            after.bound = false;
        }
        if let Some(next) = ability.sub_ability.as_deref() {
            follows_to_use(next, after, zones);
        }
    }
    if let Some(otherwise) = ability.else_ability.as_deref() {
        follows_to_use(otherwise, found, zones);
    }
}

/// The printed definitions of some of `player`'s deck-list cards, each staged
/// in its library on a copy of the game, for asking whether a library search
/// could find that card (CR 701.23a). Built from the registered deck pool
/// (CR 401.1: the deck a player starts with is its library), never from a live
/// object: a live copy may be hidden, or its characteristics changed by an
/// effect (Song of the Dryads), and either would make the answer depend on
/// something the seat does not know.
pub(super) struct DeckProbe {
    state: GameState,
    /// By lowercased name, the staged card.
    cards: Vec<(String, ObjectId)>,
}

impl DeckProbe {
    /// `None` when `player` has no registered deck list.
    pub(super) fn new<'n>(
        state: &GameState,
        player: PlayerId,
        names: impl Iterator<Item = &'n str>,
    ) -> Option<Self> {
        let pool = state.deck_pool_of(player)?;
        let mut probe = state.clone();
        let mut cards = Vec::new();
        for name in names {
            if let Some(entry) =
                deck_entries(pool).find(|entry| entry.card.name.eq_ignore_ascii_case(name))
            {
                let id = engine::game::deck_loading::create_object_from_card_face(
                    &mut probe,
                    &entry.card,
                    player,
                );
                cards.push((name.to_lowercase(), id));
            }
        }
        Some(Self {
            state: probe,
            cards,
        })
    }

    /// Whether a search by `source` with one of `filters` could find the
    /// deck-list card named `name`.
    pub(super) fn finds(&self, source: ObjectId, filters: &[&TargetFilter], name: &str) -> bool {
        let Some((_, card)) = self
            .cards
            .iter()
            .find(|(staged, _)| staged.eq_ignore_ascii_case(name))
        else {
            return false;
        };
        let filter_ctx = FilterContext::from_source(&self.state, source);
        search_finds(&self.state, &filter_ctx, filters, *card)
    }
}

/// The cards of `player`'s registered deck list, one per entry.
pub(super) fn deck_faces(state: &GameState, player: PlayerId) -> impl Iterator<Item = &CardFace> {
    state
        .deck_pool_of(player)
        .into_iter()
        .flat_map(deck_entries)
        .map(|entry| &entry.card)
}

/// The entries of `pool`'s deck list: its main deck and its commander.
fn deck_entries(pool: &PlayerDeckPool) -> impl Iterator<Item = &DeckEntry> {
    pool.current_main
        .iter()
        .chain(pool.current_commander.iter())
}

/// What `player` holds at one position, for asking which cards each of its
/// combos is missing there ([`Self::missing`]): the names of the cards in its
/// reach and what may still be in its library ([`LibraryAccount`]). Neither
/// depends on the combo, so both are built once for every combo asked about,
/// the account only when a combo is missing a card.
pub(super) struct Reach<'s> {
    state: &'s GameState,
    player: PlayerId,
    /// The cards the seat could not see where it began deciding
    /// ([`RootSight`]), when the position is one a search reached from there.
    unseen: Option<&'s HashSet<ObjectId>>,
    names: Vec<&'s str>,
    account: std::cell::OnceCell<Option<LibraryAccount<'s>>>,
}

impl<'s> Reach<'s> {
    /// `player` at `state`. `None` when it has no registered deck list
    /// (CR 401.1), so it cannot infer what is left to find and pursues nothing.
    ///
    /// `unseen`, when given, names the cards the seat could not see when it
    /// began deciding ([`RootSight`]): at a position a search reached from
    /// there, each of them counts by where it is, never by what it is, though
    /// the search's copy of the game shows it.
    pub(super) fn new(
        state: &'s GameState,
        player: PlayerId,
        unseen: Option<&'s HashSet<ObjectId>>,
    ) -> Option<Self> {
        state.deck_pool_of(player)?;
        Some(Self {
            state,
            player,
            unseen,
            names: in_reach(state, player, unseen),
            account: std::cell::OnceCell::new(),
        })
    }

    /// The cards of `combo`, its `with` and its `setup` that the seat does not
    /// have in reach, if every one of them may still be in the library to be
    /// found ([`LibraryAccount`]); empty once every card is in reach. `None`
    /// when the combo is not pursued: a card it is missing cannot be in its
    /// library (it sees every copy elsewhere, and one in the graveyard or exile
    /// cannot be cast from there).
    pub(super) fn missing<'c>(&self, combo: &'c PursuedCombo) -> Option<Vec<&'c str>> {
        self.missing_besides(combo, None)
    }

    /// [`Self::missing`], with the card named `present` (lowercased) counted as
    /// in reach wherever it is.
    pub(super) fn missing_besides<'c>(
        &self,
        combo: &'c PursuedCombo,
        present: Option<&str>,
    ) -> Option<Vec<&'c str>> {
        let missing: Vec<&str> = combo
            .cards()
            .filter(|card| present.is_none_or(|present| card.to_lowercase() != present))
            .filter(|card| {
                let card = card.to_lowercase();
                !self.names.iter().any(|name| name.to_lowercase() == card)
            })
            .collect();
        if missing.is_empty() {
            return Some(missing);
        }
        let account = self
            .account
            .get_or_init(|| {
                let sight = match self.unseen {
                    Some(unseen) => Sight::with_blind(self.state, self.player, unseen),
                    None => Sight::new(self.state, self.player),
                };
                LibraryAccount::new(self.state, self.player, &sight)
            })
            .as_ref()?;
        account.may_hold_all(&missing).then_some(missing)
    }
}

/// What `player` sees of cards' identities, by
/// [`engine::ai_support::visible_identity_test`], built only when a card is not
/// plainly visible: a face-up card in a public zone (CR 400.2) and a card in
/// its own hand (CR 402.3) are.
pub(crate) struct Sight<'a> {
    state: &'a GameState,
    player: PlayerId,
    test: std::cell::OnceCell<Box<dyn Fn(ObjectId) -> bool>>,
    /// Cards the seat is not to see however `state` shows them: the ones it
    /// could not see where it began deciding ([`Reach`]).
    blind: Option<&'a HashSet<ObjectId>>,
}

impl<'a> Sight<'a> {
    pub(crate) fn new(state: &'a GameState, player: PlayerId) -> Self {
        Self {
            state,
            player,
            test: std::cell::OnceCell::new(),
            blind: None,
        }
    }

    /// `player` at a position a search reached, blind to `blind`: the cards it
    /// could not see where it began deciding ([`RootSight`]), however the
    /// search's copy of the game shows them now.
    pub(crate) fn with_blind(
        state: &'a GameState,
        player: PlayerId,
        blind: &'a HashSet<ObjectId>,
    ) -> Self {
        Self {
            blind: Some(blind),
            ..Self::new(state, player)
        }
    }

    pub(crate) fn state(&self) -> &'a GameState {
        self.state
    }

    pub(crate) fn sees(&self, object: &GameObject) -> bool {
        if self.blind.is_some_and(|blind| blind.contains(&object.id)) {
            return false;
        }
        let public = matches!(
            object.zone,
            Zone::Graveyard | Zone::Battlefield | Zone::Stack | Zone::Exile | Zone::Command
        );
        if public && !object.face_down {
            return true;
        }
        if object.zone == Zone::Hand
            && self.state.players[self.player.0 as usize]
                .hand
                .contains(&object.id)
        {
            return true;
        }
        let test = self.test.get_or_init(|| {
            Box::new(engine::ai_support::visible_identity_test(
                self.state,
                self.player,
            ))
        });
        test(object.id)
    }
}

/// What `player` can infer of the cards that may still be in its library: its
/// registered deck list (CR 401.1: a player's deck becomes its library), less
/// every copy it sees outside the library. The one authority for it: whether a
/// combo is still pursued, and what a rehearsal may stage from the library.
///
/// - Only cards it sees count (CR 400.2, CR 406.3, CR 708.5). A card it cannot
///   see (in another player's hand, exiled face down, a face-down permanent)
///   leaves the count untouched, so the answer is the same whichever card it
///   is. A face-down card it may look at counts as unseen too: its face-down
///   characteristics are not the card's.
/// - A card counts as the card it is printed as, never as what it currently
///   looks like: a Sculpting Steel copying a Basalt Monolith (CR 707.2) is a
///   Sculpting Steel. Tokens and cast copies are no deck card (CR 111.1,
///   CR 707.10).
/// - The library is the pool's: where a format shares one pile (Dandân), the
///   pile's deck list is the pool's holder's, and a card of the pool any seat
///   shows counts against it, whoever owns it.
/// - A card the account cannot place anywhere the seat sees can be in the
///   library only in a library card the seat does not see: one it knows is
///   there needs none, and every other needs one of its own. Where the seat
///   sees every card of its library (the top revealed, nothing under it), a
///   card it cannot see elsewhere is not there.
pub(crate) struct LibraryAccount<'a> {
    pool: &'a PlayerDeckPool,
    /// The face-up cards of the pool the seat sees outside the library.
    seen: Vec<&'a GameObject>,
    /// The library cards the seat sees (a revealed top card, one it looked at).
    in_library: Vec<&'a GameObject>,
    /// How many library cards it does not see.
    unknown_slots: usize,
    /// How many cards of the pool outside the library it does not see (in a
    /// hidden zone, face down, or moved there unseen by a line): any of them
    /// may be any card the library could hold.
    unseen_elsewhere: usize,
}

/// CR 701.17a + CR 603.2 + CR 614.6: proof that no card that may be in the
/// seat's library notices being milled ([`LibraryAccount::mill_proof`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MillProof(());

impl<'a> LibraryAccount<'a> {
    /// `None` when `player` has no registered deck list.
    pub(crate) fn new(state: &'a GameState, player: PlayerId, sight: &Sight<'a>) -> Option<Self> {
        let pool = state.deck_pool_of(player)?;
        let seen = state
            .objects
            .values()
            .filter(|object| {
                object.zone != Zone::Library
                    && object.is_represented_by_a_card()
                    && !object.face_down
                    && state
                        .deck_pool_of(object.owner)
                        .is_some_and(|owners| owners.player == pool.player)
            })
            .filter(|object| sight.sees(object))
            .collect();
        let unseen_elsewhere = state
            .objects
            .values()
            .filter(|object| {
                object.zone != Zone::Library
                    && object.is_represented_by_a_card()
                    && state
                        .deck_pool_of(object.owner)
                        .is_some_and(|owners| owners.player == pool.player)
                    && !sight.sees(object)
            })
            .count();
        let (in_library, unknown): (Vec<&GameObject>, Vec<&GameObject>) = state
            .library_of(player)
            .iter()
            .filter_map(|id| state.objects.get(id))
            .filter(|object| object.zone == Zone::Library)
            .partition(|object| sight.sees(object));
        // A card the seat could not see where it began deciding stays an
        // unknown card wherever a line moves it (a draw): it may be any card
        // the library could hold, so drawing it neither finds a missing card
        // nor rules one out.
        let moved_unseen = sight.blind.map_or(0, |blind| {
            blind
                .iter()
                .filter_map(|id| state.objects.get(id))
                .filter(|object| {
                    object.zone != Zone::Library
                        && object.owner == player
                        && object.is_represented_by_a_card()
                })
                .count()
        });
        Some(Self {
            pool,
            seen,
            in_library,
            unknown_slots: unknown.len() + moved_unseen,
            unseen_elsewhere,
        })
    }

    /// How many cards named `name` are surely in the library, whichever unseen
    /// card is which: the deck list's copies the seat does not see outside it,
    /// less one for each card outside it the seat does not see, which may be
    /// one of them (a card exiled face down counts as unknown).
    pub(crate) fn certain_in_library(&self, name: &str) -> u32 {
        self.remaining_named(name)
            .saturating_sub(u32::try_from(self.unseen_elsewhere).unwrap_or(u32::MAX))
    }

    /// How many cards named `name` the seat sees nowhere: neither outside the
    /// library nor in it. Each is an unseen library card or an unseen card
    /// elsewhere (one milled unseen, one exiled face down), whichever order
    /// the library was in.
    pub(crate) fn unseen_named(&self, name: &str) -> u32 {
        self.remaining_named(name)
            .saturating_sub(u32::try_from(self.known_in_library(name)).unwrap_or(u32::MAX))
    }

    /// CR 701.17a + CR 603.2 + CR 614.6: whether milling the library is
    /// unobserved by the cards milled, whichever card is where: every card
    /// the deck list may still hold in a library card the seat does not see,
    /// and every library card it does see, leaves the library inertly
    /// ([`engine::ai_support::face_departs_library_inertly`]: no self-mill
    /// trigger like Gaea's Blessing's, no graveyard replacement). Where the
    /// seat sees every library card, only those are read. `None` when any
    /// card fails, or a library card it sees is no card of the deck list.
    pub(crate) fn mill_proof(&self, state: &GameState) -> Option<MillProof> {
        let inert = |face: &CardFace| engine::ai_support::face_departs_library_inertly(state, face);
        if self.unknown_slots > 0 && !self.stock().faces().all(inert) {
            return None;
        }
        for object in &self.in_library {
            let entry = deck_entries(self.pool).find(|entry| is_printed(object, &entry.card))?;
            if !inert(&entry.card) {
                return None;
            }
        }
        Some(MillProof(()))
    }

    /// Whether every card of `names` (distinct cards the seat is missing) may
    /// be in the library at once: each one the seat sees there is, and the
    /// others need an unknown library card each.
    pub(crate) fn may_hold_all(&self, names: &[&str]) -> bool {
        let mut unknown_needed = 0;
        for name in names {
            let known = self.known_in_library(name);
            if known > 0 {
                continue;
            }
            if self.remaining_named(name) == 0 {
                return false;
            }
            unknown_needed += 1;
        }
        unknown_needed <= self.unknown_slots
    }

    /// How many library cards the seat sees are printed as a card named `name`.
    fn known_in_library(&self, name: &str) -> usize {
        self.in_library
            .iter()
            .filter(|object| {
                deck_entries(self.pool).any(|entry| {
                    entry.card.name.eq_ignore_ascii_case(name) && is_printed(object, &entry.card)
                })
            })
            .count()
    }

    /// How many cards named `name` may still be in the library.
    pub(crate) fn remaining_named(&self, name: &str) -> u32 {
        let entries: Vec<&DeckEntry> = deck_entries(self.pool)
            .filter(|entry| entry.card.name.eq_ignore_ascii_case(name))
            .collect();
        let listed: u32 = entries.iter().map(|entry| entry.count).sum();
        let seen = self
            .seen
            .iter()
            .filter(|object| entries.iter().any(|entry| is_printed(object, &entry.card)))
            .count();
        listed.saturating_sub(u32::try_from(seen).unwrap_or(u32::MAX))
    }

    /// The deck list's cards that may still be in the library, one printed card
    /// for each name with how many, in deck-list order.
    fn stock(&self) -> DeckStock {
        let mut cards: Vec<(CardFace, u32)> = Vec::new();
        for entry in deck_entries(self.pool) {
            if cards
                .iter()
                .any(|(face, _)| face.name.eq_ignore_ascii_case(&entry.card.name))
            {
                continue;
            }
            let remaining = self.remaining_named(&entry.card.name);
            if remaining > 0 {
                cards.push((entry.card.clone(), remaining));
            }
        }
        DeckStock { cards }
    }

    /// CR 401.1 + CR 201.2a + CR 709.4a: whether no two cards can share a name
    /// among `others` and the cards that may be in the library, whichever
    /// unseen card is which: the library cards the seat sees, and for each one
    /// it does not see, any card of [`Self::stock`] not placed elsewhere.
    /// Names are compared as the engine compares them
    /// ([`engine::game::filter::some_two_share_a_name`]).
    ///
    /// Fails closed when the game has no card database to read a card's other
    /// face from, when a card's other face cannot be told, and when the library
    /// holds more unseen cards than the deck list leaves for it.
    pub(crate) fn rules_out_two_of_a_name(
        &self,
        state: &GameState,
        others: &[&GameObject],
    ) -> bool {
        let Some(db) = state.card_db.as_ref() else {
            return false;
        };
        let mut stock = self.stock();
        for object in &self.in_library {
            stock.remove_printed(object);
        }
        let unseen = self.unknown_slots;
        let candidates: u32 = stock.cards.iter().map(|(_, count)| *count).sum();
        if usize::try_from(candidates).unwrap_or(usize::MAX) < unseen {
            return false;
        }
        // One stand-in object per name a card may bring to the library: a name
        // that may be there twice is two stand-ins, so it matches itself.
        let mut stand_ins: Vec<GameObject> = Vec::new();
        for (face, count) in &stock.cards {
            let copies = usize::try_from(*count).unwrap_or(usize::MAX).min(unseen);
            if copies == 0 {
                continue;
            }
            let Some(names) = card_names(db, face) else {
                return false;
            };
            for name in names {
                for _ in 0..copies {
                    stand_ins.push(GameObject::new(
                        ObjectId(0),
                        CardId(0),
                        self.pool.player,
                        name.clone(),
                        Zone::Exile,
                    ));
                }
            }
        }
        let objects: Vec<&GameObject> = stand_ins
            .iter()
            .chain(self.in_library.iter().copied())
            .chain(others.iter().copied())
            .collect();
        !engine::game::filter::some_two_share_a_name(&objects)
    }
}

/// CR 201.2a + CR 709.4a: every name the card printed as `face` may have
/// outside the battlefield and the stack: its own, and its other face's where
/// it has one. A split card has both halves' names; a double-faced card only
/// its front face's, so this may name one too many, never one too few. `None`
/// when the card has another face the database cannot tell apart.
fn card_names(db: &CardDatabase, face: &CardFace) -> Option<Vec<String>> {
    let mut names = vec![face.name.clone()];
    let oracle_id = face.scryfall_oracle_id.clone().or_else(|| {
        db.get_face_by_name(&face.name)
            .and_then(|known| known.scryfall_oracle_id.clone())
    });
    let Some(oracle_id) = oracle_id else {
        // A card the database does not know has no other face to read.
        return Some(names);
    };
    match db.get_layout_kind(&oracle_id) {
        None | Some(LayoutKind::Single) => Some(names),
        Some(_) => {
            let other = db.get_other_face_by_printed_ref(&PrintedCardRef {
                oracle_id,
                face_name: face.name.clone(),
            })?;
            names.push(other.name.clone());
            Some(names)
        }
    }
}

/// Whether `object` is printed as the card `face`: its own card, whatever a copy
/// effect (CR 707.2) makes it look like. By Oracle id where both carry one, else
/// by printed name.
fn is_printed(object: &GameObject, face: &CardFace) -> bool {
    match (&object.base_printed_ref, &face.scryfall_oracle_id) {
        (Some(printed), Some(oracle_id)) => printed.oracle_id == *oracle_id,
        _ => {
            let printed_name = if object.base_name.is_empty() {
                &object.name
            } else {
                &object.base_name
            };
            printed_name.eq_ignore_ascii_case(&face.name)
        }
    }
}

/// The deck-list cards a rehearsal may still stage from the library
/// ([`LibraryAccount::stock`]), taken one at a time.
struct DeckStock {
    cards: Vec<(CardFace, u32)>,
}

impl DeckStock {
    /// One printed card that `wanted` accepts, the first in deck-list order,
    /// if one is left.
    fn take(&mut self, wanted: impl Fn(&CardFace) -> bool) -> Option<CardFace> {
        let (face, count) = self
            .cards
            .iter_mut()
            .find(|(face, count)| *count > 0 && wanted(face))?;
        *count -= 1;
        Some(face.clone())
    }

    /// Return a card [`Self::take`] took that was not printed after all.
    fn put_back(&mut self, face: &CardFace) {
        if let Some((_, count)) = self
            .cards
            .iter_mut()
            .find(|(card, _)| card.name == face.name)
        {
            *count += 1;
        }
    }

    /// Take out the card `object` is printed as: it is accounted for.
    fn remove_printed(&mut self, object: &GameObject) {
        if let Some((_, count)) = self
            .cards
            .iter_mut()
            .find(|(face, count)| *count > 0 && is_printed(object, face))
        {
            *count -= 1;
        }
    }

    /// The cards left, one of each name.
    fn faces(&self) -> impl Iterator<Item = &CardFace> {
        self.cards
            .iter()
            .filter(|(_, count)| *count > 0)
            .map(|(face, _)| face)
    }
}

/// Whether a library search with one of `filters`, made by the source of
/// `filter_ctx`, could find `card` (CR 701.23a).
fn search_finds(
    state: &GameState,
    filter_ctx: &FilterContext<'_>,
    filters: &[&TargetFilter],
    card: ObjectId,
) -> bool {
    filters
        .iter()
        .any(|filter| matches_target_filter(state, card, filter, filter_ctx))
}

/// The names of the cards `player` can play with now: on the battlefield under
/// its control, or in its hand or the command zone. A card of `unseen`
/// ([`Reach`]) is no card of any name.
fn in_reach<'s>(
    state: &'s GameState,
    player: PlayerId,
    unseen: Option<&HashSet<ObjectId>>,
) -> Vec<&'s str> {
    state.players[player.0 as usize]
        .hand
        .iter()
        .chain(state.battlefield.iter())
        .chain(state.command_zone.iter())
        .filter(|id| unseen.is_none_or(|unseen| !unseen.contains(id)))
        .filter_map(|id| state.objects.get(id))
        .filter(|object| reachable(object, player))
        .map(|object| object.name.as_str())
        .collect()
}

/// Whether `object` is where `player` can play with it now: on the battlefield
/// under its control, or in its hand or the command zone.
pub(super) fn reachable(object: &GameObject, player: PlayerId) -> bool {
    match object.zone {
        Zone::Battlefield => object.controller == player,
        Zone::Hand | Zone::Command => object.owner == player,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use engine::game::zones::create_object;
    use engine::types::identifiers::CardId;

    use super::*;

    const P0: PlayerId = PlayerId(0);
    const P1: PlayerId = PlayerId(1);

    fn card(state: &mut GameState, id: u64, owner: PlayerId, name: &str, zone: Zone) -> ObjectId {
        create_object(state, CardId(id), owner, name.to_string(), zone)
    }

    fn combo(id: &str, cards: &[&str]) -> CatalogCombo {
        CatalogCombo {
            id: id.to_string(),
            cards: cards.iter().map(|card| card.to_string()).collect(),
        }
    }

    fn wins(with: &[&str], cast: &[&str]) -> Rehearsal {
        Rehearsal::Wins {
            with: with.iter().map(|card| card.to_string()).collect(),
            cast: cast.iter().map(|card| card.to_string()).collect(),
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        }
    }

    /// Basalt Monolith + Power Artifact's rehearsed win: the loop makes colorless mana without
    /// bound, and Walking Ballista, cast for X from it, +1/+1 counters it shoots.
    fn mana_wins() -> Rehearsal {
        Rehearsal::Wins {
            with: vec!["Walking Ballista".to_string()],
            cast: vec!["Power Artifact".to_string()],
            setup: Vec::new(),
            makes: vec![
                AxisKey::Mana,
                AxisKey::Counter(
                    engine::analysis::CounterClass::Plus1Plus1,
                    engine::analysis::ObjectClass::Creature,
                ),
            ],
            finish: Vec::new(),
        }
    }

    /// The view answers for the seat it was built for, and only for a combo a
    /// rehearsal won with: a combo shown not to win is not pursued. Asked about
    /// another seat, it knows nothing: that seat's rehearsals are its own
    /// (CR 401.2, CR 402.3), even where they are live.
    #[test]
    fn the_view_answers_for_its_own_seats_rehearsed_wins() {
        let mut state = GameState::new_two_player(42);
        card(&mut state, 1, P0, "Engine", Zone::Battlefield);
        card(&mut state, 2, P0, "Spark", Zone::Library);
        card(&mut state, 3, P0, "Sink", Zone::Hand);
        card(&mut state, 4, P0, "Other Piece", Zone::Library);
        card(&mut state, 5, P1, "Rival", Zone::Battlefield);
        card(&mut state, 6, P1, "Rival Piece", Zone::Library);
        crate::test_support::register_deck_lists(&mut state, None);
        let session = AiSession::from_game(&state)
            .with_combos(
                P0,
                vec![
                    combo("won", &["Engine", "Spark"]),
                    combo("lost", &["Engine", "Other Piece"]),
                ],
            )
            .with_rehearsals(
                P0,
                [
                    ("won".to_string(), wins(&["Sink"], &["Spark"])),
                    ("lost".to_string(), Rehearsal::NoWin),
                ],
            )
            .with_combos(P1, vec![combo("rival", &["Rival", "Rival Piece"])])
            .with_rehearsals(P1, [("rival".to_string(), wins(&[], &["Rival Piece"]))]);
        let view = PursuitView::of(&session, P0);

        let wanted = view.wanted(&state, P0);
        assert_eq!(wanted.get("spark"), Some(&1.0));
        assert_eq!(wanted.len(), 1, "{wanted:?}");
        assert!(view.holds(&state, P0, "Sink"));
        assert!(view.holds(&state, P0, "SPARK"));
        assert!(!view.holds(&state, P0, "Engine"));
        assert!(!view.holds(&state, P0, "Other Piece"));

        // P0's view knows nothing of P1's live combo; P1's own view does.
        assert!(view.wanted(&state, P1).is_empty());
        assert!(!view.holds(&state, P1, "Rival Piece"));
        let rival = PursuitView::of(&session, P1);
        assert_eq!(rival.wanted(&state, P1).get("rival piece"), Some(&1.0));
        assert!(rival.holds(&state, P1, "Rival Piece"));
        assert!(rival.wanted(&state, P0).is_empty());
        assert!(!rival.holds(&state, P0, "Sink"));

        assert!(PursuitView::of(&AiSession::from_game(&state), P0)
            .wanted(&state, P0)
            .is_empty());
    }

    /// A payoff the rehearsal set out on the battlefield ahead of the loop is a card the seat
    /// looks for, beside the combo's own, and keeps where it gives cards up; it is never held
    /// back from being cast, since it has to be in play before the line runs.
    #[test]
    fn a_setup_payoff_is_looked_for_and_kept_but_not_held() {
        let at = |drain_zone: Zone| {
            let mut state = GameState::new_two_player(42);
            card(&mut state, 1, P0, "Engine", Zone::Battlefield);
            card(&mut state, 2, P0, "Spark", Zone::Hand);
            let drain = card(&mut state, 3, P0, "Drain", drain_zone);
            card(&mut state, 4, P0, "Filler", Zone::Library);
            crate::test_support::register_deck_lists(&mut state, None);
            (state, drain)
        };
        let won = Rehearsal::Wins {
            with: Vec::new(),
            cast: vec!["Spark".to_string()],
            setup: vec!["Drain".to_string()],
            makes: Vec::new(),
            finish: Vec::new(),
        };
        let (state, _) = at(Zone::Library);
        let session = AiSession::from_game(&state)
            .with_combos(P0, vec![combo("won", &["Engine", "Spark"])])
            .with_rehearsals(P0, [("won".to_string(), won)]);
        let view = PursuitView::of(&session, P0);

        let wanted = view.wanted(&state, P0);
        assert_eq!(wanted.get("drain"), Some(&1.0), "{wanted:?}");
        assert!(view.holds(&state, P0, "Spark"));
        assert!(!view.holds(&state, P0, "Drain"));

        let (drawn, drain) = at(Zone::Hand);
        assert!(view.wanted(&drawn, P0).is_empty());
        assert!(!view.holds(&drawn, P0, "Drain"));
        let roles = view.roles(&drawn).expect("the combo is live");
        assert_eq!(roles.of(drain), Some(PieceRole::Payoff));
    }

    /// The roles a give-up decision reads: one of the seat's own cards it can see is a piece
    /// or the payoff of a live combo. A card in its library it is not looking at shows no
    /// name (CR 401.2), another player's card has no role whatever its name, and once a piece
    /// is gone where it cannot be cast from, the combo has no roles at all.
    #[test]
    fn roles_answer_for_the_seats_own_visible_cards_of_a_live_combo() {
        let mut state = GameState::new_two_player(42);
        let engine = card(&mut state, 1, P0, "Engine", Zone::Hand);
        let spark = card(&mut state, 2, P0, "Spark", Zone::Library);
        let sink = card(&mut state, 3, P0, "Sink", Zone::Battlefield);
        let other = card(&mut state, 4, P0, "Other", Zone::Hand);
        let rival_engine = card(&mut state, 5, P1, "Engine", Zone::Battlefield);
        crate::test_support::register_deck_lists(&mut state, None);
        let session = AiSession::from_game(&state)
            .with_combos(P0, vec![combo("won", &["Engine", "Spark"])])
            .with_rehearsals(P0, [("won".to_string(), wins(&["Sink"], &[]))]);
        let view = PursuitView::of(&session, P0);

        let roles = view.roles(&state).expect("the combo is live");
        assert_eq!(roles.of(engine), Some(PieceRole::Piece));
        assert_eq!(roles.of(sink), Some(PieceRole::Payoff));
        assert_eq!(roles.of(other), None);
        assert_eq!(
            roles.of(spark),
            None,
            "a library card the seat is not looking at"
        );
        assert_eq!(roles.of(rival_engine), None, "another player's card");

        // Without a rehearsed win, and once a piece is in exile, nothing has a role.
        assert!(PursuitView::of(&AiSession::from_game(&state), P0)
            .roles(&state)
            .is_none());
        let mut gone = state.clone();
        gone.objects.get_mut(&spark).unwrap().zone = Zone::Exile;
        assert!(view.roles(&gone).is_none());
    }

    /// P0's session for the real-card tests: the Basalt Monolith + Power Artifact combo,
    /// rehearsed to a win with Walking Ballista.
    fn mana_combo_session(state: &GameState) -> AiSession {
        AiSession::from_game(state)
            .with_combos(
                P0,
                vec![combo("mana", &["Basalt Monolith", "Power Artifact"])],
            )
            .with_rehearsals(
                P0,
                [(
                    "mana".to_string(),
                    wins(&["Walking Ballista"], &["Power Artifact"]),
                )],
            )
    }

    /// The roles of `cards` at `state` for P0's rehearsed combo; `None` when it is not live.
    fn roles_of<const N: usize>(
        state: &GameState,
        cards: [ObjectId; N],
    ) -> Option<[Option<PieceRole>; N]> {
        let session = mana_combo_session(state);
        let view = PursuitView::of(&session, P0);
        let roles = view.roles(state)?;
        Some(cards.map(|card| roles.of(card)))
    }

    /// The real-card board of the hidden-identity test. P0 holds Power Artifact, Walking
    /// Ballista, Demonic Tutor ("Search your library for a card, put that card into your hand,
    /// then shuffle."), Praetor's Grasp ("Search target opponent's library for a card and exile
    /// it face down. ..."), Grim Reminder ("Search your library for a nonland card and
    /// reveal it. ... Then shuffle.") and Beseech the Mirror ("Search your library for a card,
    /// exile it face down, then shuffle. If this spell was bargained, you may cast the exiled
    /// card ... Put the exiled card into your hand if it wasn't cast this way.") and Final Parting
    /// ("Search your library for two cards. Put one into your hand and the other into your
    /// graveyard. Then shuffle."), so Basalt Monolith is the one card its combo is missing. Of its Basalt Monolith and a Swamp, one is in its library and the other was
    /// exiled face down by another player's effect (CR 406.3), which P0 cannot look at.
    /// `basalt_exiled` says which. Returns the state and Power Artifact, Demonic Tutor,
    /// Praetor's Grasp, Grim Reminder, Beseech the Mirror and Final Parting.
    fn hidden_identity_board(basalt_exiled: bool) -> (GameState, [ObjectId; 6]) {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        let artifact = scenario.add_real_card(P0, "Power Artifact", Zone::Hand, db);
        scenario.add_real_card(P0, "Walking Ballista", Zone::Hand, db);
        let tutor = scenario.add_real_card(P0, "Demonic Tutor", Zone::Hand, db);
        let grasp = scenario.add_real_card(P0, "Praetor's Grasp", Zone::Hand, db);
        let reminder = scenario.add_real_card(P0, "Grim Reminder", Zone::Hand, db);
        let beseech = scenario.add_real_card(P0, "Beseech the Mirror", Zone::Hand, db);
        let parting = scenario.add_real_card(P0, "Final Parting", Zone::Hand, db);
        let (exiled, kept) = if basalt_exiled {
            ("Basalt Monolith", "Swamp")
        } else {
            ("Swamp", "Basalt Monolith")
        };
        scenario.add_real_card(P0, kept, Zone::Library, db);
        let face_down = scenario.add_real_card(P0, exiled, Zone::Exile, db);
        for _ in 0..3 {
            scenario.add_real_card(P1, "Swamp", Zone::Library, db);
        }
        let mut state = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut state, Some(db));
        state.objects.get_mut(&face_down).unwrap().face_down = true;
        assert!(
            !engine::ai_support::visible_identity_test(&state, P0)(face_down),
            "fixture premise: P0 cannot see the face-down card"
        );
        (state, [artifact, tutor, grasp, reminder, beseech, parting])
    }

    /// CR 401.1 + CR 406.3: P0 infers what may still be in its library from its deck list
    /// and the cards it sees; it never reads which of its hidden cards is which. Whether the
    /// face-down exiled card is its only Basalt Monolith or a Swamp, the combo may still be
    /// found, so every card's role and what the seat wants are the same in both.
    ///
    /// Only a search that delivers the found card counts as a tutor: Demonic Tutor puts it in
    /// hand, Beseech the Mirror casts it or puts it in hand on its other branch, and Final
    /// Parting splits what it finds (CR 608.2c), the seat choosing the card that goes to its
    /// hand; Praetor's Grasp searches an opponent's library, and Grim Reminder only reveals the
    /// card and shuffles it back.
    #[test]
    fn roles_do_not_depend_on_which_hidden_card_is_which() {
        let answers: Vec<_> = [true, false]
            .into_iter()
            .map(|basalt_exiled| {
                let (state, cards) = hidden_identity_board(basalt_exiled);
                let session = mana_combo_session(&state);
                let view = PursuitView::of(&session, P0);
                let mut wanted: Vec<_> = view.wanted(&state, P0).into_iter().collect();
                wanted.sort_by(|a, b| a.0.cmp(&b.0));
                (roles_of(&state, cards), wanted)
            })
            .collect();
        assert_eq!(answers[0], answers[1]);
        assert_eq!(
            answers[0].0,
            Some([
                Some(PieceRole::Piece),
                Some(PieceRole::Tutor),
                None,
                None,
                Some(PieceRole::Tutor),
                Some(PieceRole::Tutor)
            ])
        );
        assert_eq!(answers[0].1, vec![("basalt monolith".to_string(), 1.0)]);
    }

    /// CR 401.1: a tutor is tested against the printed card of the seat's deck list, never a
    /// live copy. P0's deck list has two Basalt Monoliths and its combo is missing one. The
    /// older is on the battlefield under P1's control (Confiscate: "You control enchanted
    /// permanent."), made a land by Song of the Dryads ("Enchanted permanent is a colorless
    /// Forest land."): P0 sees it, and it is no artifact. The other was exiled face down by
    /// P1's effect, which P0 cannot look at (CR 406.3), so for all P0 can tell it may still be
    /// in its library (CR 401.2), though no Basalt is. Fabricate ("Search your library for an
    /// artifact card, ..., put it into your hand") can find the deck list's printed Basalt, so it
    /// is a tutor: neither live copy could say so.
    #[test]
    fn a_tutor_is_tested_against_the_deck_lists_printed_card() {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        let stolen = scenario.add_real_card(P0, "Basalt Monolith", Zone::Battlefield, db);
        // Staged off the battlefield, then put on it attached to the Basalt (an Aura enters
        // with its host chosen, which the fixture builder cannot answer).
        let confiscate = scenario.add_real_card(P1, "Confiscate", Zone::Exile, db);
        let song = scenario.add_real_card(P1, "Song of the Dryads", Zone::Exile, db);
        scenario.add_real_card(P0, "Power Artifact", Zone::Hand, db);
        scenario.add_real_card(P0, "Walking Ballista", Zone::Hand, db);
        let fabricate = scenario.add_real_card(P0, "Fabricate", Zone::Hand, db);
        let exiled = scenario.add_real_card(P0, "Basalt Monolith", Zone::Exile, db);
        scenario.add_real_card(P0, "Swamp", Zone::Library, db);
        let mut state = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut state, Some(db));
        for aura in [confiscate, song] {
            state.exile.retain(|id| *id != aura);
            state.battlefield.push_back(aura);
            state.objects.get_mut(&aura).unwrap().zone = Zone::Battlefield;
            engine::game::effects::attach::attach_to(&mut state, aura, stolen);
        }
        let face_down = state.objects.get_mut(&exiled).unwrap();
        face_down.face_down = true;
        face_down.controller = P1;
        engine::game::layers::evaluate_layers(&mut state);
        let live = &state.objects[&stolen];
        assert!(
            live.controller == P1 && !live.card_types.core_types.contains(&CoreType::Artifact),
            "fixture premise: P1 controls the older Basalt, which is no longer an artifact"
        );
        assert!(
            !engine::ai_support::visible_identity_test(&state, P0)(exiled)
                && !state
                    .library_of(P0)
                    .iter()
                    .any(|id| state.objects[id].name == "Basalt Monolith"),
            "fixture premise: P0 cannot see the exiled Basalt, and none is in its library"
        );
        assert_eq!(
            roles_of(&state, [fabricate]),
            Some([Some(PieceRole::Tutor)])
        );
    }

    /// CR 401.2 + CR 401.3: the library a rehearsal plays on has the real library's size, which
    /// any player may count, and its cards are the deck list's that may still be there, each
    /// once; which card sits where never depends on the library's hidden order. P0 holds Power
    /// Artifact; its library holds Basalt Monolith, Walking Ballista, two Islands and a Swamp,
    /// in one order or the reverse.
    #[test]
    fn a_rehearsals_library_is_the_deck_lists_and_keeps_its_size() {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        let db = crate::test_support::shared_integration_card_db();
        let library = |reversed: bool| {
            let mut cards = vec![
                "Basalt Monolith",
                "Walking Ballista",
                "Island",
                "Island",
                "Swamp",
            ];
            if reversed {
                cards.reverse();
            }
            let mut scenario = GameScenario::new();
            scenario.add_real_card(P0, "Power Artifact", Zone::Hand, db);
            for card in cards {
                scenario.add_real_card(P0, card, Zone::Library, db);
            }
            let mut state = scenario.build().state().clone();
            crate::test_support::register_deck_lists(&mut state, Some(db));
            let combo = CatalogCombo {
                id: "mana".to_string(),
                cards: vec!["Basalt Monolith".to_string(), "Power Artifact".to_string()],
            };
            let base = PracticeBase::new(&state, P0, &combo).expect("the seat knows its deck");
            let names: Vec<String> = base
                .game
                .library_of(P0)
                .iter()
                .map(|id| base.game.objects[id].name.clone())
                .collect();
            (state.library_of(P0).len(), names)
        };
        let (size, names) = library(false);
        assert_eq!(library(true), (size, names.clone()));
        assert_eq!(names.len(), size);
        let mut sorted = names;
        sorted.sort();
        assert_eq!(
            sorted,
            [
                "Basalt Monolith",
                "Island",
                "Island",
                "Swamp",
                "Walking Ballista"
            ]
        );
    }

    /// CR 401.1 + CR 707.2: a card counts against the deck list as the card it is printed as.
    /// P0's deck list has one Basalt Monolith, in its library, and one Sculpting Steel ("You may
    /// have this artifact enter as a copy of any artifact on the battlefield."), which entered
    /// as a copy of P1's Basalt and which P1 then took (Confiscate). The Steel is named Basalt
    /// Monolith now, and P0 sees it; it is still P0's Sculpting Steel, so P0's own Basalt may
    /// still be in its library and its combo is still pursued.
    #[test]
    fn a_copy_does_not_use_up_the_deck_lists_count_of_what_it_copies() {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        let steel = scenario.add_real_card(P0, "Sculpting Steel", Zone::Hand, db);
        for _ in 0..3 {
            scenario.add_real_card(P0, "Wastes", Zone::Battlefield, db);
        }
        let model = scenario.add_real_card(P1, "Basalt Monolith", Zone::Battlefield, db);
        let confiscate = scenario.add_real_card(P1, "Confiscate", Zone::Exile, db);
        scenario.add_real_card(P0, "Power Artifact", Zone::Hand, db);
        scenario.add_real_card(P0, "Walking Ballista", Zone::Hand, db);
        scenario.add_real_card(P0, "Basalt Monolith", Zone::Library, db);
        let mut runner = scenario.build();
        crate::test_support::register_deck_lists(runner.state_mut(), Some(db));
        runner.cast(steel).replacement_choice(0).resolve();
        runner
            .act(engine::types::actions::GameAction::ChooseTarget {
                target: Some(engine::types::ability::TargetRef::Object(model)),
            })
            .expect("Sculpting Steel copies P1's Basalt Monolith");
        let mut state = runner.state().clone();
        state.exile.retain(|id| *id != confiscate);
        state.battlefield.push_back(confiscate);
        state.objects.get_mut(&confiscate).unwrap().zone = Zone::Battlefield;
        engine::game::effects::attach::attach_to(&mut state, confiscate, steel);
        engine::game::layers::evaluate_layers(&mut state);
        let copy = &state.objects[&steel];
        assert!(
            copy.zone == Zone::Battlefield
                && copy.controller == P1
                && copy.owner == P0
                && copy.name == "Basalt Monolith",
            "fixture premise: P1 controls P0's Sculpting Steel, a copy of a Basalt Monolith"
        );
        let session = mana_combo_session(&state);
        let view = PursuitView::of(&session, P0);
        let wanted: Vec<_> = view.wanted(&state, P0).into_iter().collect();
        assert_eq!(wanted, vec![("basalt monolith".to_string(), 1.0)]);
    }

    /// CR 401.1: without its deck list a seat cannot say what is left to find, so it pursues
    /// nothing, even a combo whose every card it has in reach: it holds nothing back for it.
    #[test]
    fn a_seat_without_its_deck_list_pursues_nothing() {
        let mut state = GameState::new_two_player(42);
        card(&mut state, 1, P0, "Engine", Zone::Battlefield);
        card(&mut state, 2, P0, "Spark", Zone::Hand);
        let session = AiSession::from_game(&state)
            .with_combos(P0, vec![combo("won", &["Engine", "Spark"])])
            .with_rehearsals(P0, [("won".to_string(), wins(&[], &["Spark"]))]);
        let view = PursuitView::of(&session, P0);
        assert!(!view.holds(&state, P0, "Spark"));
        assert!(view.roles(&state).is_none());

        crate::test_support::register_deck_lists(&mut state, None);
        assert!(
            view.holds(&state, P0, "Spark"),
            "control: with its deck list"
        );
        assert!(view.roles(&state).is_some());
    }

    /// CR 400.1 + CR 401.1: in a game with one shared library (Dandân) the pile's deck list is
    /// its pool holder's, and a card of the pile counts against it whichever seat shows it. P0
    /// holds the pool; each seat has Engine on the battlefield and is missing Spark, whose one
    /// copy is in the pile. Once the other seat's Spark is in its graveyard, neither seat pursues
    /// the combo.
    #[test]
    fn a_shared_pile_counts_every_seats_cards_against_its_deck_list() {
        use engine::game::deck_loading::DeckEntry;
        use engine::types::format::FormatConfig;
        let mut state = GameState::new(FormatConfig::dandan(), 2, 42);
        let entry = |name: &str, count| DeckEntry {
            card: CardFace {
                name: name.to_string(),
                ..Default::default()
            },
            count,
        };
        state.deck_pools.push(PlayerDeckPool {
            player: P0,
            current_main: std::sync::Arc::new(vec![
                entry("Engine", 2),
                entry("Spark", 1),
                entry("Island", 1),
            ]),
            ..Default::default()
        });
        card(&mut state, 1, P0, "Engine", Zone::Battlefield);
        card(&mut state, 2, P1, "Engine", Zone::Battlefield);
        // A pile card neither seat sees, so the pile has room for a Spark.
        card(&mut state, 4, P0, "Island", Zone::Library);
        let spark = card(&mut state, 3, P0, "Spark", Zone::Library);
        let session = AiSession::from_game(&state)
            .with_combos(P0, vec![combo("won", &["Engine", "Spark"])])
            .with_rehearsals(P0, [("won".to_string(), wins(&[], &[]))])
            .with_combos(P1, vec![combo("won", &["Engine", "Spark"])])
            .with_rehearsals(P1, [("won".to_string(), wins(&[], &[]))]);
        let wants_spark = |state: &GameState, seat: PlayerId| {
            PursuitView::of(&session, seat)
                .wanted(state, seat)
                .contains_key("spark")
        };
        assert!(wants_spark(&state, P0) && wants_spark(&state, P1));

        for (owner, other) in [(P0, P1), (P1, P0)] {
            let mut shown = state.clone();
            shown.library_of_mut(P0).retain(|id| *id != spark);
            let object = shown.objects.get_mut(&spark).unwrap();
            object.owner = owner;
            object.zone = Zone::Graveyard;
            shown.graveyard_of_mut(owner).push_back(spark);
            assert!(
                !wants_spark(&shown, other),
                "{owner:?}'s Spark in its graveyard is the pile's last"
            );
        }
    }

    /// CR 705.1 + CR 701.24a: no player knows the game's next random result. The position a
    /// rehearsal starts from holds none of the game's generator: two games whose generators
    /// differ give positions whose generators draw alike.
    #[test]
    fn a_known_position_holds_no_random_state() {
        let next_draws = |seed: u64| {
            let mut state = GameState::new_two_player(seed);
            state.rng = engine::types::game_state::GameRng::seed_from_u64(seed);
            let _ = state
                .rng
                .draw(engine::types::game_state::RandomDraw::Outcome);
            let mut known = engine::ai_support::known_position(&state, P0);
            let generator = known
                .rng
                .draw(engine::types::game_state::RandomDraw::Outcome);
            (
                rand::RngCore::next_u64(generator),
                known.rng.outcome_draws(),
                known.rng_seed,
            )
        };
        assert_eq!(next_draws(1), next_draws(2));
    }

    /// The payoff the seat sees is tried before any guess. P0 holds Basalt Monolith and Power
    /// Artifact, with six Islands out; Courser of Kruphix ("Play with the top card of your
    /// library revealed.") shows its library's one card, Walking Ballista. Six X spells of its
    /// deck list whose names sort before the Ballista's were exiled face down by another
    /// player's effect, which P0 cannot look at (CR 406.3): for all P0 knows they may be in its
    /// library, but it has no library card it does not see to hold one. They take no payoff
    /// place, and the rehearsal wins with the Ballista.
    #[test]
    fn a_seen_payoff_is_tried_before_guesses_the_library_has_no_room_for() {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::game_state::{LoopDetectionMode, WaitingFor};
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        scenario.add_real_card(P0, "Courser of Kruphix", Zone::Battlefield, db);
        for _ in 0..6 {
            scenario.add_real_card(P0, "Island", Zone::Battlefield, db);
        }
        scenario.add_real_card(P0, "Basalt Monolith", Zone::Hand, db);
        scenario.add_real_card(P0, "Power Artifact", Zone::Hand, db);
        let ballista = scenario.add_real_card(P0, "Walking Ballista", Zone::Library, db);
        let guesses: Vec<ObjectId> = [
            "Banefire",
            "Blaze",
            "Bond of Agony",
            "Braingeyser",
            "Consume Spirit",
            "Crackle with Power",
        ]
        .into_iter()
        .map(|name| scenario.add_real_card(P0, name, Zone::Exile, db))
        .collect();
        for _ in 0..3 {
            scenario.add_real_card(P1, "Island", Zone::Library, db);
        }
        let mut state = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut state, Some(db));
        for id in &guesses {
            state.objects.get_mut(id).unwrap().face_down = true;
        }
        state.loop_detection = LoopDetectionMode::Interactive;
        state.active_player = P0;
        state.priority_player = P0;
        state.waiting_for = WaitingFor::Priority { player: P0 };
        engine::game::derived::sync_continuous_reveals(&mut state);
        let sees = engine::ai_support::visible_identity_test(&state, P0);
        assert!(
            state.library_of(P0).len() == 1
                && sees(ballista)
                && guesses.iter().all(|id| !sees(*id)),
            "fixture premise: P0 sees its one library card, the Ballista, and none of the six"
        );
        let combo = CatalogCombo {
            id: "mana".to_string(),
            cards: vec!["Basalt Monolith".to_string(), "Power Artifact".to_string()],
        };
        assert_eq!(rehearse(&state, P0, &combo), Some(mana_wins()));
    }

    /// CR 903.3 + CR 903.9b + CR 401.2: P1's commander, Krark, the Thumbless, went into P1's
    /// library or hand (P1 declined to put it into the command zone), where P0 cannot follow
    /// it. Whether it sits on top of P1's library, at its bottom, or in P1's hand, P0's
    /// rehearsal shows the same thing, and the position it starts from marks no card P0 cannot
    /// see as a commander: not by the flag, nor by a record the game keys by that card (its
    /// casts from the command zone, the combat damage it dealt). P0's own commander in the
    /// command zone, which every player sees, keeps its designation.
    #[test]
    fn a_known_position_marks_no_hidden_card_as_a_commander() {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::game_state::{CommanderDamageEntry, LoopDetectionMode, WaitingFor};
        let db = crate::test_support::shared_integration_card_db();
        let combo = CatalogCombo {
            id: "mana".to_string(),
            cards: vec!["Basalt Monolith".to_string(), "Power Artifact".to_string()],
        };
        let rehearsed = |where_krark: &str| {
            let mut scenario = GameScenario::new();
            scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
            let heliod = scenario.add_real_card(P0, "Heliod, Sun-Crowned", Zone::Command, db);
            scenario.add_real_card(P0, "Basalt Monolith", Zone::Hand, db);
            scenario.add_real_card(P0, "Power Artifact", Zone::Hand, db);
            scenario.add_real_card(P0, "Walking Ballista", Zone::Library, db);
            for _ in 0..4 {
                scenario.add_real_card(P0, "Island", Zone::Library, db);
            }
            let krark_zone = if where_krark == "hand" {
                Zone::Hand
            } else {
                Zone::Library
            };
            let krark = scenario.add_real_card(P1, "Krark, the Thumbless", krark_zone, db);
            for _ in 0..3 {
                scenario.add_real_card(P1, "Island", Zone::Library, db);
            }
            let mut state = scenario.build().state().clone();
            crate::test_support::register_deck_lists(&mut state, Some(db));
            if where_krark == "bottom" {
                let library = state.library_of_mut(P1);
                library.retain(|id| *id != krark);
                library.push_back(krark);
            } else if where_krark == "top" {
                let library = state.library_of_mut(P1);
                library.retain(|id| *id != krark);
                library.push_front(krark);
            }
            for commander in [heliod, krark] {
                state.objects.get_mut(&commander).unwrap().is_commander = true;
            }
            state.commander_cast_count.insert(krark, 1);
            state.commander_cast_owners.insert(krark, P1);
            state.commander_damage.push(CommanderDamageEntry {
                player: P0,
                commander: krark,
                damage: 5,
            });
            state.loop_detection = LoopDetectionMode::Interactive;
            state.active_player = P0;
            state.priority_player = P0;
            state.waiting_for = WaitingFor::Priority { player: P0 };

            let sees = engine::ai_support::visible_identity_test(&state, P0);
            assert!(
                !sees(krark),
                "fixture premise: P0 cannot see P1's commander"
            );
            let known = engine::ai_support::known_position(&state, P0);
            let blank_commanders: Vec<ObjectId> = known
                .objects
                .values()
                .filter(|object| !sees(object.id) && object.is_commander)
                .map(|object| object.id)
                .collect();
            assert!(
                blank_commanders.is_empty(),
                "{where_krark}: {blank_commanders:?}"
            );
            assert!(
                !known.commander_cast_count.contains_key(&krark)
                    && !known.commander_cast_owners.contains_key(&krark)
                    && known
                        .commander_damage
                        .iter()
                        .all(|entry| entry.commander != krark),
                "{where_krark}: a record keyed by the hidden commander"
            );
            assert!(
                known.objects[&heliod].is_commander,
                "P0's own commander keeps its designation"
            );
            rehearse(&state, P0, &combo)
        };
        let outcomes: Vec<_> = ["top", "bottom", "hand"]
            .into_iter()
            .map(rehearsed)
            .collect();
        assert!(
            outcomes.iter().all(|outcome| *outcome == outcomes[0]),
            "{outcomes:?}"
        );
        assert_eq!(outcomes[0], Some(mana_wins()));
    }

    /// A search whose continuation is `continuation` (JSON, as the parser writes it), for
    /// the tutor-follower tests.
    fn search_then(continuation: serde_json::Value) -> AbilityDefinition {
        serde_json::from_value(serde_json::json!({
            "kind": "Spell",
            "effect": {
                "type": "SearchLibrary",
                "filter": {"type": "Typed", "type_filters": ["Card"]},
                "count": {"type": "Fixed", "value": 1}
            },
            "sub_ability": continuation
        }))
        .expect("a well-formed ability")
    }

    /// A spell instruction moving "it" from `origin` to `destination`.
    fn move_it(origin: &str, destination: &str) -> serde_json::Value {
        serde_json::json!({
            "kind": "Spell",
            "effect": {
                "type": "ChangeZone",
                "origin": origin,
                "destination": destination,
                "target": {"type": "Any"}
            }
        })
    }

    /// CR 608.2c: "if [a condition], exile it; otherwise, put it into your hand". The branch
    /// that runs instead of the exile finds the card where the search left it, in the library,
    /// and puts it into the hand: that delivers it.
    #[test]
    fn the_branch_taken_instead_starts_where_the_card_was() {
        let mut exile = move_it("Library", "Exile");
        exile["condition"] = serde_json::json!({"type": "AdditionalCostPaid"});
        exile["else_ability"] = move_it("Library", "Hand");
        assert!(!search_deliveries(&search_then(exile)).is_empty());
        // Control: without the branch, exiling it delivers nothing.
        assert!(search_deliveries(&search_then(move_it("Library", "Exile"))).is_empty());
    }

    /// CR 608.2c: a cast "of the card exiled this way" reads the resolution's tracked set as
    /// the resolver binds it: the chain's own set (the sentinel id 0), and of its members only
    /// those stamped with the producer action the reference names. The found card put into the
    /// graveyard is no card exiled this way, and a set some other resolution named is not this
    /// resolution's; the found card exiled this way is.
    #[test]
    fn a_cast_from_a_tracked_set_delivers_only_a_set_holding_the_found_card() {
        let cast_from = |id: u64| {
            serde_json::json!({
                "kind": "Spell",
                "effect": {
                    "type": "CastFromZone",
                    "target": {
                        "type": "TrackedSetFiltered",
                        "id": id,
                        "filter": {"type": "Any"},
                        "caused_by": "Exiled"
                    },
                    "without_paying_mana_cost": true,
                    "mode": "Cast",
                    "driver": "DuringResolution"
                }
            })
        };
        let then = |moved: serde_json::Value, cast: serde_json::Value| {
            let mut moved = moved;
            moved["sub_ability"] = cast;
            search_then(moved)
        };
        assert!(search_deliveries(&then(move_it("Library", "Graveyard"), cast_from(0))).is_empty());
        assert!(search_deliveries(&then(move_it("Library", "Exile"), cast_from(7))).is_empty());
        assert!(!search_deliveries(&then(move_it("Library", "Exile"), cast_from(0))).is_empty());
    }

    /// CR 401.2 + CR 401.3: a card the seat cannot place anywhere it sees can be in its library
    /// only in a library card it does not see. P0's only Basalt Monolith was exiled face down by
    /// another player's effect, which P0 cannot look at (CR 406.3). While its one library card
    /// is face down to it, the Basalt may be there and the combo is pursued; once that card is
    /// revealed (an Island), the Basalt cannot be in the library and nothing is pursued.
    #[test]
    fn a_card_may_be_in_the_library_only_in_a_card_the_seat_does_not_see() {
        let mut state = GameState::new_two_player(42);
        card(&mut state, 1, P0, "Engine", Zone::Battlefield);
        let island = card(&mut state, 2, P0, "Island", Zone::Library);
        let exiled = card(&mut state, 3, P0, "Spark", Zone::Exile);
        state.objects.get_mut(&exiled).unwrap().face_down = true;
        crate::test_support::register_deck_lists(&mut state, None);
        let session = AiSession::from_game(&state)
            .with_combos(P0, vec![combo("won", &["Engine", "Spark"])])
            .with_rehearsals(P0, [("won".to_string(), wins(&[], &["Spark"]))]);
        let view = PursuitView::of(&session, P0);
        assert!(
            view.wanted(&state, P0).contains_key("spark"),
            "control: the library card is face down to P0"
        );

        let mut revealed = state.clone();
        revealed.revealed_cards.insert(island);
        assert!(
            engine::ai_support::visible_identity_test(&revealed, P0)(island),
            "fixture premise: P0 sees its one library card"
        );
        assert!(view.wanted(&revealed, P0).is_empty());
        assert!(view.roles(&revealed).is_none());
    }

    /// The X spell that spends what a combo makes may be a library card the seat sees. P0 holds
    /// Basalt Monolith and Power Artifact; Courser of Kruphix ("Play with the top card of your
    /// library revealed.") shows its only Walking Ballista on top of its library, Islands under
    /// it. The rehearsal sets the Ballista out as the payoff and wins with it.
    #[test]
    fn a_rehearsal_uses_a_payoff_the_seat_sees_in_its_library() {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::game_state::{LoopDetectionMode, WaitingFor};
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        scenario.add_real_card(P0, "Courser of Kruphix", Zone::Battlefield, db);
        scenario.add_real_card(P0, "Basalt Monolith", Zone::Hand, db);
        scenario.add_real_card(P0, "Power Artifact", Zone::Hand, db);
        let ballista = scenario.add_real_card(P0, "Walking Ballista", Zone::Library, db);
        for _ in 0..4 {
            scenario.add_real_card(P0, "Island", Zone::Library, db);
        }
        for _ in 0..3 {
            scenario.add_real_card(P1, "Island", Zone::Library, db);
        }
        let mut state = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut state, Some(db));
        state.loop_detection = LoopDetectionMode::Interactive;
        state.active_player = P0;
        state.priority_player = P0;
        state.waiting_for = WaitingFor::Priority { player: P0 };
        engine::game::derived::sync_continuous_reveals(&mut state);
        assert!(
            state.library_of(P0).front() == Some(&ballista)
                && engine::ai_support::visible_identity_test(&state, P0)(ballista),
            "fixture premise: the Ballista is the revealed top card"
        );
        let combo = CatalogCombo {
            id: "mana".to_string(),
            cards: vec!["Basalt Monolith".to_string(), "Power Artifact".to_string()],
        };
        assert_eq!(rehearse(&state, P0, &combo), Some(mana_wins()));
    }

    /// The board for [`battlefield_payoffs`]: the Altar loop in P0's hand, Courser of Kruphix
    /// ("Play with the top card of your library revealed.") in play, `library` in P0's
    /// library (top first), `hand` beside the loop and `exiled` exiled face down by another
    /// player's effect (CR 406.3: P0 cannot see it). With `revealed`, the top card is shown.
    fn payoff_board(
        library: &[&str],
        hand: &[&str],
        exiled: &[&str],
        revealed: bool,
    ) -> (PracticeBase, CatalogCombo) {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        scenario.add_real_card(P0, "Courser of Kruphix", Zone::Battlefield, db);
        let cards = ["Phyrexian Altar", "Gravecrawler", "Walking Corpse"];
        for card in cards.iter().chain(hand) {
            scenario.add_real_card(P0, card, Zone::Hand, db);
        }
        for card in library {
            scenario.add_real_card(P0, card, Zone::Library, db);
        }
        let face_down: Vec<ObjectId> = exiled
            .iter()
            .map(|card| scenario.add_real_card(P0, card, Zone::Exile, db))
            .collect();
        let mut state = scenario.build().state().clone();
        for id in face_down {
            state.objects.get_mut(&id).unwrap().face_down = true;
        }
        crate::test_support::register_deck_lists(&mut state, Some(db));
        if revealed {
            engine::game::derived::sync_continuous_reveals(&mut state);
        }
        let combo = combo("altar", &cards);
        let base = PracticeBase::new(&state, P0, &combo).expect("the loop is in hand");
        (base, combo)
    }

    /// The names [`battlefield_payoffs`] tries for a loop that makes deaths, in order.
    fn death_payoffs(base: &PracticeBase, combo: &CatalogCombo) -> Vec<String> {
        let made = BTreeSet::from([AxisKey::Death]);
        battlefield_payoffs(base, P0, &combo.cards, &made, MAX_PAYOFFS)
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }

    /// CR 401.3 + CR 406.3: Zulaport Cutthroat is exiled face down, so P0 does not know where
    /// it is; it may be its one library card only while P0 does not see that card. Once the
    /// Island on top is revealed, every library card is one P0 sees, and the Zulaport is no
    /// payoff a rehearsal may set out.
    #[test]
    fn a_payoff_guess_takes_only_a_library_card_the_seat_does_not_see() {
        let (unseen, combo) = payoff_board(&["Island"], &[], &["Zulaport Cutthroat"], false);
        assert_eq!(death_payoffs(&unseen, &combo), vec!["Zulaport Cutthroat"]);
        let (seen, combo) = payoff_board(&["Island"], &[], &["Zulaport Cutthroat"], true);
        assert!(death_payoffs(&seen, &combo).is_empty());
    }

    /// A payoff the seat holds is tried before one it only guesses its library holds, whatever
    /// their names: Zulaport Cutthroat in hand goes ahead of Blood Artist in the library.
    #[test]
    fn a_payoff_the_seat_holds_is_tried_before_a_guess() {
        let (base, combo) = payoff_board(
            &["Island", "Blood Artist", "Island"],
            &["Zulaport Cutthroat"],
            &[],
            false,
        );
        assert_eq!(
            death_payoffs(&base, &combo),
            vec!["Zulaport Cutthroat", "Blood Artist"]
        );
    }

    /// The Altar loop (Phyrexian Altar, Gravecrawler, Walking Corpse) in P0's hand, `payoff`
    /// and Swamps in its library, P0 to act in its main phase with loop detection
    /// interactive: the loop wins only with the payoff set out ahead of it.
    fn altar_rehearsal_game(payoff: &str) -> GameState {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::game_state::{LoopDetectionMode, WaitingFor};
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        for card in ["Phyrexian Altar", "Gravecrawler", "Walking Corpse"] {
            scenario.add_real_card(P0, card, Zone::Hand, db);
        }
        scenario.add_real_card(P0, payoff, Zone::Library, db);
        for _ in 0..4 {
            scenario.add_real_card(P0, "Swamp", Zone::Library, db);
        }
        let mut state = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut state, Some(db));
        state.loop_detection = LoopDetectionMode::Interactive;
        state.active_player = P0;
        state.priority_player = P0;
        state.waiting_for = WaitingFor::Priority { player: P0 };
        state
    }

    /// CR 603.6a: the Altar loop casts Gravecrawler from the graveyard every lap, so Impact
    /// Tremors ("Whenever a creature you control enters, this enchantment deals 1 damage to
    /// each opponent.") spends it as well as a drain on deaths does. No ability of the combo
    /// makes a creature enter; the recast does.
    #[test]
    fn a_loop_that_recasts_a_creature_pays_off_on_entries() {
        let state = altar_rehearsal_game("Impact Tremors");
        let altar = combo(
            "altar",
            &["Phyrexian Altar", "Gravecrawler", "Walking Corpse"],
        );
        let rehearsed = rehearse(&state, P0, &altar);
        assert!(
            matches!(&rehearsed, Some(Rehearsal::Wins { setup, .. }) if setup == &["Impact Tremors"]),
            "{rehearsed:?}"
        );
        // Impact Tremors watches its controller's creatures enter; Soul Warden watches the
        // same, and gains life instead of ending the game.
        let state = altar_rehearsal_game("Soul Warden");
        assert_eq!(rehearse(&state, P0, &altar), Some(Rehearsal::NoWin));
    }

    /// A payoff pass the clock cuts off leaves main's answer standing: the Altar loop's own
    /// searches ran within the clock and found no win, so the combo is kept as not winning
    /// (as main kept it), not left to be rehearsed again every turn, and the seat's next
    /// rehearsal turns to its next combo. With the whole clock, the same rehearsal wins with
    /// Zulaport Cutthroat set out ahead of the loop.
    #[test]
    fn a_payoff_pass_the_clock_cuts_off_still_keeps_mains_answer() {
        let state = altar_rehearsal_game("Zulaport Cutthroat");
        let altar = combo(
            "altar",
            &["Phyrexian Altar", "Gravecrawler", "Walking Corpse"],
        );
        let mana = combo("mana", &["Basalt Monolith", "Power Artifact"]);
        let combos = vec![altar.clone(), mana];
        let session = AiSession::from_game(&state).with_combos(P0, combos.clone());

        let whole = rehearse_within(
            &state,
            P0,
            &altar,
            RehearsalClock::of(Deadline::none()),
            GAME_SET_OUT_PAYOFFS,
        )
        .expect("the loop can be rehearsed");
        assert!(
            matches!(&whole.outcome, Rehearsal::Wins { setup, .. } if setup == &["Zulaport Cutthroat"]),
            "{whole:?}"
        );

        let cut_off = RehearsalClock {
            searches: Deadline::none(),
            payoffs: Deadline::after(0),
            work: REHEARSAL_WORK,
        };
        keep_rehearsal(&state, P0, &session, &altar, cut_off);
        let known = session.combo_plans.read().unwrap()[&P0].known.clone();
        assert_eq!(known.get("altar"), Some(&Rehearsal::NoWin));

        let mut next_turn = state.clone();
        next_turn.turn_number += 1;
        let next = next_to_rehearse(&next_turn, P0, &session, &combos).map(|combo| &combo.id);
        assert_eq!(next.map(String::as_str), Some("mana"));
    }

    /// CR 608.2c: a search's continuation delivers the card it found only through an
    /// instruction that is about that card. A search that puts the card it found into the
    /// graveyard and then returns some other target card from there to its hand fetches nothing
    /// it chose; with the return about "it", the found card is delivered.
    #[test]
    fn a_later_move_delivers_only_the_card_the_search_found() {
        let spell = |returned: serde_json::Value| -> AbilityDefinition {
            serde_json::from_value(serde_json::json!({
                "kind": "Spell",
                "effect": {
                    "type": "SearchLibrary",
                    "filter": {"type": "Typed", "type_filters": ["Card"]},
                    "count": {"type": "Fixed", "value": 1}
                },
                "sub_ability": {
                    "kind": "Spell",
                    "effect": {
                        "type": "ChangeZone",
                        "origin": "Library",
                        "destination": "Graveyard",
                        "target": {"type": "Any"}
                    },
                    "sub_ability": {
                        "kind": "Spell",
                        "effect": {
                            "type": "ChangeZone",
                            "origin": "Graveyard",
                            "destination": "Hand",
                            "target": returned
                        }
                    }
                }
            }))
            .expect("a well-formed ability")
        };
        let other_card = serde_json::json!({"type": "Typed", "type_filters": ["Creature"]});
        assert!(search_deliveries(&spell(other_card)).is_empty());
        assert!(!search_deliveries(&spell(serde_json::json!({"type": "Any"}))).is_empty());
    }

    /// The view keeps names, not positions: a state where a piece went to the
    /// graveyard answers that the combo is no longer pursued, through the same
    /// view built before it went.
    #[test]
    fn the_view_reads_the_state_it_is_asked_about() {
        let mut state = GameState::new_two_player(42);
        card(&mut state, 1, P0, "Engine", Zone::Battlefield);
        let spark = card(&mut state, 2, P0, "Spark", Zone::Library);
        card(&mut state, 3, P0, "Sink", Zone::Library);
        crate::test_support::register_deck_lists(&mut state, None);
        let session = AiSession::from_game(&state)
            .with_combos(P0, vec![combo("won", &["Engine", "Spark"])])
            .with_rehearsals(P0, [("won".to_string(), wins(&["Sink"], &[]))]);
        let view = PursuitView::of(&session, P0);

        let wanted = view.wanted(&state, P0);
        assert_eq!(wanted.get("spark"), Some(&0.5));
        assert_eq!(wanted.get("sink"), Some(&0.5));
        assert!(view.holds(&state, P0, "Sink"));

        let mut gone = state.clone();
        gone.objects.get_mut(&spark).unwrap().zone = Zone::Graveyard;
        assert!(view.wanted(&gone, P0).is_empty());
        assert!(!view.holds(&gone, P0, "Sink"));

        // The state the view was built from still answers as before.
        assert_eq!(view.wanted(&state, P0), wanted);
    }

    /// P0's opening hand of the real `hand` cards, with `library` in its library and its deck
    /// list registered, and what that hand offers toward its rehearsed Basalt Monolith + Power
    /// Artifact win with Walking Ballista.
    fn mana_combo_hand_access(hand: &[&str], library: &[&str]) -> HandAccess {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        let cards: Vec<ObjectId> = hand
            .iter()
            .map(|name| scenario.add_real_card(P0, name, Zone::Hand, db))
            .collect();
        for name in library {
            scenario.add_real_card(P0, name, Zone::Library, db);
        }
        let mut state = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut state, Some(db));
        let session = mana_combo_session(&state);
        PursuitView::of(&session, P0).hand_access(&state, &cards)
    }

    /// Basalt Monolith in hand and Demonic Tutor ("Search your library for a card, put that
    /// card into your hand, then shuffle."), which can find either missing card: of the three
    /// cards the win needs, one is in hand, and the tutor stands in for one of the other two.
    #[test]
    fn a_tutor_stands_in_for_one_missing_card() {
        let access = mana_combo_hand_access(
            &["Basalt Monolith", "Demonic Tutor", "Swamp"],
            &["Power Artifact", "Walking Ballista", "Swamp"],
        );
        assert_eq!(
            access.best(),
            Some(ComboAccess {
                short: 1,
                size: 3,
                pieces_in_hand: 1,
                tutors_in_hand: 1,
            })
        );
        assert!(!access.has_no_access());
    }

    /// Two Fabricates ("Search your library for an artifact card, reveal it, put it into your
    /// hand, then shuffle.") can each find Walking Ballista, an artifact, and neither can find
    /// Power Artifact, an enchantment: together they stand in for one card, not two.
    #[test]
    fn two_tutors_that_find_only_the_same_card_count_once() {
        let access = mana_combo_hand_access(
            &["Basalt Monolith", "Fabricate", "Fabricate", "Island"],
            &["Power Artifact", "Walking Ballista", "Island"],
        );
        assert_eq!(
            access.best(),
            Some(ComboAccess {
                short: 1,
                size: 3,
                pieces_in_hand: 1,
                tutors_in_hand: 1,
            })
        );
    }

    /// With Basalt Monolith and Walking Ballista in hand, Power Artifact is the one missing
    /// card, and Fabricate cannot find an enchantment: it counts for nothing.
    #[test]
    fn a_tutor_that_cannot_find_the_missing_card_counts_for_nothing() {
        let access = mana_combo_hand_access(
            &["Basalt Monolith", "Walking Ballista", "Fabricate", "Island"],
            &["Power Artifact", "Island"],
        );
        assert_eq!(
            access.best(),
            Some(ComboAccess {
                short: 1,
                size: 3,
                pieces_in_hand: 2,
                tutors_in_hand: 0,
            })
        );
    }

    /// A hand with no card of the combo and only Mystical Tutor ("Search your library for an
    /// instant or sorcery card, reveal it, then shuffle and put that card on top.") has no
    /// access to it; without a rehearsed win the access is empty.
    #[test]
    fn a_hand_with_no_piece_and_no_tutor_that_finds_one_has_no_access() {
        let access = mana_combo_hand_access(
            &["Mystical Tutor", "Island", "Island"],
            &["Basalt Monolith", "Power Artifact", "Walking Ballista"],
        );
        assert!(access.has_no_access());
        assert_eq!(access.best().map(|best| best.short), Some(3));
        assert_eq!(
            access.best().map(|best| best.tutors_in_hand),
            Some(0),
            "Mystical Tutor finds instants and sorceries"
        );

        let mut state = GameState::new_two_player(42);
        let hand = [card(&mut state, 1, P0, "Basalt Monolith", Zone::Hand)];
        crate::test_support::register_deck_lists(&mut state, None);
        let unrehearsed = AiSession::from_game(&state).with_combos(
            P0,
            vec![combo("mana", &["Basalt Monolith", "Power Artifact"])],
        );
        assert_eq!(
            PursuitView::of(&unrehearsed, P0).hand_access(&state, &hand),
            HandAccess::NONE
        );
    }

    #[test]
    fn the_matching_counts_each_tutor_and_each_card_once() {
        // Tutor 0 finds cards 0 and 1, tutor 1 only card 0: both stand in, 0 for 1 and 1 for 0.
        assert_eq!(max_matching(&[vec![0, 1], vec![0]], 2), 2);
        assert_eq!(max_matching(&[vec![0], vec![0]], 2), 1);
        assert_eq!(max_matching(&[vec![], vec![1]], 2), 1);
        assert_eq!(max_matching(&[], 3), 0);
    }

    /// Whether P0's account rules out two cards of a name among `others` and
    /// its library of `library` (real cards, none of which it sees), over its
    /// registered deck list (CR 401.1), with `db` as the game's card database.
    fn rules_out_with(
        library: &[&str],
        db: engine::database::card_db::CardDbHandle,
        others: &[&str],
    ) -> bool {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        let fixture = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        for name in library {
            scenario.add_real_card(P0, name, Zone::Library, fixture);
        }
        let mut state = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut state, Some(fixture));
        state.card_db = Some(db);
        let others: Vec<GameObject> = (10_000..)
            .zip(others)
            .map(|(id, name)| {
                GameObject::new(ObjectId(id), CardId(id), P0, name.to_string(), Zone::Exile)
            })
            .collect();
        let others: Vec<&GameObject> = others.iter().collect();
        let sight = Sight::new(&state, P0);
        LibraryAccount::new(&state, P0, &sight)
            .expect("P0 has a deck list")
            .rules_out_two_of_a_name(&state, &others)
    }

    fn rules_out(library: &[&str], others: &[&str]) -> bool {
        rules_out_with(
            library,
            crate::test_support::shared_integration_card_db_handle(),
            others,
        )
    }

    /// CR 201.2a + CR 709.4a: a split card has both halves' names, so a Fire //
    /// Ice that may be in the library shares a name with an Ice, and with
    /// nothing named otherwise.
    #[test]
    fn a_split_card_in_the_library_has_both_halves_names() {
        assert!(!rules_out(&["Fire", "Peek"], &["Ice"]));
        assert!(!rules_out(&["Fire", "Peek"], &["Fire"]));
        assert!(rules_out(&["Fire", "Peek"], &["Lightning Bolt"]));
    }

    /// CR 712.8a + CR 715.4: outside the battlefield and the stack a modal
    /// double-faced card (Valakut Awakening // Valakut Stoneforge) and an
    /// adventurer card (Bonecrusher Giant // Stomp) have only their front
    /// face's name. The account counts the other face's name too: it may rule
    /// out one name too many, never one too few.
    #[test]
    fn a_card_with_another_face_counts_both_names() {
        for (front, other) in [
            ("Valakut Awakening", "Valakut Stoneforge"),
            ("Bonecrusher Giant", "Stomp"),
        ] {
            assert!(!rules_out(&[front, "Peek"], &[front]));
            assert!(!rules_out(&[front, "Peek"], &[other]));
            assert!(rules_out(&[front, "Peek"], &["Lightning Bolt"]));
        }
    }

    /// Names are compared as the engine compares them
    /// (`filter::some_two_share_a_name`), whatever their letters' case.
    #[test]
    fn names_differing_only_in_case_are_one_name() {
        assert!(!rules_out(&["Lightning Bolt"], &["LIGHTNING BOLT"]));
        assert!(!rules_out(&["Lightning Bolt"], &["lightning bolt"]));
        assert!(rules_out(&["Lightning Bolt"], &["Lightning Helix"]));
    }

    /// A card database that knows a card has another face but not that face's
    /// name cannot tell which names the card brings to the library, so the
    /// account rules out nothing. Reach: with the whole fixture it does.
    #[test]
    fn a_missing_other_face_rules_out_nothing() {
        let fixture = crate::test_support::shared_integration_card_db();
        let names = ["Valakut Awakening", "Peek", "Lightning Bolt"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let without_back = engine::database::card_db::CardDatabase::from_json_str(
            &fixture.export_subset_json(&names),
        )
        .expect("the subset loads");
        assert_eq!(
            without_back
                .get_face_by_name("Valakut Awakening")
                .map(|face| &face.name),
            Some(&"Valakut Awakening".to_string())
        );
        assert!(without_back
            .get_face_by_name("Valakut Stoneforge")
            .is_none());
        let library = ["Valakut Awakening", "Peek"];
        let handle =
            engine::database::card_db::CardDbHandle::new(std::sync::Arc::new(without_back));
        assert!(!rules_out_with(&library, handle, &["Lightning Bolt"]));
        assert!(rules_out(&library, &["Lightning Bolt"]));
    }

    /// P0's game with the Breach combo still in its library beside Thassa's
    /// Oracle, lands and Wastes, its deck list registered in `order`.
    fn breach_rehearsal_game(
        order: impl Fn(&mut Vec<engine::game::deck_loading::DeckEntry>),
    ) -> GameState {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        use engine::types::game_state::{LoopDetectionMode, WaitingFor};
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        scenario.at_phase(engine::types::phase::Phase::PreCombatMain);
        let mut library = vec![
            "Underworld Breach",
            "Lion's Eye Diamond",
            "Brain Freeze",
            "Thassa's Oracle",
            "Island",
            "Island",
            "Island",
            "Mountain",
            "Mountain",
        ];
        library.extend(["Wastes"; 30]);
        for name in library {
            scenario.add_real_card(P0, name, Zone::Library, db);
        }
        for _ in 0..30 {
            scenario.add_real_card(P1, "Island", Zone::Library, db);
        }
        let mut state = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut state, Some(db));
        for pool in &mut state.deck_pools {
            let mut main = pool.current_main.as_ref().clone();
            order(&mut main);
            pool.current_main = std::sync::Arc::new(main);
        }
        state.loop_detection = LoopDetectionMode::Interactive;
        state.active_player = P0;
        state.priority_player = P0;
        state.waiting_for = WaitingFor::Priority { player: P0 };
        state
    }

    /// CR 513.1 + CR 702.138a + CR 104.2b: the rehearsal of Underworld Breach,
    /// Lion's Eye Diamond and Brain Freeze casts the Breach in its line (it
    /// sacrifices itself at the beginning of the end step, so it never stays
    /// from an earlier turn), mills the seat's own library and wins with
    /// Thassa's Oracle cast from the graveyard: its finish. It rehearses alike
    /// whichever order the deck list holds its cards in.
    #[test]
    fn the_breach_rehearsal_casts_the_breach_and_finishes_with_the_oracle() {
        let combo = combo(
            "breach",
            &["Underworld Breach", "Lion's Eye Diamond", "Brain Freeze"],
        );
        let listed = rehearse(&breach_rehearsal_game(|_| {}), P0, &combo);
        let reversed = rehearse(&breach_rehearsal_game(|main| main.reverse()), P0, &combo);
        let Some(Rehearsal::Wins { cast, finish, .. }) = &listed else {
            panic!("no win: {listed:?}");
        };
        assert!(
            cast.iter().any(|card| card == "Underworld Breach"),
            "the Breach is cast in the line: {cast:?}"
        );
        assert_eq!(finish, &vec!["Thassa's Oracle".to_string()]);
        assert_eq!(listed, reversed, "the deck list's order changes nothing");
    }

    /// CR 406.3: a copy of a card the deck list holds is surely in the
    /// library only while no card outside it is unseen: a card exiled face
    /// down may be that copy.
    #[test]
    fn a_card_exiled_face_down_leaves_no_copy_certain_in_the_library() {
        let mut state = GameState::new_two_player(42);
        card(&mut state, 1, P0, "Spark", Zone::Library);
        card(&mut state, 2, P0, "Island", Zone::Library);
        let exiled = card(&mut state, 3, P0, "Island", Zone::Exile);
        crate::test_support::register_deck_lists(&mut state, None);
        let certain = |state: &GameState| {
            let sight = Sight::new(state, P0);
            LibraryAccount::new(state, P0, &sight)
                .expect("a deck list")
                .certain_in_library("Spark")
        };
        assert_eq!(certain(&state), 1, "control: the exiled Island is seen");
        state.objects.get_mut(&exiled).unwrap().face_down = true;
        assert_eq!(certain(&state), 0);
    }

    /// P0's game before the first turn: Thassa's Oracle, Demonic Consultation and Tainted
    /// Pact in its library among lands, lands in its hand, its deck list registered and the
    /// card database attached.
    fn before_the_first_turn() -> GameState {
        use engine::game::scenario::GameScenario;
        use engine::game::scenario_db::GameScenarioDbExt;
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        let library = [
            "Thassa's Oracle",
            "Demonic Consultation",
            "Tainted Pact",
            "Snow-Covered Island",
            "Snow-Covered Swamp",
            "Spirebluff Canal",
            "Sunken Hollow",
        ];
        for card in library {
            scenario.add_real_card(P0, card, Zone::Library, db);
        }
        for card in ["Island", "Swamp", "Mountain"] {
            scenario.add_real_card(P0, card, Zone::Hand, db);
        }
        for _ in 0..3 {
            scenario.add_real_card(P1, "Island", Zone::Library, db);
        }
        let mut state = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut state, Some(db));
        state.card_db = Some(crate::test_support::shared_integration_card_db_handle());
        state.turn_number = 0;
        state
    }

    fn consultation() -> CatalogCombo {
        combo("consultation", &["Thassa's Oracle", "Demonic Consultation"])
    }

    fn pact() -> CatalogCombo {
        combo("pact", &["Thassa's Oracle", "Tainted Pact"])
    }

    /// What P0's plan holds: the combos tried before the first turn, the outcomes kept, and
    /// the rehearsals counted against [`MAX_REHEARSALS`].
    fn p0_plan(session: &AiSession) -> (Vec<String>, Vec<String>, usize) {
        let plans = session.combo_plans.read().unwrap();
        let Some(plan) = plans.get(&P0) else {
            return (Vec::new(), Vec::new(), 0);
        };
        let mut tried: Vec<String> = plan.pregame_tried.iter().cloned().collect();
        tried.sort();
        let mut known: Vec<String> = plan.known.keys().cloned().collect();
        known.sort();
        (tried, known, plan.run)
    }

    /// With less than [`MIN_PREGAME_SLICE_MS`] of the shared clock left, no rehearsal starts.
    #[test]
    fn no_pregame_rehearsal_starts_on_less_than_the_least_slice() {
        let state = before_the_first_turn();
        let session = AiSession::from_game(&state).with_combos(P0, vec![consultation(), pact()]);
        rehearse_pregame_within(
            &state,
            P0,
            &session,
            &session.combos[&P0],
            RehearsalBudget::Ms(REHEARSAL_BUDGET_MS),
            Deadline::after(MIN_PREGAME_SLICE_MS - 1),
        );
        assert_eq!(p0_plan(&session), (Vec::new(), Vec::new(), 0));
    }

    /// Margin over [`MIN_PREGAME_SLICE_MS`] for the shared clock of the tests whose first
    /// rehearsal it cuts short: room for the setup before the first slice on a busy machine, far
    /// under what Tainted Pact's rehearsal takes uncut here (hundreds of milliseconds).
    const CUT_SHORT_CLOCK_MS: u32 = MIN_PREGAME_SLICE_MS + 50;

    /// A rehearsal that spends the shared clock leaves less than the least slice, so no other
    /// starts: the first combo is cut short, tried, kept as nothing and not counted, and the
    /// second is not started.
    #[test]
    fn a_pregame_rehearsal_that_spends_the_shared_clock_leaves_no_slice_for_the_next() {
        let state = before_the_first_turn();
        let session = AiSession::from_game(&state).with_combos(P0, vec![pact(), consultation()]);
        rehearse_pregame_within(
            &state,
            P0,
            &session,
            &session.combos[&P0],
            RehearsalBudget::Ms(REHEARSAL_BUDGET_MS),
            Deadline::after(CUT_SHORT_CLOCK_MS),
        );
        assert_eq!(p0_plan(&session), (vec!["pact".to_string()], Vec::new(), 0));
    }

    /// A combo whose rehearsal before the first turn was cut short is not tried again at the
    /// next keep decision, however much time that one has, and is still rehearsed in the game:
    /// at the seat's first main phase, as the game's first counted rehearsal. (That such a combo
    /// wins there is pinned end to end by the `combo_execution` integration test
    /// `pregame_rehearsals_the_clock_cuts_short_leave_the_game_its_rehearsals`.)
    #[test]
    fn a_cut_short_pregame_combo_waits_for_the_game_and_is_rehearsed_there() {
        let state = before_the_first_turn();
        let session = AiSession::from_game(&state).with_combos(P0, vec![pact()]);
        let combos = session.combos[&P0].clone();
        let tried = (vec!["pact".to_string()], Vec::new(), 0);
        rehearse_pregame_within(
            &state,
            P0,
            &session,
            &combos,
            RehearsalBudget::Ms(REHEARSAL_BUDGET_MS),
            Deadline::after(CUT_SHORT_CLOCK_MS),
        );
        assert_eq!(p0_plan(&session), tried);
        rehearse_pregame_within(
            &state,
            P0,
            &session,
            &combos,
            RehearsalBudget::Unbounded,
            Deadline::after(PREGAME_BUDGET_MS),
        );
        assert_eq!(p0_plan(&session), tried);

        let main = pregame_practice_root(&state, P0);
        let config = crate::config::create_config(
            crate::config::AiDifficulty::Medium,
            crate::config::Platform::Native,
        )
        .into_measurement(7);
        rehearse_due(&main, P0, &config, &session, &combos);
        assert_eq!(
            p0_plan(&session),
            (vec!["pact".to_string()], vec!["pact".to_string()], 1)
        );
    }

    /// A rehearsal whose searches spend their work before they have tried
    /// every line shows nothing either way, with no clock at all: it is cut
    /// short. Before the first turn it is marked tried and not counted; in the
    /// game it counts and takes the turn's rehearsal, but neither keeps it as
    /// not winning, so a later turn rehearses it again, and with its whole work
    /// it wins.
    #[test]
    fn a_rehearsal_that_runs_out_of_work_is_not_kept_and_is_tried_again() {
        let state = breach_rehearsal_game(|_| {});
        let breach = combo(
            "breach",
            &["Underworld Breach", "Lion's Eye Diamond", "Brain Freeze"],
        );
        let combos = vec![breach.clone()];
        let session = AiSession::from_game(&state).with_combos(P0, combos.clone());
        let starved = RehearsalClock {
            work: 1,
            ..RehearsalClock::of(Deadline::none())
        };

        let rehearsed = rehearse_on(&state, P0, &breach, starved);
        assert!(rehearsed.cut_short, "{rehearsed:?}");
        record_rehearsal(&session, P0, &breach, rehearsed, None);
        assert_eq!(
            p0_plan(&session),
            (vec!["breach".to_string()], Vec::new(), 0)
        );

        keep_rehearsal(&state, P0, &session, &breach, starved);
        assert_eq!(
            p0_plan(&session),
            (vec!["breach".to_string()], Vec::new(), 1)
        );
        assert!(next_to_rehearse(&state, P0, &session, &combos).is_none());

        let mut next_turn = state.clone();
        next_turn.turn_number += 1;
        let next = next_to_rehearse(&next_turn, P0, &session, &combos).map(|combo| &combo.id);
        assert_eq!(next.map(String::as_str), Some("breach"));
        keep_rehearsal(
            &next_turn,
            P0,
            &session,
            &breach,
            RehearsalClock::of(Deadline::none()),
        );
        let plans = session.combo_plans.read().unwrap();
        assert!(
            matches!(plans[&P0].known.get("breach"), Some(Rehearsal::Wins { .. })),
            "{:?}",
            plans[&P0].known
        );
        assert_eq!(plans[&P0].run, 2);
    }

    /// A host's rehearsal whose search runs out of work answers nothing, so the
    /// host keeps no `NoWin` that would stop the game rehearsing the combo;
    /// with its whole work the same rehearsal wins.
    #[test]
    fn a_host_rehearsal_that_runs_out_of_work_answers_nothing() {
        let state = breach_rehearsal_game(|_| {});
        let breach = combo(
            "breach",
            &["Underworld Breach", "Lion's Eye Diamond", "Brain Freeze"],
        );
        let starved = RehearsalClock {
            work: 1,
            ..RehearsalClock::of(Deadline::none())
        };
        assert_eq!(host_rehearsal(&state, P0, &breach, starved), None);
        assert!(matches!(
            rehearse(&state, P0, &breach),
            Some(Rehearsal::Wins { .. })
        ));
    }

    /// A combo whose in-game rehearsal ran out of work waits behind one not yet
    /// tried in the game; once both have been tried as often, the catalog order
    /// picks again.
    #[test]
    fn a_combo_that_ran_out_of_work_waits_behind_one_tried_fewer_times() {
        let state = breach_rehearsal_game(|_| {});
        let breach = combo(
            "breach",
            &["Underworld Breach", "Lion's Eye Diamond", "Brain Freeze"],
        );
        let combos = vec![breach.clone(), pact()];
        let session = AiSession::from_game(&state).with_combos(P0, combos.clone());
        let out_of_work = || Rehearsed {
            outcome: Rehearsal::NoWin,
            cut_short: true,
        };
        let due = |turn: u32| {
            let mut later = state.clone();
            later.turn_number = turn;
            next_to_rehearse(&later, P0, &session, &combos).map(|combo| combo.id.clone())
        };
        let turn = state.turn_number;

        assert_eq!(due(turn).as_deref(), Some("breach"), "catalog order first");
        record_rehearsal(&session, P0, &breach, out_of_work(), Some(turn));
        assert_eq!(due(turn + 1).as_deref(), Some("pact"));
        record_rehearsal(&session, P0, &pact(), out_of_work(), Some(turn + 1));
        assert_eq!(due(turn + 2).as_deref(), Some("breach"));
    }
}
