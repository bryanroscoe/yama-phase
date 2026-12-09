//! Progress toward a combo in the position score.
//!
//! The search values the positions its lines reach by the evaluator: life,
//! board, cards and mana, and the deck's synergy. None of that knows the deck
//! plan, so a line that casts Demonic Tutor for the last card of a combo and a
//! line that casts a 2/2 differ only by the 2/2's body, and a line that loses a
//! piece to removal or a discard costs only that card's scalar. This term adds
//! how close the deciding seat stands to playing a combo it rehearsed and won
//! with ([`super::plan`]), in eval units ([`ASSEMBLED_COMBO_VALUE`]).
//!
//! ## The curve
//!
//! For each combo the seat pursues, its cards, the spell that spends what it
//! makes and the permanent that must be out ahead of it, the term counts the
//! steps still to take:
//!
//! - a card not in reach (hand, command zone, the seat's battlefield) is one
//!   step, while every such card may still be in the library to be found
//!   ([`super::plan::LibraryAccount`]); a combo with a card that cannot be is
//!   worth nothing;
//! - a tutor in hand that can find one of them covers it at half a step: it
//!   still has to be cast;
//! - a tutor cast during the line, with a card the seat could not see before
//!   now in its reach by other means than a draw, has found it: the search
//!   takes the card the seat wants (`search::deterministic_choice`, the
//!   library search arm, which quiescence answers for the deciding seat with
//!   its pursuit).
//!
//! A combo `steps` away is worth `2^-steps` of an assembled one; the term is
//! the best of the seat's combos, not their sum, as two combos one card away
//! are not twice as close to a win.
//!
//! ## What it reads
//!
//! The search plays its lines on the game as it is (`crate::determinize`: the
//! seat's own library is not resampled), so a line that draws a card takes the
//! real top card of the seat's library. The seat does not know which card that
//! is (CR 401.2), and the term must not either. So it is scored against what
//! the seat saw where it began deciding ([`RootSight`]): a card whose identity
//! it could not see there counts at a later position by where it is, never by
//! what it is. A line that draws the combo's last card and one that draws a
//! land score alike; a line that casts a tutor and puts a card it could not see
//! into its hand is credited with the card the tutor was cast for, whatever the
//! search's copy of the game shows. Another seat's progress is never scored:
//! the view answers for the deciding seat alone.
//!
//! ## Known gaps
//!
//! - A card the seat could see where it began deciding, shuffled back into its
//!   library by the line and drawn again, counts as itself: whether the line's
//!   copy of the game draws it again rests on the shuffle. Closing this needs a
//!   record of the cards a line moved into a library.
//! - A tutor that puts the card on top of the library or into the graveyard
//!   (Vampiric Tutor, Entomb) covers it at half a step while held and finds
//!   nothing once cast, since the card never reaches the seat's hand.

use std::collections::HashSet;

use engine::types::game_state::GameState;
use engine::types::identifiers::ObjectId;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;

use super::plan::{missing, reachable, PursuitView};

/// Eval units of a complete combo the seat has not played yet. On the
/// planner's scale a 2/2 on the battlefield is about 8 and a land about 7.5,
/// so an assembled combo is worth about two creatures.
///
/// Chosen by the whole-game bench (`deck_knowledge_in_whole_games`, paired
/// with main on the same seeds). On seeds 1000-1079, 8 gained 36 games and
/// lost 12, 16 gained 38 and lost 18, and 32 and 48 assembled more often but
/// lost more of those games and gave back the gain against an opponent that
/// answers the combo. Over seeds 1000-1199, 8 and 16 cannot be told apart
/// (16 to 8: 22 games gained, 16 lost). 16 is the smallest of them at which a
/// seat made to discard keeps a combo piece it has no other copy of: at 8 it
/// discards as a seat without the combo does.
pub(crate) const ASSEMBLED_COMBO_VALUE: f64 = 16.0;

/// The steps a tutor in hand covers for the card it can find: it still has to
/// be cast.
const HELD_TUTOR_STEP: f64 = 0.5;

