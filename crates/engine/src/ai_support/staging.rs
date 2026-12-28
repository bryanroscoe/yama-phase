//! A practice position: a copy of a game in which one player already has some of
//! their own cards out, for analysis that asks "what could I do if I had these".
//!
//! This is not a game action and never touches the game it is given. An AI uses
//! it to rehearse a combination of cards before it has drawn them, so it knows
//! which of its deck's combinations it can actually play.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashSet};
use std::hash::{Hash, Hasher};

use super::candidates::sampled_numbers;
use crate::game::deck_loading::create_object_from_card_face;
use crate::game::game_object::GameObject;
use crate::game::payment_transaction::parked_payment;
use crate::game::printed_cards::populate_back_face_if_dfc;
use crate::game::visibility::{
    blank_unseen_object, identity_projection_for_viewer, redact_unseen_moves,
    viewer_has_private_access_to_player, IdentityProjection,
};
use crate::game::zone_pipeline::{move_object, ZoneMoveRequest, ZoneMoveResult};
use crate::types::ability::{ChosenAttribute, Effect, ThisWayCause, VoteVisibility};
use crate::types::card::CardFace;
use crate::types::card_type::{CoreType, Supertype};
use crate::types::game_state::{GameRng, GameState, WaitingFor};
use crate::types::identifiers::ObjectId;
use crate::types::player::PlayerId;
use crate::types::zones::Zone;

/// A copy of `state` holding only what `viewer` may know: every object whose
/// identity `viewer` may not look at is blanked, as a loop-shortcut proposal's
/// view is (CR 732.2a). That covers the cards of every library and of other
/// players' hands (CR 400.2, CR 401.2), cards exiled face down that `viewer`
/// may not examine (CR 406.3), and face-down permanents and spells another
/// player controls (CR 708.5). The copy can be played on, so an analysis that
/// starts from it cannot read a hidden card even by playing into it: a card it
/// draws or finds there is blank.
///
/// Nor can it read what the game's next random result will be (a coin flip,
/// CR 705.1; a die roll, CR 706.1; a shuffle): no player knows that. The copy's
/// generator is a fresh one with a fixed seed, so it is the same in two games
/// that differ only in their generators, and an analysis that wants to know
/// whether it relied on a random result compares
/// [`GameRng::uncertain_outcome_draws`](crate::types::game_state::GameRng::uncertain_outcome_draws)
/// before and after.
///
/// A blank card carries no commander designation either. CR 903.3 makes the
/// designation an attribute of the card that it keeps as it changes zones, but
/// a commander's owner may let it go into a library or a hand (CR 903.9b only
/// lets them put it into the command zone instead), and a shuffle or a draw
/// then moves it where no player may follow it (CR 401.2). Its designation on
/// a blank card would say which hidden card it is, so the copy keeps none of
/// it there: not the flag, not the tax shown on it, and no record the game
/// keys by that card (casts from the command zone, a declined return, the
/// combat damage it dealt). The turn's record of moves doesn't name a blank card
/// either where the move showed it to nobody (a draw).
///
/// What another player chose in secret is left out too: a number it has not
/// revealed yet (Wheel of Misfortune) is replaced by one `viewer` guesses, and a
/// secret vote (Truth or Consequences) is not counted.
pub fn known_position(state: &GameState, viewer: PlayerId) -> GameState {
    let projections = identity_projection_for_viewer(state, viewer);
    let mut view = blank_unseen(
        state,
        viewer,
        projections,
        &HashSet::new(),
        KNOWN_POSITION_SEED,
    );
    see_staged_payment(&mut view, state, |paid| known_position(paid, viewer));
    view
}

