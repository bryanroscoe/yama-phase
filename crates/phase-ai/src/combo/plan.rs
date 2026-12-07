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
//! A combo that makes an unbounded resource and stops (a mana loop with nothing
//! to spend it on) is rehearsed once more with the deck's X spells in hand. If
//! that wins, the X spell that did it is remembered as part of the goal.
//!
//! One combo is rehearsed a turn, at the seat's first decision in its own main
//! phase, up to [`MAX_REHEARSALS`] a game. A host that has rehearsed a deck
//! before can hand the results in ([`crate::session::AiSession::with_rehearsals`])
//! and none are run.
//!
//! ## Playing (every decision)
//!
//! Each decision reads what the seats learned once, into a [`PursuitView`]
//! carried by the decision's context. Everything below asks the view.
//!
//! [`PursuitView::wanted`] names the cards of those combos the seat does not
//! have yet and could still find in its library. A search of the library takes
//! one of them ahead of any other card, and a spell that searches is worth more
//! while there is one to find (`policies/tutor.rs`).
//!
//! While it puts a combo together, and once it holds it, [`PursuitView::holds`]
//! names the cards it should not cast for what they do alone: the ones the
//! rehearsal's winning line cast (the payoff, an Aura, the spell or creature
//! whose arrival is the combo). Cast early, they would be gone when the line
//! could be played (`policies/combo_hold.rs`).
//!
//! A combo with a card in the graveyard or in exile is not pursued: the seat
//! cannot cast it from there.
//!
//! ## What it does not do yet
//!
//! - It does not shape mulligans, hold a piece back from a discard or a block,
//!   or count progress toward a combo in the position score.
//! - The only payoff it looks for is an X spell.
//! - A rehearsal is one position: what an opponent has in play when it runs
//!   (a card that stops the combo) decides the answer for the game.

use std::collections::HashMap;

use engine::ai_support::{practice_position, PracticeSetup};
use engine::game::filter::{matches_target_filter, FilterContext};
use engine::game::game_object::GameObject;
use engine::types::ability::TargetFilter;
use engine::types::card_type::CoreType;
use engine::types::game_state::GameState;
use engine::types::identifiers::ObjectId;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;
use engine::util::Deadline;
use serde::{Deserialize, Serialize};

use crate::config::AiConfig;
use crate::session::AiSession;

use super::catalog::CatalogCombo;
use super::certify::{self, SearchOutcome};

/// Rehearsals one seat runs in one game.
const MAX_REHEARSALS: usize = 4;

/// The work one rehearsal search may spend. A line the live search can find is
/// found well inside this; a combo that needs more is one the seat could not
/// play in a real game either.
const REHEARSAL_WORK: usize = 2500;

/// Wall-clock budget of one rehearsal outside measurement mode.
const REHEARSAL_BUDGET_MS: u32 = 1500;

/// Lands a practice position has beyond the mana value of the cards it puts in
/// hand: enough for an activation or two.
const SPARE_LANDS: usize = 6;

/// Lands a practice position has for each card in hand that is cast for X,
/// whose mana value counts nothing: enough for an X of two.
const X_SPELL_LANDS: usize = 4;

/// The most lands a practice position has.
const MAX_LANDS: usize = 14;

/// X spells tried as the payoff of a combo that only makes a resource.
const MAX_PAYOFFS: usize = 6;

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
    },
    /// The seat did not find a win.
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
}

/// Rehearse `combo` for `player` from `state`. `None` when `state` is not a
/// position a rehearsal can start from (the player's own main phase, the stack
/// empty, the player to act, loop detection interactive) or the player owns no
/// card of one of the combo's names.
pub fn rehearse(state: &GameState, player: PlayerId, combo: &CatalogCombo) -> Option<Rehearsal> {
    rehearse_within(state, player, combo, Deadline::none())
}