/// What the deciding seat saw at the position it decides from: the cards whose
/// identity it could not see there, and the tutors it held. Built once per
/// decision ([`PursuitView::seen_from`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct RootSight {
    /// The objects whose identity the seat could not see (CR 400.2, CR 401.2,
    /// CR 402.3, CR 406.3): its library, another player's hand, a face-down
    /// card it may not look at.
    unseen: HashSet<ObjectId>,
    /// The seat's tutors in hand, each with the cards it can find.
    tutors: Vec<RootTutor>,
    /// The turn it decides in, and how many cards it had drawn in it (CR 121.1),
    /// so a draw later in the line is never taken for a card a tutor found.
    turn: u32,
    drawn: u32,
}

/// A tutor the seat held where it began deciding.
#[derive(Debug, Clone)]
struct RootTutor {
    id: ObjectId,
    /// The missing cards its library search can find (CR 701.23a).
    finds: Vec<String>,
}

impl RootTutor {
    /// Whether this tutor's library search can find `card`.
    fn finds(&self, card: &str) -> bool {
        self.finds
            .iter()
            .any(|found| found.eq_ignore_ascii_case(card))
    }
}

/// Where a tutor the seat held at the root is at a position the search reached.
enum TutorAt {
    /// Still in the seat's hand, or cast and not resolved yet.
    Held,
    /// Cast and gone to a graveyard or exile.
    Spent,
}