/// The position `viewer` decides from: [`known_position`], with the cards of its
/// own library it cannot see put in an order it imagines instead of blanked.
///
/// A player may not look at a library, its own included (CR 401.2), but knows
/// which cards it has left: the ones it registered that it has not seen
/// anywhere else. So those cards are real here, which is what lets an analysis
/// follow a library search or weigh a draw, and only their order is made up. A
/// card `viewer` knows the place of (one it looked at and put back, a revealed
/// top card) keeps that place. Where some card of `viewer`'s is out of its sight
/// elsewhere (exiled face down with no permission to look, CR 406.3; under a
/// face-down permanent another player controls, CR 708.5; from a shared library,
/// in another player's hand), `viewer` cannot tell which of its unseen cards
/// that is, so the library is filled from all of them, printed from the
/// registered deck list. The card elsewhere stays blank.
///
/// The order and the copy's generator are picked by a hash of the game's seed,
/// the turn and `viewer`. They are the same at every decision `viewer` takes in
/// a turn, so its plans hold together, and two games of the same decks imagine
/// different ones. They say nothing about the real order or the game's next
/// random result, which only the hidden cards and the real generator hold.
///
/// Opponents' hands and libraries are blank, so playing the copy on never plays
/// a card `viewer` has not seen.
pub fn imagined_position(state: &GameState, viewer: PlayerId) -> GameState {
    let projections = identity_projection_for_viewer(state, viewer);
    let library = state.library_of(viewer);
    let slots: HashSet<ObjectId> = library
        .iter()
        .copied()
        .filter(|id| projections.contains_key(id))
        .collect();
    let elsewhere: Vec<ObjectId> = projections
        .iter()
        .filter(|(id, projection)| {
            !matches!(projection, IdentityProjection::FaceDownRevealed)
                && !slots.contains(id)
                && could_be_in_library_of(state, **id, viewer)
        })
        .map(|(id, _)| *id)
        .collect();
    let imagined = imagined_library(state, viewer, &slots, &elsewhere);
    let mut view = blank_unseen(
        state,
        viewer,
        projections,
        &slots,
        imagination(state, viewer, &"generator"),
    );
    let mut next = imagined.into_iter();
    let order: im::Vector<ObjectId> = library
        .iter()
        .map(|id| {
            if !slots.contains(id) {
                return *id;
            }
            // One imagined card per slot, by construction.
            let Some((slot, printed)) = next.next() else {
                return *id;
            };
            if let Some(face) = printed {
                print_library_card(&mut view, viewer, slot, face);
            }
            slot
        })
        .collect();
    *view.library_of_mut(viewer) = order;
    // Printing a card takes an object id and gives it back. An object the copy
    // goes on to make gets the id the game would give it.
    view.next_object_id = state.next_object_id;
    see_staged_payment(&mut view, state, |paid| imagined_position(paid, viewer));
    view
}

/// CR 118.12: a payment made during a resolution and stopped at a choice is a
/// second position inside the game: what it has paid already (a card drawn, one
/// discarded) shows only there until it is complete. `view` carries that on from
/// what `see` makes of it, so an answer practised on `view` pays from the seat's
/// view too, and with the cards the payment really used so far.
fn see_staged_payment(
    view: &mut GameState,
    state: &GameState,
    see: impl FnOnce(&GameState) -> GameState,
) {
    let Some(transaction) = view.payment_transaction.as_deref_mut() else {
        return;
    };
    transaction.recovered = parked_payment(state).map(|mut parked| {
        parked.state = Box::new(see(&parked.state));
        // The game's log is for people to read, and its lines name cards.
        parked.log_entries.clear();
        Box::new(parked)
    });
}

/// Whether `viewer` must allow that the unseen card `id`, which is not in its
/// library, is one it would otherwise expect there: a card it owns, or, where
/// the format's players share one library (CR 400.1), any card drawn from it.
fn could_be_in_library_of(state: &GameState, id: ObjectId, viewer: PlayerId) -> bool {
    state.objects.get(&id).is_some_and(|card| {
        !card.is_token
            && !matches!(card.zone, Zone::Library | Zone::Command)
            && state.zone_storage_seat(Zone::Library, card.owner)
                == state.zone_storage_seat(Zone::Library, viewer)
    })
}