fn rehearse_within(
    state: &GameState,
    player: PlayerId,
    combo: &CatalogCombo,
    deadline: Deadline,
) -> Option<Rehearsal> {
    if !certify::search_may_start(state, player) || combo.cards.is_empty() {
        return None;
    }
    // The cards to set out. One already in play, or somewhere the live search
    // would use it from, stays where it is.
    let mut staged: Vec<&GameObject> = Vec::new();
    for card in &combo.cards {
        let object = held_copy(state, player, card)?;
        if matches!(object.zone, Zone::Library | Zone::Hand) {
            staged.push(object);
        }
    }
    // First with what stays in play already in play. If that makes nothing,
    // with every card in hand: a combo that wins as a card is cast or enters
    // (CR 603.6a) has to cast it.
    let ahead: Vec<ObjectId> = staged
        .iter()
        .filter(|object| enters_ahead(object))
        .map(|object| object.id)
        .collect();
    let all_in_hand = (!ahead.is_empty()).then(Vec::new);
    for battlefield in std::iter::once(ahead).chain(all_in_hand) {
        let hand: Vec<&GameObject> = staged
            .iter()
            .copied()
            .filter(|object| !battlefield.contains(&object.id))
            .collect();
        match rehearse_set_out(state, player, combo, &battlefield, &hand, deadline) {
            SetOut::Won { with, cast } => return Some(Rehearsal::Wins { with, cast }),
            // A combo that makes its resource and has nothing to spend it on
            // would make it again from hand.
            SetOut::HeldResource => break,
            SetOut::Nothing => {}
        }
    }
    Some(Rehearsal::NoWin)
}

/// How one way of setting a combo out went.
enum SetOut {
    /// The seat won: [`line_cards`].
    Won {
        with: Vec<String>,
        cast: Vec<String>,
    },
    /// The seat held an unbounded resource and found no win, with or without
    /// the deck's X spells.
    HeldResource,
    /// The seat made nothing, or the cards could not be set out this way.
    Nothing,
}

fn rehearse_set_out(
    state: &GameState,
    player: PlayerId,
    combo: &CatalogCombo,
    battlefield: &[ObjectId],
    in_hand: &[&GameObject],
    deadline: Deadline,
) -> SetOut {
    let hand_cost: usize = in_hand
        .iter()
        .map(|object| {
            object.mana_cost.mana_value() as usize
                + if object.mana_cost.has_x() {
                    X_SPELL_LANDS
                } else {
                    0
                }
        })
        .sum();
    let mut hand: Vec<ObjectId> = in_hand.iter().map(|object| object.id).collect();
    let lands = (hand_cost + SPARE_LANDS).min(MAX_LANDS);
    let setup = PracticeSetup {
        battlefield,
        hand: &hand,
        lands,
    };
    // A combo that cannot be set out is one this rehearsal cannot vouch for.
    let Some(practice) = practice_position(state, player, &setup) else {
        return SetOut::Nothing;
    };
    let (outcome, held_resource) =
        certify::search_line(&practice, player, &combo.cards, deadline, REHEARSAL_WORK);
    if let SearchOutcome::Found(steps) = &outcome {
        return line_cards(state, steps, &combo.cards);
    }
    if !held_resource {
        return SetOut::Nothing;
    }

    // The combo makes something and has nothing to spend it on. Try again with
    // the deck's X spells in hand.
    let payoffs = x_spells(state, player, &combo.cards);
    if payoffs.is_empty() {
        return SetOut::HeldResource;
    }
    hand.extend(payoffs.iter().map(|object| object.id));
    let setup = PracticeSetup {
        battlefield,
        hand: &hand,
        // The resource may not be mana.
        lands: (lands + X_SPELL_LANDS).min(MAX_LANDS),
    };
    let Some(practice) = practice_position(state, player, &setup) else {
        return SetOut::HeldResource;
    };
    let (outcome, _) =
        certify::search_line(&practice, player, &combo.cards, deadline, REHEARSAL_WORK);
    let SearchOutcome::Found(steps) = outcome else {
        return SetOut::HeldResource;
    };
    line_cards(state, &steps, &combo.cards)
}

/// What a winning line cast: the combo's own cards (`cast`), and the cards
/// outside it that are cast for X (`with`: the spells that spent what the combo
/// made). Named as `state` names them; a practice copy keeps the ids of the
/// game it was made from.
fn line_cards(state: &GameState, steps: &[certify::LineStep], named: &[String]) -> SetOut {
    let mut with: Vec<String> = Vec::new();
    let mut cast: Vec<String> = Vec::new();
    for id in steps.iter().filter_map(certify::LineStep::cast) {
        let Some(object) = state.objects.get(&id) else {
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
    SetOut::Won { with, cast }
}

/// `player`'s copy of the card named `name`: one already on the battlefield if
/// there is one, then one in hand, then one in the library (which a rehearsal
/// can set out), then anywhere else. The lowest id of equals, so the answer
/// does not depend on map order.
fn held_copy<'a>(state: &'a GameState, player: PlayerId, name: &str) -> Option<&'a GameObject> {
    let rank = |object: &GameObject| match object.zone {
        Zone::Battlefield => 0,
        Zone::Hand => 1,
        Zone::Library => 2,
        _ => 3,
    };
    state
        .objects
        .values()
        .filter(|object| {
            object.name.eq_ignore_ascii_case(name)
                && object.zone != Zone::Stack
                && match object.zone {
                    Zone::Battlefield => object.controller == player,
                    _ => object.owner == player,
                }
        })
        .min_by_key(|object| (rank(object), object.id))
}

