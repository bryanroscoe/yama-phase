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
//! - a tutor cast during the line has found it when its own resolution moved a
//!   card the seat could not see out of its library into the zone the tutor
//!   puts the card it finds, and that card is in reach now: the search takes
//!   the card the seat wants (`search::deterministic_choice`, the library
//!   search arm, which quiescence answers for the deciding seat with its
//!   pursuit). A tutor discarded, countered or exiled finds nothing, though a
//!   card came into the seat's hand or onto its battlefield some other way.
//!   At a position in a later turn, where those moves are gone, a tutor the
//!   seat held covers its card at half a step wherever it is: casting a tutor
//!   never scores below holding it.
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
//! search's copy of the game shows. Which tutor found a card is read from the
//! moves the turn has made (CR 400.7: `zone_changes_this_turn`), by where each
//! card went and when, never by what the card is. Another seat's progress is
//! never scored: the view answers for the deciding seat alone.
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
//! - At a position in a later turn the moves that tell what a tutor found are
//!   gone (`zone_changes_this_turn` is cleared as a turn begins), so a tutor
//!   the seat held at the root covers its card at half a step wherever it is:
//!   one that found it, and one discarded or countered alike.
//! - A tutor countered while some ability of the seat's put a card it could not
//!   see into the zone the tutor delivers to (a landcycling, an
//!   enters-the-battlefield trigger, a fetchland, resolving above the tutor
//!   while it waits to be countered) is taken for one that found that card: no
//!   record says whether a spell left the stack resolved or countered
//!   (CR 608.2n, CR 701.6a). The engine's resolved-rules journal
//!   (`resolved_rules_journal`), which records each move under the cause that
//!   made it, could close this.
//! - Inside quiescence, the search's answer to the seat's own library search
//!   (`PursuitView::wanted`) and the cards it keeps (`PursuitView::roles`) read
//!   the position as the search's copy of the game shows it, with no blinds:
//!   a card the line drew counts as itself there. This is the class main has
//!   at every decision such a prompt makes, now reached from a leaf too.

use std::collections::HashSet;

use engine::types::game_state::GameState;
use engine::types::identifiers::ObjectId;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;

use super::plan::{
    library_search_deliveries, library_search_filters, reachable, DeckProbe, PursuedCombo,
    PursuitView, Reach,
};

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
    /// The turn it decides in: the moves that tell what a tutor cast in the
    /// line found are the turn's own (`zone_changes_this_turn`).
    turn: u32,
    /// How many moves that turn had made where it decides: a tutor's cast and
    /// its leaving the stack count only from here on, so one cast, answered
    /// and returned to the hand before the decision is no find of the line's.
    moves: usize,
}

/// CR 400.2 + CR 401.2: the cards whose identity `player` cannot see at
/// `state`, by [`engine::ai_support::visible_identity_test`].
pub(super) fn unseen_identities(state: &GameState, player: PlayerId) -> HashSet<ObjectId> {
    let visible = engine::ai_support::visible_identity_test(state, player);
    state
        .objects
        .keys()
        .copied()
        .filter(|id| !visible(*id))
        .collect()
}

/// A tutor the seat held where it began deciding.
#[derive(Debug, Clone)]
struct RootTutor {
    id: ObjectId,
    /// The cards of the seat's combos its library search can find
    /// (CR 701.23a): every card each combo needs, not only those missing at
    /// the root, so a card that leaves the seat's reach later in a line is
    /// still one the tutor can find.
    finds: Vec<String>,
    /// The zones its search moves the card it found into out of the library
    /// ([`library_search_deliveries`]).
    delivers: Vec<Zone>,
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
    /// Cast, and its resolution found a card ([`RootSight::found_by`]).
    Found,
}

impl RootSight {
    /// What `view`'s seat sees at `state`, the position it decides from.
    pub(super) fn of(view: &PursuitView, state: &GameState) -> Self {
        Self {
            unseen: unseen_identities(state, view.player),
            tutors: root_tutors(view, state),
            turn: state.turn_number,
            moves: state.zone_changes_this_turn.len(),
        }
    }