/// The cards `viewer` imagines in its library's unseen places (`slots`), top
/// first, one for each: the object that stands there and, where it stands for a
/// card that is really in `elsewhere`, the registered card to print on it.
///
/// Every candidate card is ranked by [`imagination`] over its name and which
/// copy of that name it is, so the result depends on which unseen cards there
/// are, not on where any of them is.
fn imagined_library<'a>(
    state: &'a GameState,
    viewer: PlayerId,
    slots: &HashSet<ObjectId>,
    elsewhere: &[ObjectId],
) -> Vec<(ObjectId, Option<&'a CardFace>)> {
    let mut unseen: Vec<(&str, ObjectId, Option<&CardFace>)> = slots
        .iter()
        .filter_map(|id| Some((state.objects.get(id)?.name.as_str(), *id, None)))
        .collect();
    unseen.extend(elsewhere.iter().filter_map(|id| {
        let face = registered_face(state, viewer, state.objects.get(id)?)?;
        Some((face.name.as_str(), *id, Some(face)))
    }));
    unseen.sort_unstable_by_key(|(name, id, _)| (*name, *id));
    let mut copy = 0;
    let mut previous = None;
    let mut ranked: Vec<(u64, usize)> = Vec::with_capacity(unseen.len());
    for (index, (name, _, _)) in unseen.iter().enumerate() {
        copy = if previous == Some(*name) { copy + 1 } else { 0 };
        previous = Some(*name);
        ranked.push((imagination(state, viewer, &(*name, copy)), index));
    }
    ranked.sort_unstable();
    ranked.truncate(slots.len());

    let mut spare: Vec<ObjectId> = slots.iter().copied().collect();
    spare.sort_unstable();
    let placed: HashSet<ObjectId> = ranked
        .iter()
        .map(|(_, index)| unseen[*index])
        .filter(|(_, _, face)| face.is_none())
        .map(|(_, id, _)| id)
        .collect();
    spare.retain(|id| !placed.contains(id));
    let mut spare = spare.into_iter();
    ranked
        .into_iter()
        .filter_map(|(_, index)| match unseen[index] {
            (_, id, None) => Some((id, None)),
            (_, _, Some(face)) => Some((spare.next()?, Some(face))),
        })
        .collect()
}

/// The card of `viewer`'s registered deck list that `card` is, by the name
/// printed on it: a face-down card has no name of its own (CR 708.2) and keeps
/// the printed one on its other face.
fn registered_face<'a>(
    state: &'a GameState,
    viewer: PlayerId,
    card: &GameObject,
) -> Option<&'a CardFace> {
    let name = match &card.back_face {
        Some(printed) if card.face_down => &printed.name,
        _ => &card.name,
    };
    let pool = state.deck_pool_of(viewer)?;
    pool.current_main
        .iter()
        .chain(pool.current_commander.iter())
        .map(|entry| &entry.card)
        .find(|face| face.name == *name)
}

/// Put the printed card `face` of `player`'s deck list into `game` as the
/// library card `slot`, in its place: same id, same position. The card gets
/// its other face from the game's card database where there is one (CR 712 +
/// CR 715).
pub fn print_library_card(
    game: &mut GameState,
    player: PlayerId,
    slot: ObjectId,
    face: &CardFace,
) -> Option<ObjectId> {
    let id = create_object_from_card_face(game, face, player);
    if let Some(db) = game.card_db.clone() {
        if let Some(object) = game.objects.get_mut(&id) {
            populate_back_face_if_dfc(object, db.arc(), face);
        }
    }
    game.library_of_mut(player).retain(|card| *card != id);
    let mut object = game.objects.remove(&id)?;
    object.id = slot;
    game.objects.insert(slot, object);
    Some(slot)
}