/// Whether a practice position puts this card onto the battlefield rather than
/// in hand. A card that is cast for X has to be cast; an Aura has to be cast at
/// something; an instant or sorcery is only ever cast.
fn enters_ahead(object: &GameObject) -> bool {
    let types = &object.card_types;
    !types.core_types.contains(&CoreType::Instant)
        && !types.core_types.contains(&CoreType::Sorcery)
        && !types.subtypes.iter().any(|subtype| subtype == "Aura")
        && !object.mana_cost.has_x()
}

/// The X spells in `player`'s library and hand that `named` does not already
/// list, one of each name, in name order.
fn x_spells<'a>(state: &'a GameState, player: PlayerId, named: &[String]) -> Vec<&'a GameObject> {
    let mut spells: Vec<&GameObject> = state
        .objects
        .values()
        .filter(|object| {
            object.owner == player
                && matches!(object.zone, Zone::Library | Zone::Hand)
                && object.mana_cost.has_x()
                && !named
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&object.name))
        })
        .collect();
    spells.sort_unstable_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.id.cmp(&right.id))
    });
    spells.dedup_by(|later, earlier| later.name == earlier.name);
    spells.truncate(MAX_PAYOFFS);
    spells
}

/// The combo this seat would rehearse now, if one is due: none this turn yet,
/// fewer than [`MAX_REHEARSALS`] this game, and a combo not yet rehearsed whose
/// cards are not all out (the live search answers for one that is).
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
    combos.iter().find(|combo| {
        !plan.is_some_and(|plan| plan.known.contains_key(&combo.id))
            && !combo
                .cards
                .iter()
                .all(|card| certify::usable(state, player, card))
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
    let deadline = if config.execution_mode.is_measurement() {
        Deadline::none()
    } else {
        match config.search.time_budget_ms {
            Some(0) => return,
            Some(budget) => Deadline::after(budget.min(REHEARSAL_BUDGET_MS)),
            None => Deadline::after(REHEARSAL_BUDGET_MS),
        }
    };
    let outcome = rehearse_within(state, player, combo, deadline).unwrap_or(Rehearsal::NoWin);
    // A rehearsal the clock cut short showed nothing either way. It is not kept
    // as an answer, so a later turn may try the combo again and a host is not
    // handed a result that depends on how fast this machine is.
    let cut_short = outcome == Rehearsal::NoWin && deadline.expired();
    tracing::debug!(?player, combo = %combo.id, ?outcome, cut_short, "combo rehearsed");
    if let Ok(mut plans) = session.combo_plans.write() {
        let plan = plans.entry(player).or_default();
        if !cut_short {
            plan.known.insert(combo.id.clone(), outcome);
        }
        plan.last_turn = Some(state.turn_number);
        plan.run += 1;
    }
}

/// Whether `player`'s next decision at `state`, made with `config`, would
/// rehearse a combo or search for a combo line. Both need the game's loop
/// detection to be interactive, so a host that shows the AI a copy of the game
/// with detection off (it is slower) asks this first and hands over the game
/// itself when it is true. The later steps of a line already found need no
/// such care: they are read from the session.
pub fn combo_work_due(
    state: &GameState,
    session: &AiSession,
    player: PlayerId,
    config: &AiConfig,
) -> bool {
    let Some(combos) = session.combos.get(&player) else {
        return false;
    };
    // The configurations that never search for a line (`certify`).
    if !config.play_lookahead
        || config.search.determinization_samples != 0
        || config.search.time_budget_ms == Some(0)
    {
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
    player: PlayerId,
    combos: Vec<PursuedCombo>,
}

/// A combo the deciding seat rehearsed and won with.
#[derive(Debug, Clone)]
struct PursuedCombo {
    /// The combo's catalog cards.
    pieces: Vec<String>,
    /// Cards outside the combo that the win needed ([`Rehearsal::Wins`]).
    with: Vec<String>,
    /// Lowercased, the cards held in hand until the line can be played: what
    /// the winning line cast, and `with`.
    held: Vec<String>,
}

impl PursuitView {
    /// `player`'s rehearsed wins, read from `session` once.
    pub(crate) fn of(session: &AiSession, player: PlayerId) -> Self {
        let empty = Self {
            player,
            combos: Vec::new(),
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
            let Some(Rehearsal::Wins { with, cast }) = plan.known.get(&combo.id) else {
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
                held,
            });
        }
        Self { player, combos }
    }

    /// The deciding seat's combos when asked about `player`; none for any
    /// other seat, whose rehearsals the deciding seat does not know.
    fn combos_of(&self, player: PlayerId) -> &[PursuedCombo] {
        if player == self.player {
            &self.combos
        } else {
            &[]
        }
    }

    /// For every combo `player` is putting together or holds together at
    /// `state`, the cards it still has to find ([`missing`]).
    fn live<'a>(
        &'a self,
        state: &'a GameState,
        player: PlayerId,
    ) -> impl Iterator<Item = Vec<&'a str>> + 'a {
        self.combos_of(player)
            .iter()
            .filter_map(move |combo| missing(state, player, combo))
    }

    /// How much `player` wants each card it does not have yet, by lowercased
    /// name: 1 for the last card a combo is missing, a half for one of two, and
    /// so on. Only combos a rehearsal won with count, and only while every
    /// missing card is still in the library to be found.
    pub(crate) fn wanted(&self, state: &GameState, player: PlayerId) -> HashMap<String, f64> {
        let mut wanted: HashMap<String, f64> = HashMap::new();
        for missing in self.live(state, player) {
            if missing.is_empty() {
                continue;
            }
            let weight = 1.0 / missing.len() as f64;
            for card in missing {
                let entry = wanted.entry(card.to_lowercase()).or_insert(0.0);
                *entry = entry.max(weight);
            }
        }
        wanted
    }

    /// Whether `player` should not cast the card named `name` yet: for some
    /// combo it is putting together or holds together, the rehearsal's winning
    /// line cast it (one of the combo's own cards, or the spell that spent what
    /// it made). Cast early for what it does alone, it is gone when the line
    /// could be played. The line itself casts it: its steps are taken before
    /// any policy is asked.
    pub(crate) fn holds(&self, state: &GameState, player: PlayerId, name: &str) -> bool {
        let name = name.to_lowercase();
        self.combos_of(player)
            .iter()
            .filter(|combo| combo.held.contains(&name))
            .any(|combo| missing(state, player, combo).is_some())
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
        let filter_ctx = FilterContext::from_source(state, source);
        state
            .objects
            .values()
            .filter(|object| object.owner == player && object.zone == Zone::Library)
            .filter_map(|object| {
                let weight = wanted.get(&object.name.to_lowercase())?;
                search_finds(state, &filter_ctx, filters, object.id).then_some(*weight)
            })
            .fold(0.0, f64::max)
    }
}