impl RootSight {
    /// What `view`'s seat sees at `state`, the position it decides from.
    pub(super) fn of(view: &PursuitView, state: &GameState) -> Self {
        let player = view.player;
        let visible = engine::ai_support::visible_identity_test(state, player);
        let unseen = state
            .objects
            .keys()
            .copied()
            .filter(|id| !visible(*id))
            .collect();
        let tutors = view
            .roles(state)
            .map(|roles| {
                state.players[player.0 as usize]
                    .hand
                    .iter()
                    .filter_map(|id| state.objects.get(id))
                    .filter_map(|card| {
                        let finds: Vec<String> = roles
                            .finds(card)
                            .iter()
                            .map(|name| name.to_string())
                            .collect();
                        (!finds.is_empty()).then_some(RootTutor { id: card.id, finds })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            unseen,
            tutors,
            turn: state.turn_number,
            drawn: state.players[player.0 as usize].cards_drawn_this_turn,
        }
    }

    /// How many cards the seat could not see at the root a line has put into
    /// its reach other than by drawing them (CR 121.1): the cards its searches
    /// found. Only how many, never which. A draw is no search, so a tutor
    /// discarded or countered in a line that draws finds nothing. Draws are
    /// told apart by the cards drawn this turn and, for a line that crossed
    /// into the next turn, by how many the seat drew in the turn it decided
    /// in; a line longer than that credits no tutor.
    fn found(&self, state: &GameState, player: PlayerId) -> usize {
        let seat = &state.players[player.0 as usize];
        let earlier_draws = match state.turn_number.checked_sub(self.turn) {
            Some(0) => 0,
            Some(1) => seat.cards_drawn_last_turn.saturating_sub(self.drawn) as usize,
            _ => return 0,
        };
        let drawn = state
            .cards_drawn_this_turn
            .get(&player)
            .map_or(&[][..], Vec::as_slice);
        let arrived = seat
            .hand
            .iter()
            .chain(state.battlefield.iter())
            .filter(|id| self.unseen.contains(id) && !drawn.contains(id))
            .filter_map(|id| state.objects.get(id))
            .filter(|object| reachable(object, player))
            .count();
        arrived.saturating_sub(earlier_draws)
    }

    /// Where each tutor the seat held at the root is at `state`. A tutor that
    /// left the hand any other way (put into the library, taken by another
    /// player) finds nothing.
    fn tutors_at<'a>(
        &'a self,
        state: &'a GameState,
        player: PlayerId,
    ) -> impl Iterator<Item = (&'a RootTutor, TutorAt)> + 'a {
        self.tutors.iter().filter_map(move |tutor| {
            let card = state.objects.get(&tutor.id)?;
            let at = match card.zone {
                Zone::Hand if card.owner == player => TutorAt::Held,
                Zone::Stack => TutorAt::Held,
                Zone::Graveyard | Zone::Exile => TutorAt::Spent,
                _ => return None,
            };
            Some((tutor, at))
        })
    }
}

impl PursuitView {
    /// How close `player` stands at `state` to playing a combo it rehearsed and
    /// won with, as a share of one assembled combo: 1 with every card in
    /// reach, halving with each card still to find (module docs). 0 when no
    /// combo is live, for any seat but the deciding one, and for a view not
    /// built for a decision ([`Self::seen_from`]).
    pub(crate) fn progress(&self, state: &GameState, player: PlayerId) -> f64 {
        let Some(root) = self.root.as_ref() else {
            return 0.0;
        };
        let combos = self.combos_of(player);
        if combos.is_empty() {
            return 0.0;
        }
        let found = root.found(state, player);
        let tutors: Vec<(&RootTutor, TutorAt)> = root.tutors_at(state, player).collect();
        combos
            .iter()
            .filter_map(|combo| missing(state, player, combo, Some(&root.unseen)))
            .map(|missing| share(missing, &tutors, found))
            .fold(0.0, f64::max)
    }
}

/// A live combo's share of an assembled one, given the cards it is `missing`,
/// the seat's root tutors and how many cards the seat could not see at the
/// root its searches have `found` ([`RootSight::found`]).
///
/// Each tutor covers at most one card and each card is covered by at most one
/// tutor, so the cover is a matching of tutors to cards. It is a maximum one,
/// whatever order the tutors were held in, and takes the cast tutors first: a
/// card a search found is a whole step, one a tutor in hand can find half of
/// one. A cast tutor found a card only if a search brought one the seat could
/// not see into its reach, so no more of them count than `found`.
fn share(missing: Vec<&str>, tutors: &[(&RootTutor, TutorAt)], found: usize) -> f64 {
    let mut matching = TutorMatching {
        missing: &missing,
        tutors,
        owner: vec![None; missing.len()],
    };
    let spent = (0..tutors.len())
        .filter(|&tutor| matches!(tutors[tutor].1, TutorAt::Spent))
        .filter(|&tutor| matching.cover(tutor))
        .take(found)
        .count();
    // `take` stops asking once `found` cast tutors are matched, so no further
    // cast tutor is matched; every match from here on is a held tutor's.
    let held = (0..tutors.len())
        .filter(|&tutor| matches!(tutors[tutor].1, TutorAt::Held))
        .filter(|&tutor| matching.cover(tutor))
        .count();
    let uncovered = missing.len() - spent - held;
    let steps = uncovered as f64 + HELD_TUTOR_STEP * held as f64;
    (-steps).exp2()
}

/// A matching of tutors to the missing cards they can find, grown one tutor at
/// a time by augmenting paths (Kuhn's algorithm): a tutor once matched stays
/// matched, though the card it covers may change.
struct TutorMatching<'a, 'm> {
    missing: &'m [&'m str],
    tutors: &'a [(&'a RootTutor, TutorAt)],
    /// The tutor covering each missing card.
    owner: Vec<Option<usize>>,
}

impl TutorMatching<'_, '_> {
    /// Match `tutor`, moving earlier matches to other cards they can find if
    /// that frees one for it. Whether it is matched.
    fn cover(&mut self, tutor: usize) -> bool {
        let mut visited = vec![false; self.missing.len()];
        self.augment(tutor, &mut visited)
    }