/// What `viewer` imagines about `subject` this turn: a hash over the game's
/// seed, the turn and `viewer`, so it is fixed for the turn and reads nothing
/// hidden about the position.
fn imagination(state: &GameState, viewer: PlayerId, subject: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    state.rng_seed.hash(&mut hasher);
    state.turn_number.hash(&mut hasher);
    viewer.hash(&mut hasher);
    subject.hash(&mut hasher);
    hasher.finish()
}

/// A clone of `state` with every object `projections` hides from `viewer`
/// blanked, but for the ones in `spared`, without what other players chose in
/// secret, and with a generator started from `seed`.
fn blank_unseen(
    state: &GameState,
    viewer: PlayerId,
    projections: BTreeMap<ObjectId, IdentityProjection>,
    spared: &HashSet<ObjectId>,
    seed: u64,
) -> GameState {
    let mut view = state.clone();
    view.rng_seed = seed;
    view.rng_word_pos = 0;
    view.rng = GameRng::seed_from_u64(seed);
    let mut unseen = HashSet::new();
    for (id, projection) in projections {
        if !spared.contains(&id) && blank_unseen_object(&mut view, id, projection) {
            forget_commander(&mut view, id);
            unseen.insert(id);
        }
    }
    redact_unseen_moves(&mut view, &unseen);
    forget_secret_choices(&mut view, state, viewer);
    view
}

/// Take what other players chose in secret in `state` out of `view`.
///
/// CR 101.4b lets a player know the choices made before theirs, and a card that
/// has them made secretly overrides that (CR 101.1). A number a player
/// has not revealed (`ChosenAttribute::Number`; the reveal turns it into
/// `RevealedNumber`) becomes one `viewer` imagines, from the numbers the current
/// prompt offers or, where it offers none, from the sample an AI picks its own
/// from. In a secret vote only `viewer`'s own ballots are left, and counted.
///
/// A choice kept on an object stays as it is. While an `OpponentGuess` prompt asks
/// for one (The Toymaker's Trap), an AI answers at random. The engine doesn't
/// record that another one is secret (Ominous Lockbox's number, A Killer Among
/// Us's creature type), so every seat's view shows it, a person's included.
fn forget_secret_choices(view: &mut GameState, state: &GameState, viewer: PlayerId) {
    let offered: Vec<u32> = match &state.waiting_for {
        WaitingFor::NamedChoice { options, .. } => options
            .iter()
            .filter_map(|option| option.parse().ok())
            .collect(),
        _ => Vec::new(),
    };
    let sample = if offered.is_empty() {
        sampled_numbers(state, 0)
    } else {
        offered
    };
    for player in view.players.iter_mut() {
        if viewer_has_private_access_to_player(state, viewer, player.id) {
            continue;
        }
        for (index, attribute) in player.chosen_attributes.iter_mut().enumerate() {
            if let ChosenAttribute::Number(number) = attribute {
                let pick = imagination(state, viewer, &("number", player.id, index));
                *number = sample[(pick % sample.len() as u64) as usize];
            }
        }
    }
    if let WaitingFor::VoteChoice {
        tallies,
        ballots,
        visibility: VoteVisibility::Secret,
        ..
    } = &mut view.waiting_for
    {
        ballots.retain(|(voter, _)| viewer_has_private_access_to_player(state, viewer, *voter));
        tallies.fill(0);
        for (_, choice) in ballots.iter() {
            if let Some(tally) = tallies.get_mut(*choice as usize) {
                *tally += 1;
            }
        }
    }
}

/// Remove every commander attribute of the blank card `id` in `view`
/// ([`known_position`]).
fn forget_commander(view: &mut GameState, id: ObjectId) {
    if let Some(object) = view.objects.get_mut(&id) {
        object.is_commander = false;
        object.commander_tax = None;
        object.signature_spell = None;
    }
    view.commander_cast_count.remove(&id);
    view.commander_cast_owners.remove(&id);
    view.commander_declined_zone_return.remove(&id);
    view.commander_damage.retain(|entry| entry.commander != id);
}