/// The cards of `combo` and its `with` that `player` does not have in reach at
/// `state`, if every one of them is still in the library to be found; empty
/// once every card is in reach. `None` when the combo is not pursued: a card
/// gone to the graveyard or exile cannot be cast from there.
fn missing<'a>(
    state: &GameState,
    player: PlayerId,
    combo: &'a PursuedCombo,
) -> Option<Vec<&'a str>> {
    let missing: Vec<&str> = combo
        .pieces
        .iter()
        .chain(&combo.with)
        .map(String::as_str)
        .filter(|card| !in_reach(state, player, card))
        .collect();
    missing
        .iter()
        .all(|card| in_library(state, player, card))
        .then_some(missing)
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

/// Whether `player`'s library holds a card named `name`.
fn in_library(state: &GameState, player: PlayerId, name: &str) -> bool {
    state.objects.values().any(|object| {
        object.owner == player
            && object.zone == Zone::Library
            && object.name.eq_ignore_ascii_case(name)
    })
}

/// Whether `player` has a card named `name` it can play with now: on the
/// battlefield under its control, or in its hand or the command zone.
fn in_reach(state: &GameState, player: PlayerId, name: &str) -> bool {
    state.objects.values().any(|object| {
        object.name.eq_ignore_ascii_case(name)
            && match object.zone {
                Zone::Battlefield => object.controller == player,
                Zone::Hand | Zone::Command => object.owner == player,
                _ => false,
            }
    })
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

    /// The view keeps names, not positions: a state where a piece went to the
    /// graveyard answers that the combo is no longer pursued, through the same
    /// view built before it went.
    #[test]
    fn the_view_reads_the_state_it_is_asked_about() {
        let mut state = GameState::new_two_player(42);
        card(&mut state, 1, P0, "Engine", Zone::Battlefield);
        let spark = card(&mut state, 2, P0, "Spark", Zone::Library);
        card(&mut state, 3, P0, "Sink", Zone::Library);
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
}