    /// Whether `tutor`, cast from where the seat held it and gone from the
    /// stack at `state`, found a card: between its cast in the line (CR 601.2a:
    /// moved to the stack) and its leaving the stack, to its owner's graveyard
    /// as the last part of its resolution (CR 608.2n) or wherever its own text
    /// puts it (Green Sun's Zenith shuffles itself into the library), one of
    /// the seat's own cards it could not see at the root
    /// moved out of its library into a zone the tutor puts the card it found,
    /// and is in its reach now. The moves of the tutor's own resolution are
    /// the ones just before it left: another spell leaving the stack after a
    /// move ends them. A draw (CR 121.1) is no search. Only where cards went
    /// is read, never which cards they are.
    fn found_by(&self, tutor: &RootTutor, state: &GameState, player: PlayerId) -> bool {
        let changes = &state.zone_changes_this_turn;
        let Some(left) = (self.moves..changes.len()).rev().find(|&index| {
            let change = &changes[index];
            change.object_id == tutor.id
                && change.from_zone == Some(Zone::Stack)
                && change.to_zone != Zone::Stack
        }) else {
            return false;
        };
        let Some(cast) = (self.moves..left).rev().find(|&index| {
            let change = &changes[index];
            change.object_id == tutor.id && change.to_zone == Zone::Stack
        }) else {
            return false;
        };
        let drawn = state
            .cards_drawn_this_turn
            .get(&player)
            .map_or(&[][..], Vec::as_slice);
        (cast + 1..left)
            .rev()
            .map(|index| &changes[index])
            .take_while(|change| change.from_zone != Some(Zone::Stack))
            .any(|change| {
                change.from_zone == Some(Zone::Library)
                    && tutor.delivers.contains(&change.to_zone)
                    && change.owner == player
                    && self.unseen.contains(&change.object_id)
                    && !drawn.contains(&change.object_id)
                    && state
                        .objects
                        .get(&change.object_id)
                        .is_some_and(|card| reachable(card, player))
            })
    }

    /// Where each tutor the seat held at the root is at `state`. A tutor that
    /// left the hand any other way (discarded, put into the library, taken by
    /// another player), or was cast and found nothing, covers nothing. At a
    /// position in a later turn, where the moves that would tell are gone,
    /// every one counts as held: casting a tutor never scores below holding it.
    fn tutors_at<'a>(
        &'a self,
        state: &'a GameState,
        player: PlayerId,
    ) -> impl Iterator<Item = (&'a RootTutor, TutorAt)> + 'a {
        let later_turn = state.turn_number != self.turn;
        self.tutors.iter().filter_map(move |tutor| {
            let card = state.objects.get(&tutor.id)?;
            let at = match card.zone {
                Zone::Hand if card.owner == player => TutorAt::Held,
                Zone::Stack => TutorAt::Held,
                _ if later_turn => TutorAt::Held,
                _ if self.found_by(tutor, state, player) => TutorAt::Found,
                _ => return None,
            };
            Some((tutor, at))
        })
    }
}

/// The cards in `view`'s seat's hand at `state` whose library search can find a
/// card of one of its combos, each tested against the printed cards of its
/// deck list ([`DeckProbe`]) as [`super::plan::ComboRoles`] tests a tutor.
fn root_tutors(view: &PursuitView, state: &GameState) -> Vec<RootTutor> {
    let player = view.player;
    let searching: Vec<_> = state.players[player.0 as usize]
        .hand
        .iter()
        .filter_map(|id| state.objects.get(id))
        .map(|card| (card, library_search_filters(card)))
        .filter(|(_, filters)| !filters.is_empty())
        .collect();
    if searching.is_empty() {
        return Vec::new();
    }
    let mut names: Vec<&str> = Vec::new();
    for name in view.combos.iter().flat_map(PursuedCombo::cards) {
        if !names.iter().any(|seen| seen.eq_ignore_ascii_case(name)) {
            names.push(name);
        }
    }
    let Some(probe) = DeckProbe::new(state, player, names.iter().copied()) else {
        return Vec::new();
    };
    searching
        .into_iter()
        .filter_map(|(card, filters)| {
            let finds: Vec<String> = names
                .iter()
                .filter(|name| probe.finds(card.id, &filters, name))
                .map(|name| name.to_string())
                .collect();
            (!finds.is_empty()).then(|| RootTutor {
                id: card.id,
                finds,
                delivers: library_search_deliveries(card),
            })
        })
        .collect()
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
        let Some(reach) = Reach::new(state, player, Some(&root.unseen)) else {
            return 0.0;
        };
        let tutors: Vec<(&RootTutor, TutorAt)> = root.tutors_at(state, player).collect();
        combos
            .iter()
            .filter_map(|combo| reach.missing(combo))
            .map(|missing| share(missing, &tutors))
            .fold(0.0, f64::max)
    }
}