/// The seed of every [`known_position`]'s generator.
const KNOWN_POSITION_SEED: u64 = 0;

/// CR 608.2c: the producer action a resolving `effect` stamps on the objects it
/// moves into its resolution's tracked set ("exiled this way"), as the resolver
/// reads it, for an analysis that follows a card through an ability's
/// instructions.
pub fn this_way_cause(effect: &Effect) -> Option<ThisWayCause> {
    crate::game::effects::this_way_cause_for_effect(effect)
}

/// What a practice position holds beyond the game it was copied from.
#[derive(Debug, Clone, Copy)]
pub struct PracticeSetup<'a> {
    /// Cards put onto the battlefield untapped, as though they had entered on an
    /// earlier turn: nothing triggers on their entering.
    pub battlefield: &'a [ObjectId],
    /// The player's hand: these cards. Anything else in it is put into the
    /// library, so what the player happens to hold doesn't change what the
    /// position shows; a card that can't go there without a choice being made
    /// for it (a commander, CR 903.9b) stays in hand.
    pub hand: &'a [ObjectId],
    /// How many lands from the player's library are put onto the battlefield
    /// untapped beside them, one of each name before a second of any, basic
    /// lands first, and a land that adds mana with nothing watching it tap
    /// before one that doesn't. A land that cannot enter without a choice is
    /// passed over.
    pub lands: usize,
}

/// A copy of `state` with `setup` applied for `player`, or `None` when it cannot
/// be built: a card is not `player`'s, is somewhere other than their library or
/// hand, or cannot enter without a choice being made for it (an "as this enters"
/// choice, an Aura with nothing chosen to enchant), or a card for the hand
/// cannot be put there.
///
/// Every move goes through the zone-change pipeline, so replacement effects on
/// entering apply. The events of the moves are dropped, which is what makes the
/// cards "already there": no enters trigger is put on the stack.
pub fn practice_position(
    state: &GameState,
    player: PlayerId,
    setup: &PracticeSetup<'_>,
) -> Option<GameState> {
    let mut copy = state.clone();
    let movable = |copy: &GameState, id: ObjectId| {
        copy.objects.get(&id).is_some_and(|object| {
            object.owner == player && matches!(object.zone, Zone::Library | Zone::Hand)
        })
    };
    if !setup
        .battlefield
        .iter()
        .chain(setup.hand)
        .all(|id| movable(&copy, *id))
    {
        return None;
    }

    for id in setup.battlefield {
        if !enter_ahead(&mut copy, *id) {
            return None;
        }
    }
    // A land that asks something as it enters (a land that may be paid for, one
    // that names a type) is passed over for the next: the position needs mana,
    // not that land. Each is tried on a copy, since a move that stops for a
    // choice leaves that choice pending.
    let mut placed = 0;
    for id in practice_lands(&copy, player, setup) {
        if placed == setup.lands {
            break;
        }
        let mut trial = copy.clone();
        if enter_ahead(&mut trial, id) {
            copy = trial;
            placed += 1;
        }
    }
    let mut events = Vec::new();
    let held: Vec<ObjectId> = copy
        .players
        .iter()
        .find(|seat| seat.id == player)
        .map(|seat| seat.hand.iter().copied().collect())
        .unwrap_or_default();
    for id in held {
        if setup.hand.contains(&id) {
            continue;
        }
        // Tried on a copy: a move that stops for a choice leaves it pending.
        let mut trial = copy.clone();
        let request = ZoneMoveRequest::effect(id, Zone::Library, id);
        if matches!(
            move_object(&mut trial, request, &mut events),
            ZoneMoveResult::Done
        ) {
            copy = trial;
        }
    }
    for id in setup.hand {
        if copy.objects.get(id)?.zone == Zone::Hand {
            continue;
        }
        let request = ZoneMoveRequest::effect(*id, Zone::Hand, *id);
        if !matches!(
            move_object(&mut copy, request, &mut events),
            ZoneMoveResult::Done
        ) || copy.objects.get(id)?.zone != Zone::Hand
        {
            return None;
        }
    }
    Some(copy)
}