    fn augment(&mut self, tutor: usize, visited: &mut [bool]) -> bool {
        let missing = self.missing;
        for (card, name) in missing.iter().enumerate() {
            if visited[card] || !self.tutors[tutor].0.finds(name) {
                continue;
            }
            visited[card] = true;
            let free = match self.owner[card] {
                None => true,
                Some(other) => self.augment(other, visited),
            };
            if free {
                self.owner[card] = Some(tutor);
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use engine::game::game_object::ObjectIncarnationRefExt;
    use engine::game::scenario::GameScenario;
    use engine::game::scenario_db::GameScenarioDbExt;
    use engine::game::zones::{create_object, move_to_zone};
    use engine::types::identifiers::{CardId, ObjectIncarnationRef};

    use super::*;
    use crate::combo::catalog::CatalogCombo;
    use crate::combo::plan::Rehearsal;
    use crate::session::AiSession;

    const P0: PlayerId = PlayerId(0);
    const P1: PlayerId = PlayerId(1);

    fn combo(id: &str, cards: &[&str]) -> CatalogCombo {
        CatalogCombo {
            id: id.to_string(),
            cards: cards.iter().map(|card| card.to_string()).collect(),
        }
    }

    fn wins(with: &[&str]) -> Rehearsal {
        Rehearsal::Wins {
            with: with.iter().map(|card| card.to_string()).collect(),
            cast: Vec::new(),
            setup: Vec::new(),
            makes: Vec::new(),
        }
    }

    fn moved(state: &GameState, card: ObjectId, to: Zone) -> GameState {
        let mut state = state.clone();
        move_to_zone(&mut state, card, to, &mut Vec::new());
        state
    }

    /// A seat's own named cards (no abilities), for the curve: `cards` as (name, zone).
    fn named_board(cards: &[(&str, Zone)]) -> (GameState, Vec<ObjectId>) {
        let mut state = GameState::new_two_player(42);
        let ids = cards
            .iter()
            .enumerate()
            .map(|(index, (name, zone))| {
                create_object(
                    &mut state,
                    CardId(index as u64 + 1),
                    P0,
                    name.to_string(),
                    *zone,
                )
            })
            .collect();
        create_object(
            &mut state,
            CardId(99),
            P0,
            "Filler".to_string(),
            Zone::Library,
        );
        crate::test_support::register_deck_lists(&mut state, None);
        (state, ids)
    }

    fn view_at(state: &GameState, session: &AiSession) -> PursuitView {
        PursuitView::of(session, P0).seen_from(state)
    }

    /// The curve: a combo all in reach is worth one assembled combo, and each card still to
    /// find halves it. Two live combos count their best, not their sum, and a combo the
    /// rehearsal did not win with counts nothing.
    #[test]
    fn progress_halves_with_each_card_still_to_find() {
        let (state, ids) = named_board(&[
            ("Engine", Zone::Battlefield),
            ("Spark", Zone::Library),
            ("Sink", Zone::Library),
            ("Other Spark", Zone::Library),
            ("Lost Spark", Zone::Library),
        ]);
        let session = AiSession::from_game(&state)
            .with_combos(
                P0,
                vec![
                    combo("won", &["Engine", "Spark"]),
                    combo("other", &["Engine", "Other Spark"]),
                    combo("lost", &["Engine", "Lost Spark"]),
                ],
            )
            .with_rehearsals(
                P0,
                [
                    ("won".to_string(), wins(&["Sink"])),
                    ("other".to_string(), wins(&[])),
                    ("lost".to_string(), Rehearsal::NoWin),
                ],
            );
        let (spark, sink, other) = (ids[1], ids[2], ids[3]);
        // Other Spark alone is one card away: "other" counts, at a half.
        let view = view_at(&state, &session);
        assert_eq!(view.progress(&state, P0), 0.5);
        // Without "other", "won" is two cards away.
        let only_won = AiSession::from_game(&state)
            .with_combos(P0, vec![combo("won", &["Engine", "Spark"])])
            .with_rehearsals(P0, [("won".to_string(), wins(&["Sink"]))]);
        let view = view_at(&state, &only_won);
        assert_eq!(view.progress(&state, P0), 0.25);
        // The cards a position's line reached are scored where they are now. They were in
        // the library, so the seat did not know them: as the view of a decision taken where
        // the seat holds them, they count.
        let in_hand = moved(&moved(&state, spark, Zone::Hand), sink, Zone::Hand);
        assert_eq!(view_at(&in_hand, &only_won).progress(&in_hand, P0), 1.0);
        let one_in_hand = moved(&state, spark, Zone::Hand);
        assert_eq!(
            view_at(&one_in_hand, &only_won).progress(&one_in_hand, P0),
            0.5
        );
        // Two combos one card away are worth one of them.
        let both = moved(&state, spark, Zone::Hand);
        let both = moved(&both, sink, Zone::Hand);
        let both = moved(&both, other, Zone::Graveyard);
        assert_eq!(view_at(&both, &session).progress(&both, P0), 1.0);
        let other_back = moved(&state, other, Zone::Hand);
        assert_eq!(
            view_at(&other_back, &session).progress(&other_back, P0),
            1.0,
            "the best combo, not the sum"
        );
        // Only "lost" left: nothing.
        let lost_only = AiSession::from_game(&state)
            .with_combos(P0, vec![combo("lost", &["Engine", "Lost Spark"])])
            .with_rehearsals(P0, [("lost".to_string(), Rehearsal::NoWin)]);
        assert_eq!(view_at(&state, &lost_only).progress(&state, P0), 0.0);
        // A seat with no catalog, another seat, and a view not built for a decision: nothing.
        assert_eq!(
            view_at(&state, &AiSession::from_game(&state)).progress(&state, P0),
            0.0
        );
        assert_eq!(view_at(&state, &session).progress(&state, P1), 0.0);
        assert_eq!(PursuitView::of(&session, P0).progress(&state, P0), 0.0);
    }

    /// The real-card board: P0 has Basalt Monolith on the battlefield and Walking Ballista
    /// and Demonic Tutor ("Search your library for a card, put that card into your hand,
    /// then shuffle.") in hand. Its library holds Power Artifact and a Swamp, in the order
    /// `library` gives (top first). Returns the state and Basalt Monolith, Walking Ballista
    /// and Demonic Tutor.
    fn tutor_board(library: [&str; 2]) -> (GameState, [ObjectId; 3]) {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        let basalt = scenario.add_real_card(P0, "Basalt Monolith", Zone::Battlefield, db);
        let ballista = scenario.add_real_card(P0, "Walking Ballista", Zone::Hand, db);
        let tutor = scenario.add_real_card(P0, "Demonic Tutor", Zone::Hand, db);
        for name in library {
            scenario.add_real_card(P0, name, Zone::Library, db);
        }
        scenario.add_real_card(P1, "Swamp", Zone::Library, db);
        let mut state = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut state, Some(db));
        assert_eq!(
            state.objects[&state.library_of(P0)[0]].name,
            library[0],
            "fixture premise: the library's top card"
        );
        (state, [basalt, ballista, tutor])
    }

    /// Basalt Monolith + Power Artifact, rehearsed to a win with Walking Ballista.
    fn mana_session(state: &GameState) -> AiSession {
        AiSession::from_game(state)
            .with_combos(
                P0,
                vec![combo("mana", &["Basalt Monolith", "Power Artifact"])],
            )
            .with_rehearsals(P0, [("mana".to_string(), wins(&["Walking Ballista"]))])
    }

    /// The card `state`'s P0 would draw next.
    fn top(state: &GameState) -> ObjectId {
        state.library_of(P0)[0]
    }

    /// `state` after P0 draws its top card (CR 121.1), booked as the engine books a draw.
    fn drew(state: &GameState) -> GameState {
        let card = top(state);
        let mut state = moved(state, card, Zone::Hand);
        let drawn = ObjectIncarnationRef::from_object(&state.objects[&card]);
        engine::game::ledger::resolve_and_apply_cards_drawn(&mut state, P0, Some(drawn), false)
            .expect("the draw is booked");
        state
    }

    /// A tutor in hand covers the card it finds at half a step; cast, with a card the seat
    /// could not see now in its hand, it found it; cast and answered, it found nothing, and a
    /// card the same line drew is no card it found. A piece lost where it cannot be cast from
    /// ends the combo's worth.
    #[test]
    fn a_tutor_covers_the_card_it_finds() {
        let (root, [basalt, ballista, tutor]) = tutor_board(["Power Artifact", "Swamp"]);
        let view = view_at(&root, &mana_session(&root));
        let held = view.progress(&root, P0);
        assert_eq!(held, (-0.5f64).exp2());

        let artifact = top(&root);
        let tutored = moved(&moved(&root, tutor, Zone::Graveyard), artifact, Zone::Hand);
        assert_eq!(view.progress(&tutored, P0), 1.0);
        let countered = moved(&root, tutor, Zone::Graveyard);
        assert_eq!(view.progress(&countered, P0), 0.5);
        assert!(1.0 > held && held > 0.5);
        // Discarded to a looting draw, or countered with a card drawn: the draw found nothing.
        let looted = moved(&drew(&root), tutor, Zone::Graveyard);
        assert_eq!(view.progress(&looted, P0), 0.5);

        let destroyed = moved(&root, basalt, Zone::Graveyard);
        assert_eq!(view.progress(&destroyed, P0), 0.0);
        let discarded = moved(&root, ballista, Zone::Graveyard);
        assert_eq!(view.progress(&discarded, P0), 0.0);
    }

    /// CR 401.2: the seat does not know the order of its library, and the search's copy of
    /// the game does. A line that draws the top card scores the same whichever card that is:
    /// the drawn card counts by where it is, never by what it is, so drawing Power Artifact
    /// is no better than drawing a Swamp. A tutor cast in the same line is credited with the
    /// card it was cast for in both, whichever card its search took.
    #[test]
    fn progress_does_not_depend_on_which_hidden_card_a_line_draws() {
        let scores: Vec<[f64; 3]> = [["Power Artifact", "Swamp"], ["Swamp", "Power Artifact"]]
            .into_iter()
            .map(|library| {
                let (root, [_, _, tutor]) = tutor_board(library);
                let view = view_at(&root, &mana_session(&root));
                let drew = drew(&root);
                let found = top(&drew);
                let drew_and_tutored =
                    moved(&moved(&drew, tutor, Zone::Graveyard), found, Zone::Hand);
                [
                    view.progress(&root, P0),
                    view.progress(&drew, P0),
                    view.progress(&drew_and_tutored, P0),
                ]
            })
            .collect();
        assert_eq!(scores[0], scores[1]);
        assert_eq!(scores[0], [(-0.5f64).exp2(), (-0.5f64).exp2(), 1.0]);
    }

    /// A line that draws the seat's last library cards does not rule the combo out: the
    /// cards it drew are cards it could not see, and any of them may be the one it is missing.
    #[test]
    fn drawing_out_the_library_keeps_the_combo_live() {
        let (root, _) = tutor_board(["Power Artifact", "Swamp"]);
        let view = view_at(&root, &mana_session(&root));
        let empty = drew(&drew(&root));
        assert!(empty.library_of(P0).is_empty());
        assert_eq!(view.progress(&empty, P0), (-0.5f64).exp2());
    }

    /// Two tutors in hand whose searches overlap cover both cards whatever order they were
    /// held in: Demonic Tutor finds any card, Fabricate only an artifact (Basalt Monolith, not
    /// the Aura Power Artifact). Each tutor still covers one card at most.
    #[test]
    fn tutors_cover_the_missing_cards_whatever_order_they_were_held_in() {
        let tutor = |id: u64, finds: &[&str]| RootTutor {
            id: ObjectId(id),
            finds: finds.iter().map(|card| card.to_string()).collect(),
        };
        let demonic = tutor(1, &["Basalt Monolith", "Power Artifact"]);
        let fabricate = tutor(2, &["Basalt Monolith"]);
        let missing = || vec!["Basalt Monolith", "Power Artifact"];
        let both = (-2.0 * HELD_TUTOR_STEP).exp2();
        for held in [
            [(&demonic, TutorAt::Held), (&fabricate, TutorAt::Held)],
            [(&fabricate, TutorAt::Held), (&demonic, TutorAt::Held)],
        ] {
            assert_eq!(share(missing(), &held, 0), both);
        }
        assert_eq!(
            share(missing(), &[(&demonic, TutorAt::Held)], 0),
            (-1.5f64).exp2()
        );
        // A cast Demonic Tutor that found a card takes the card only it can find, so
        // Fabricate in hand still covers Basalt Monolith.
        let cast = [(&fabricate, TutorAt::Held), (&demonic, TutorAt::Spent)];
        assert_eq!(share(missing(), &cast, 1), (-HELD_TUTOR_STEP).exp2());
        // With nothing found, the cast tutor covers nothing.
        assert_eq!(share(missing(), &cast, 0), (-1.5f64).exp2());
    }
}