/// A live combo's share of an assembled one, given the cards it is `missing`
/// and where the seat's root tutors are.
///
/// Each tutor covers at most one card and each card is covered by at most one
/// tutor, so the cover is a matching of tutors to cards: a card a cast tutor
/// found is a whole step, one a tutor in hand can find half of one. The
/// matching grows by augmenting paths, the tutors that found a card first and
/// then the held ones, and a tutor once matched stays matched: so it holds as
/// many of the first as any matching can, and with them as many of the second
/// (the greedy choice on a transversal matroid), whatever order the tutors
/// were held in.
fn share(missing: Vec<&str>, tutors: &[(&RootTutor, TutorAt)]) -> f64 {
    let mut matching = TutorMatching {
        missing: &missing,
        tutors,
        owner: vec![None; missing.len()],
    };
    let found = (0..tutors.len())
        .filter(|&tutor| matches!(tutors[tutor].1, TutorAt::Found))
        .filter(|&tutor| matching.cover(tutor))
        .count();
    let held = (0..tutors.len())
        .filter(|&tutor| matches!(tutors[tutor].1, TutorAt::Held))
        .filter(|&tutor| matching.cover(tutor))
        .count();
    let uncovered = missing.len() - found - held;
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
            finish: Vec::new(),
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

    /// `state` after `spell` is cast (CR 601.2a: moved to the stack), `card` moves from the
    /// library to `to` as it resolves, and it leaves the stack (CR 608.2n).
    fn resolved(state: &GameState, spell: ObjectId, card: ObjectId, to: Zone) -> GameState {
        let cast = moved(state, spell, Zone::Stack);
        moved(&moved(&cast, card, to), spell, Zone::Graveyard)
    }

    /// A tutor in hand covers the card it finds at half a step; cast, and its resolution
    /// put a card the seat could not see into its hand, it found it; cast and answered, it
    /// found nothing, and a card the same line drew is no card it found. A piece lost where
    /// it cannot be cast from ends the combo's worth.
    #[test]
    fn a_tutor_covers_the_card_it_finds() {
        let (root, [basalt, ballista, tutor]) = tutor_board(["Power Artifact", "Swamp"]);
        let view = view_at(&root, &mana_session(&root));
        let held = view.progress(&root, P0);
        assert_eq!(held, (-0.5f64).exp2());

        let artifact = top(&root);
        let tutored = resolved(&root, tutor, artifact, Zone::Hand);
        assert_eq!(view.progress(&tutored, P0), 1.0);
        let countered = moved(&moved(&root, tutor, Zone::Stack), tutor, Zone::Graveyard);
        assert_eq!(view.progress(&countered, P0), 0.5);
        assert!(1.0 > held && held > 0.5);
        // Discarded to a looting draw: the draw found nothing.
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
                let drew_and_tutored = resolved(&drew, tutor, found, Zone::Hand);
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
            delivers: vec![Zone::Hand],
        };
        let demonic = tutor(1, &["Basalt Monolith", "Power Artifact"]);
        let fabricate = tutor(2, &["Basalt Monolith"]);
        let missing = || vec!["Basalt Monolith", "Power Artifact"];
        let both = (-2.0 * HELD_TUTOR_STEP).exp2();
        for held in [
            [(&demonic, TutorAt::Held), (&fabricate, TutorAt::Held)],
            [(&fabricate, TutorAt::Held), (&demonic, TutorAt::Held)],
        ] {
            assert_eq!(share(missing(), &held), both);
        }
        assert_eq!(
            share(missing(), &[(&demonic, TutorAt::Held)]),
            (-1.5f64).exp2()
        );
        // A cast Demonic Tutor that found a card takes the card only it can find, so
        // Fabricate in hand still covers Basalt Monolith, in either order.
        for cast in [
            [(&fabricate, TutorAt::Held), (&demonic, TutorAt::Found)],
            [(&demonic, TutorAt::Found), (&fabricate, TutorAt::Held)],
        ] {
            assert_eq!(share(missing(), &cast), (-HELD_TUTOR_STEP).exp2());
        }
        // Two cast tutors that found a card each cover both cards, whichever was cast first.
        let found_both = [(&fabricate, TutorAt::Found), (&demonic, TutorAt::Found)];
        assert_eq!(share(missing(), &found_both), 1.0);
        let reversed = [(&demonic, TutorAt::Found), (&fabricate, TutorAt::Found)];
        assert_eq!(share(missing(), &reversed), 1.0);
    }

    /// CR 608.2n: a tutor found a card only if its own resolution moved one the seat could
    /// not see out of its library into the zone it puts what it finds, and that card is in
    /// reach. A tutor countered while a land was fetched onto the battlefield, a tutor
    /// discarded while another spell put a card into the hand, and a tutor whose resolution
    /// the seat only drew during all found nothing; one that resolved and put a card into the
    /// hand found it. At a position in a later turn, where the moves that say so are gone, a
    /// cast tutor counts as held, never below it. Each is scored the same whichever card is on
    /// top of the library.
    #[test]
    fn a_cast_tutor_is_credited_only_with_what_its_own_resolution_found() {
        let scores: Vec<[f64; 6]> = [["Power Artifact", "Swamp"], ["Swamp", "Power Artifact"]]
            .into_iter()
            .map(|library| {
                let (mut root, [_, _, tutor]) = tutor_board(library);
                let impulse = create_object(
                    &mut root,
                    CardId(500),
                    P0,
                    "Impulse".to_string(),
                    Zone::Hand,
                );
                let view = view_at(&root, &mana_session(&root));
                let card = top(&root);
                let cast = moved(&root, tutor, Zone::Stack);

                let tutored = resolved(&root, tutor, card, Zone::Hand);
                let fetched = moved(
                    &moved(&cast, card, Zone::Battlefield),
                    tutor,
                    Zone::Graveyard,
                );
                let answered_above = moved(
                    &resolved(&cast, impulse, card, Zone::Hand),
                    tutor,
                    Zone::Graveyard,
                );
                let discarded = resolved(
                    &moved(&root, tutor, Zone::Graveyard),
                    impulse,
                    card,
                    Zone::Hand,
                );
                let drawn = moved(&drew(&cast), tutor, Zone::Graveyard);
                // The engine clears the turn's moves as the next turn begins; the score does
                // not rest on that, so they are left here.
                let next_turn = |state: &GameState| {
                    let mut state = state.clone();
                    state.turn_number += 1;
                    state
                };
                assert_eq!(
                    view.progress(&next_turn(&tutored), P0),
                    view.progress(&next_turn(&root), P0),
                    "a tutor cast in an earlier turn of the line scores as one held"
                );
                assert_eq!(
                    view.progress(&next_turn(&discarded), P0),
                    view.progress(&next_turn(&root), P0)
                );
                [
                    view.progress(&tutored, P0),
                    view.progress(&fetched, P0),
                    view.progress(&answered_above, P0),
                    view.progress(&discarded, P0),
                    view.progress(&drawn, P0),
                    view.progress(&next_turn(&tutored), P0),
                ]
            })
            .collect();
        assert_eq!(scores[0], scores[1]);
        assert_eq!(scores[0], [1.0, 0.5, 0.5, 0.5, 0.5, (-0.5f64).exp2()]);
    }

    /// A tutor in hand can find any card of the seat's combos, not only the ones missing where
    /// it began deciding: with every card in reach there, a line that loses Basalt Monolith
    /// back into the library still has Demonic Tutor to find it.
    #[test]
    fn a_held_tutor_covers_a_piece_that_left_reach_in_the_line() {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        let basalt = scenario.add_real_card(P0, "Basalt Monolith", Zone::Battlefield, db);
        scenario.add_real_card(P0, "Power Artifact", Zone::Hand, db);
        scenario.add_real_card(P0, "Walking Ballista", Zone::Hand, db);
        scenario.add_real_card(P0, "Demonic Tutor", Zone::Hand, db);
        scenario.add_real_card(P0, "Swamp", Zone::Library, db);
        scenario.add_real_card(P1, "Swamp", Zone::Library, db);
        let mut root = scenario.build().state().clone();
        crate::test_support::register_deck_lists(&mut root, Some(db));
        let view = view_at(&root, &mana_session(&root));
        assert_eq!(view.progress(&root, P0), 1.0);
        let bounced = moved(&root, basalt, Zone::Library);
        assert_eq!(view.progress(&bounced, P0), (-HELD_TUTOR_STEP).exp2());
    }

    /// Green Sun's Zenith ("Search your library for a green creature card with mana value X or
    /// less, put it onto the battlefield, then shuffle. Shuffle Green Sun's Zenith into its
    /// owner's library."): its resolution ends with it going from the stack into the library,
    /// not the graveyard. Cast for Dryad Arbor, a green creature land with mana value 0, it
    /// found it, whichever card is on top of the library.
    #[test]
    fn a_tutor_that_shuffles_itself_away_found_what_it_put_onto_the_battlefield() {
        let scores: Vec<[f64; 2]> = [["Dryad Arbor", "Swamp"], ["Swamp", "Dryad Arbor"]]
            .into_iter()
            .map(|library| {
                let db = crate::test_support::shared_integration_card_db();
                let mut scenario = GameScenario::new();
                scenario.add_real_card(P0, "Basalt Monolith", Zone::Battlefield, db);
                let zenith = scenario.add_real_card(P0, "Green Sun's Zenith", Zone::Hand, db);
                for name in library {
                    scenario.add_real_card(P0, name, Zone::Library, db);
                }
                scenario.add_real_card(P1, "Swamp", Zone::Library, db);
                let mut root = scenario.build().state().clone();
                crate::test_support::register_deck_lists(&mut root, Some(db));
                let session = AiSession::from_game(&root)
                    .with_combos(
                        P0,
                        vec![combo("arbor", &["Basalt Monolith", "Dryad Arbor"])],
                    )
                    .with_rehearsals(P0, [("arbor".to_string(), wins(&[]))]);
                let view = view_at(&root, &session);
                let cast = moved(&root, zenith, Zone::Stack);
                let fetched = moved(
                    &moved(&cast, top(&root), Zone::Battlefield),
                    zenith,
                    Zone::Library,
                );
                [view.progress(&root, P0), view.progress(&fetched, P0)]
            })
            .collect();
        assert_eq!(scores[0], scores[1]);
        assert_eq!(scores[0], [(-HELD_TUTOR_STEP).exp2(), 1.0]);
    }

    /// Only the line's own moves count: a tutor that resolved before the seat began deciding,
    /// whose card went back into the library and which came back to the hand, finds nothing
    /// when the line discards it and another spell puts that card into the hand.
    #[test]
    fn a_tutor_is_credited_only_with_a_find_of_the_line() {
        let (before, [_, _, tutor]) = tutor_board(["Power Artifact", "Swamp"]);
        let mut before = before;
        let impulse = create_object(
            &mut before,
            CardId(500),
            P0,
            "Impulse".to_string(),
            Zone::Hand,
        );
        let card = top(&before);
        let earlier = resolved(&before, tutor, card, Zone::Hand);
        let root = moved(&moved(&earlier, card, Zone::Library), tutor, Zone::Hand);
        let view = view_at(&root, &mana_session(&root));
        assert_eq!(view.progress(&root, P0), (-0.5f64).exp2());
        let discarded = resolved(
            &moved(&root, tutor, Zone::Graveyard),
            impulse,
            card,
            Zone::Hand,
        );
        assert_eq!(view.progress(&discarded, P0), 0.5);
    }
}