/// Put `id` onto the battlefield of `copy` untapped, as though it had entered
/// on an earlier turn. `false` when the move stopped for a choice or a
/// replacement sent the card somewhere else; `copy` is then not to be used.
fn enter_ahead(copy: &mut GameState, id: ObjectId) -> bool {
    let mut events = Vec::new();
    let request = ZoneMoveRequest::effect(id, Zone::Battlefield, id);
    if !matches!(
        move_object(copy, request, &mut events),
        ZoneMoveResult::Done
    ) {
        return false;
    }
    let entered = copy.turn_number.saturating_sub(1);
    let Some(object) = copy.objects.get_mut(&id) else {
        return false;
    };
    if object.zone != Zone::Battlefield {
        return false;
    }
    object.entered_battlefield_turn = Some(entered);
    object.summoning_sick = false;
    object.tapped = false;
    crate::game::trigger_index::reindex_object_triggers(copy, id);
    true
}

/// The lands a practice position may take from `player`'s library, in the
/// order it takes them: one of each name before a second of any, basic lands
/// first, so a deck of several colors gets each of them. Within each of those
/// tiers a clean land ([`clean_practice_land`]) comes before one that is not,
/// which is taken only once the clean ones run out. Cards the setup already
/// places are left alone.
fn practice_lands(state: &GameState, player: PlayerId, setup: &PracticeSetup<'_>) -> Vec<ObjectId> {
    let Some(seat) = state.players.iter().find(|seat| seat.id == player) else {
        return Vec::new();
    };
    // (copies of this name already listed, not basic, not clean, library position)
    let mut lands: Vec<((usize, bool, bool, usize), ObjectId)> = Vec::new();
    let mut seen: Vec<(&str, usize)> = Vec::new();
    for (position, id) in seat.library.iter().enumerate() {
        let Some(object) = state.objects.get(id) else {
            continue;
        };
        if !object.card_types.core_types.contains(&CoreType::Land)
            || setup.battlefield.contains(id)
            || setup.hand.contains(id)
        {
            continue;
        }
        let basic = object.card_types.supertypes.contains(&Supertype::Basic);
        let copies = match seen.iter_mut().find(|(name, _)| *name == object.name) {
            Some((_, count)) => {
                *count += 1;
                *count - 1
            }
            None => {
                seen.push((object.name.as_str(), 1));
                0
            }
        };
        let clean = clean_practice_land(state, object, player);
        lands.push(((copies, !basic, !clean, position), *id));
    }
    lands.sort_unstable_by_key(|(key, _)| *key);
    lands.into_iter().map(|(_, id)| id).collect()
}

/// A land the practice position can tap for mana and nothing else: one that
/// would add mana by tapping alone in `state` as it is now (no other cost, no
/// unmet condition or restriction, and no damage or other effect as the
/// ability resolves; CR 106.5 + CR 106.7: a land that adds what an opponent's
/// lands could produce adds nothing while no opponent controls a land), and
/// that has no trigger watching it tap or make mana
/// (CR 106.12a + CR 605.1b + CR 701.26a), which would put an ability on the
/// stack or change a life total in the middle of a rehearsal.
fn clean_practice_land(state: &GameState, land: &GameObject, player: PlayerId) -> bool {
    crate::game::mana_sources::object_taps_cleanly_for_mana_now(state, land, player)
        && !land.trigger_definitions.iter_all().any(|entry| {
            crate::game::mana_sources::trigger_mode_observes_mana_activation(
                &entry.definition().mode,
            )
        })
}
