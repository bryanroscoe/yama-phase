//! Turn-one artifact mana in an opening hand with one land.
//!
//! CR 103.5: a hand with one land is usually a mulligan, but one that also
//! holds artifact mana it can put on the battlefield and tap on its first turn
//! (a zero-cost rock, or a one-cost rock the land pays for) has the mana of a
//! two-land hand. [`one_land_fast_mana`] proves that from the cards' parsed
//! abilities, never from their names, and fails closed on anything it cannot
//! prove from the hand alone:
//!
//! - the rock's mana ability (CR 605.1a) may cost only tapping or sacrificing
//!   the rock itself (a cost that discards the hand like Lion's Eye Diamond or
//!   spends anything else does not count; an artifact creature without haste
//!   cannot tap on turn one, CR 302.6) and must have no spend restrictions
//!   (CR 106.6 — Jeweled Lotus is only for casting a commander);
//! - an activation restriction (CR 602.1b) must hold on the turn-one board,
//!   the land and the artifacts the hand can put there (Mox Opal's metalcraft
//!   holds only with three artifacts);
//! - the ability must make mana there: a fixed positive amount, or a count
//!   that resolves above zero on that board (Everflowing Chalice cast from
//!   the hand has no charge counters and makes nothing);
//! - the rock must be cast for a payable cost (CR 118.6, CR 202.1b) with no
//!   {X} in it (CR 107.3): a card with no mana cost (Lotus Bloom) is not cast
//!   from the hand, one whose X is 0 in the hand (CR 202.3e, Astral Cornucopia)
//!   enters with nothing to make mana with, and duplicate legendary rocks
//!   obey the legend rule (CR 704.5j);
//! - the land face (including modal DFC land back faces, CR 712.12) must enter
//!   and remain on the battlefield through both entry replacements (Lotus Vale
//!   and Lake of the Dead sacrifice permanents on turn one that the hand
//!   lacks) and its own enters triggers (CR 603.6a — Simic Growth Chamber,
//!   Coral Atoll, and Lotus Field bounce or sacrifice the lone land) and have
//!   an unrestricted (CR 106.6), non-summoning-sick (CR 302.6 — Dryad Arbor),
//!   positive-yielding mana ability it can pay and activate on the turn-one
//!   board (Dark Depths, Maze of Ith, Temple of the False God, Cabal Coffers,
//!   an empty-board Gaea's Cradle, and lands whose dynamic type set is empty
//!   like Reflecting Pool, Exotic Orchard, or Meteor Crater leave the hand
//!   unread, CR 106.5, CR 106.7); and a land whose enters-tapped replacement
//!   applies on turn one (CR 614.12 — Remote Isle, Hagra Mauling // Hagra
//!   Broodpit, a checkland with no other lands, or a reveal land like Port
//!   Town with nothing matching in hand per CR 701.20b, unlike fast lands,
//!   optional tap replacements like Echoing Deeps, or shock/bolt lands when
//!   the player's life exceeds the payment per CR 119.4) pays for no one-cost
//!   rock;
//! - a rock that enters only by discarding a card instead (Mox Diamond) needs
//!   a spare card its discard filter accepts, other than the hand's one land,
//!   since spending the land would leave the hand no better off;
//! - a rock whose colors come from a card it exiles from the hand (Chrome
//!   Mox) needs a colored nonland card to exile, and its colors are that
//!   card's;
//! - a rock whose colors depend on other permanents (Mox Amber) or on
//!   anything else the hand cannot show is not counted.
//!
//! The hand must also hold a spell, other than those rocks and the cards they
//! discard or exile, that the land and the rocks can cast early.

use engine::game::combat::has_summoning_sickness;
use engine::game::filter::{matches_target_filter, FilterContext};
use engine::game::game_object::GameObject;
use engine::game::mana_abilities::is_mana_ability;
use engine::game::mana_sources::activatable_land_mana_options;
use engine::game::printed_cards::swap_object_faces;
use engine::game::quantity::resolve_quantity;
use engine::game::replacement::{find_applicable_replacements, replacement_registry};
use engine::game::restrictions::check_activation_restrictions;
use engine::types::ability::{
    AbilityCost, AbilityDefinition, AbilityKind, ActivationRestriction, Effect, ManaProduction,
    QuantityExpr, ReplacementMode, SacrificeSelection, TapStateChange, TargetFilter,
};
use engine::types::card_type::{CoreType, Supertype};
use engine::types::game_state::{GameState, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaCost, ManaCostShard, ManaType};
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::proposed_event::ProposedEvent;
use engine::types::replacements::ReplacementEvent;
use engine::types::triggers::TriggerMode;
use engine::types::zones::Zone;

use super::keepables_by_land_count::{spell_colors_available, spell_face_is_early_castable};
use super::{has_spell_face, is_land_source, modal_back_face};
use crate::ability_chain::collect_chain_effects;

/// The mana a one-land opening hand has on its first turn with its artifact
/// mana sources ([`one_land_fast_mana`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OneLandMana {
    /// The land and each artifact mana source the hand can tap on its first
    /// turn.
    pub(super) sources: i64,
    /// Every color those sources can make.
    pub(super) colors: Vec<ManaType>,
    /// Some source can make two or more colors.
    pub(super) two_or_more_color_source: bool,
    /// Of the hand's cards, the artifact mana sources.
    pub(super) rocks: Vec<ObjectId>,
}

/// For an opening `hand` with exactly one land: its mana on its first turn,
/// counting the artifact mana sources it can put on the battlefield and tap
/// that turn (see the module docs), when it has at least one and also holds a
/// spell those sources can cast early. `None` otherwise.
pub(super) fn one_land_fast_mana(hand: &[ObjectId], state: &GameState) -> Option<OneLandMana> {
    let cards: Vec<&GameObject> = hand.iter().filter_map(|id| state.objects.get(id)).collect();
    let player = cards.first()?.controller;
    let mut lands = cards.iter().copied().filter(|card| is_land_source(card));
    let land = lands.next()?;
    if lands.next().is_some() {
        return None;
    }
    let pre_land_board = turn_one_pre_land_board(state, player, land.id);
    let land_face = pre_land_board.objects.get(&land.id).unwrap_or(land);
    // CR 614.12 + CR 712.12: evaluate whether the land face enters tapped or
    // cannot enter the battlefield on turn one (using its modal back face if
    // the front face is a spell).
    let land_enters_untapped = match land_entry_state(&pre_land_board, land.id, &cards, player) {
        LandEntry::Untapped => true,
        LandEntry::Tapped => false,
        LandEntry::Blocked => return None,
    };

    let mut entering: Vec<&GameObject> = Vec::new();
    let mut spent: Vec<ObjectId> = vec![land.id];
    let mut discarded: Vec<ObjectId> = Vec::new();
    let artifacts: Vec<&GameObject> = cards
        .iter()
        .copied()
        .filter(|card| {
            card.card_types.core_types.contains(&CoreType::Artifact) && !is_land_source(card)
        })
        .collect();
    // CR 202.3: what the hand casts on its first turn. Every zero-cost
    // artifact that can enter; then verify the land survives its enters
    // triggers (CR 603.6a) and makes unrestricted mana on turn one before
    // selecting a one-cost artifact. CR 118.6 + CR 202.1b: a card with no mana
    // cost (Lotus Bloom, Sol Talisman) has an unpayable cost, not a cost of
    // {0}, so it is not cast from the hand. CR 704.5j: skip duplicate
    // legendary permanents sharing a name on the turn-one battlefield.
    for artifact in artifacts
        .iter()
        .filter(|card| has_payable_cost(card) && card.mana_cost.mana_value() == 0)
    {
        if conflicts_with_legend_rule(
            artifact,
            std::iter::once(land_face).chain(entering.iter().copied()),
        ) {
            continue;
        }
        if let Some(fodder) = entry_fodder(artifact, &cards, &spent, state) {
            entering.push(artifact);
            spent.extend(fodder);
            discarded.extend(fodder);
        }
    }
    let pre_one_cost_board = turn_one_board(state, player, land.id, &entering);
    if !land_survives_etb_triggers(&pre_one_cost_board, land.id, player) {
        return None;
    }
    let land_colors = land_usable_mana(&pre_one_cost_board, player, land.id)?;
    let pre_one_cost_count = entering.len();

    let one_cost = |card: &&&GameObject| {
        land_enters_untapped
            && has_payable_cost(card)
            && card.mana_cost.mana_value() == 1
            && !conflicts_with_legend_rule(
                card,
                std::iter::once(land_face).chain(entering.iter().copied()),
            )
            && spell_colors_available(&card.mana_cost, &land_colors, land_colors.len() >= 2)
            && entry_fodder(card, &cards, &spent, state) == Some(None)
    };
    let mut board_override = None;
    if let Some((artifact, candidate_board)) = artifacts.iter().filter(one_cost).find_map(|card| {
        let mut with_card = entering.clone();
        with_card.push(card);
        let candidate_board = turn_one_board(state, player, land.id, &with_card);
        usable_production(card, &candidate_board, player)
            .is_some()
            .then_some((*card, candidate_board))
    }) {
        entering.push(artifact);
        board_override = Some(candidate_board);
    } else if let Some(artifact) = artifacts.iter().find(one_cost) {
        entering.push(artifact);
    }
    spent.extend(entering.iter().map(|card| card.id));

    let board = match board_override {
        Some(board) => board,
        None if entering.len() == pre_one_cost_count => pre_one_cost_board,
        None => turn_one_board(state, player, land.id, &entering),
    };
    let mut tally = Tally {
        colors: land_colors.clone(),
        two_or_more_color_source: land_colors.len() >= 2,
        counted: Vec::new(),
        exiled: Vec::new(),
    };
    let mut exiling: Vec<(ObjectId, TargetFilter)> = Vec::new();
    for artifact in &entering {
        match usable_production(artifact, &board, player) {
            Some(Production::Known(made)) => tally.add(artifact.id, &made),
            Some(Production::ExiledCardColors(filter)) => exiling.push((artifact.id, filter)),
            None => {}
        }
    }
    let hand = OpeningHand {
        state,
        cards: &cards,
        land: land.id,
        spent: &spent,
        discarded: &discarded,
    };
    hand.with_exiles(&exiling, tally)
}

/// The artifact mana a one-land opening `hand` casts and taps on its first
/// turn ([`one_land_fast_mana`]): the mana that makes the hand function, for
/// the cards it puts on the bottom (CR 103.5). Empty for any other hand.
pub(crate) fn one_land_fast_mana_rocks(hand: &[ObjectId], state: &GameState) -> Vec<ObjectId> {
    one_land_fast_mana(hand, state)
        .map(|mana| mana.rocks)
        .unwrap_or_default()
}

/// The fast mana of `player`'s opening `hand`, for the cards it puts on the
/// bottom (CR 103.5): each nonland card cast for a fixed cost (CR 118.6 +
/// CR 202.1b, no {X}: CR 107.3) of at most two mana (CR 202.3) with a mana
/// ability (CR 605.1a) whose cost spends nothing but the card itself and
/// whose mana may be spent on anything (CR 106.6): a Mox, Sol Ring, Arcane
/// Signet, a Talisman, a mana creature. A mana creature counts though it
/// cannot tap the turn it enters (CR 302.6): it makes mana from the next. A
/// mana ability that also discards the hand or spends anything else does not
/// count, nor mana spent only on some spells (Jeweled Lotus), nor does a
/// restriction on when it may be activated (CR 602.1b) rule a card out: an
/// opening hand plays over several turns. What the card needs from the rest
/// of the hand, the hand must hold:
///
/// - a condition on activating the ability (CR 602.1b: Mox Opal's metalcraft)
///   holds with every permanent card of the hand on the battlefield
///   ([`opening_hand_board`]); a commander starts the game in the command zone
///   (CR 903.6) and is there only when it is cast for nothing (CR 903.8: a
///   payable mana cost of `{0}`);
/// - mana of a color among permanents (Mox Amber) needs a colored (CR 105.2)
///   permanent of the filter on that battlefield;
/// - mana of the colors of a card exiled from the hand as the card enters
///   (Chrome Mox) needs a colored card the exile can take, and a card that
///   enters only by discarding one (CR 614.1a: Mox Diamond) one to discard
///   other than a land the hand keeps to play: discarding its only land
///   leaves it no better off;
/// - mana of a color in the commander's color identity (Arcane Signet) needs
///   a commander (CR 903.4f: without one it makes nothing) whose color
///   identity has a color (CR 903.4: a colorless commander's has none);
/// - mana counted from permanents (Rofellos, Llanowar Emissary's Forests)
///   needs a count above zero on that battlefield.
///
/// A card spent as a source enters (discarded or exiled) is spent once and is
/// not on that battlefield: two Chrome Moxes need two colored cards to exile,
/// and Mox Amber cannot read the legend Chrome Mox exiles. CR 704.5j: of two
/// legendary cards of one name only one stays on the battlefield, so only the
/// first is fast mana, and only the first is on the board.
pub(crate) fn cheap_mana_sources(
    hand: &[ObjectId],
    state: &GameState,
    player: PlayerId,
) -> Vec<ObjectId> {
    let cards: Vec<&GameObject> = hand.iter().filter_map(|id| state.objects.get(id)).collect();
    // The cheap mana-source candidates: what each could need from the rest of
    // the hand is asked as the hand is counted.
    let candidates: Vec<ObjectId> = cards
        .iter()
        .filter(|card| is_cheap_mana_source_candidate(card))
        .map(|card| card.id)
        .collect();
    // A count that read a card a later source spends as it enters (Mox Amber
    // the legend Chrome Mox exiles) is counted again with that card off the
    // board, until no card it spends is on the board. The cards off the
    // board only grow, so this ends.
    let mut off_board: Vec<ObjectId> = Vec::new();
    loop {
        let (sources, spent) =
            count_cheap_mana_sources(&cards, &candidates, &off_board, state, player);
        let newly_spent: Vec<ObjectId> = spent
            .into_iter()
            .filter(|id| !off_board.contains(id))
            .collect();
        if newly_spent.is_empty() {
            return sources;
        }
        off_board.extend(newly_spent);
    }
}

/// Whether `card` is a nonland card cast for a fixed cost of at most two mana
/// with a fast mana ability: what [`cheap_mana_sources`] counts when the rest
/// of the hand supplies what that ability needs.
pub(crate) fn is_cheap_mana_source_candidate(card: &GameObject) -> bool {
    !is_land_source(card)
        && has_payable_cost(card)
        && card.mana_cost.mana_value() <= 2
        && card.abilities.iter().any(is_fast_mana_ability)
}

/// [`cheap_mana_sources`]'s count of the hand (`cards`), in order, on the
/// [`opening_hand_board`] without the cards `off_board`: the sources counted,
/// and the cards they spend as they enter.
fn count_cheap_mana_sources(
    cards: &[&GameObject],
    candidates: &[ObjectId],
    off_board: &[ObjectId],
    state: &GameState,
    player: PlayerId,
) -> (Vec<ObjectId>, Vec<ObjectId>) {
    let built = std::cell::OnceCell::new();
    let board = || built.get_or_init(|| opening_hand_board(state, player, cards, off_board));
    // The cards spoken for: the land the hand plays, each source counted, and
    // the card each spends as it enters.
    let mut claimed: Vec<ObjectId> = cards
        .iter()
        .find(|card| is_land_source(card))
        .map(|card| card.id)
        .into_iter()
        .collect();
    let mut sources: Vec<&GameObject> = Vec::new();
    let mut spent: Vec<ObjectId> = Vec::new();
    for card in cards.iter().copied() {
        if !candidates.contains(&card.id)
            || claimed.contains(&card.id)
            || conflicts_with_legend_rule(card, sources.iter().copied())
        {
            continue;
        }
        let Some(discarded) = entry_fodder(card, cards, &claimed, state) else {
            continue;
        };
        let exiled = exiled_on_entry(card, cards, &claimed, candidates, state);
        let makes_mana = card.abilities.iter().enumerate().any(|(index, ability)| {
            is_fast_mana_ability(ability)
                && activation_conditions_hold(card, index, ability, player, board)
                && hand_supplies_its_colors(card, ability, exiled, state, player, board)
                && hand_supplies_its_count(card, ability, state, player, board)
        });
        if makes_mana {
            claimed.push(card.id);
            claimed.extend(discarded.into_iter().chain(exiled));
            spent.extend(discarded.into_iter().chain(exiled));
            sources.push(card);
        }
    }
    let sources = sources.into_iter().map(|card| card.id).collect();
    (sources, spent)
}

/// Whether `ability` is a mana ability (CR 605.1a) whose cost spends nothing
/// but its source and whose mana may be spent on anything (CR 106.6).
fn is_fast_mana_ability(ability: &AbilityDefinition) -> bool {
    ability.kind == AbilityKind::Activated
        && is_mana_ability(ability)
        && ability
            .cost
            .as_ref()
            .is_some_and(|cost| costs_only_itself(cost, false))
        && matches!(&*ability.effect, Effect::Mana { restrictions, .. } if restrictions.is_empty())
}

/// The card of the opening hand (`cards`) that `card` exiles as it enters
/// ([`exiles_from_hand_on_entry`]): a colored (CR 105.2) card of its filter
/// not `claimed`, preferring one that is no cheap mana-source candidate
/// (`candidates`), then one that is no legendary permanent, which another
/// source may read on the board (Mox Amber). None when it exiles nothing or
/// finds no such card.
fn exiled_on_entry(
    card: &GameObject,
    cards: &[&GameObject],
    claimed: &[ObjectId],
    candidates: &[ObjectId],
    state: &GameState,
) -> Option<ObjectId> {
    let filter = exiles_from_hand_on_entry(card)?;
    let context = FilterContext::from_source(state, card.id);
    cards
        .iter()
        .filter(|other| {
            other.id != card.id
                && !claimed.contains(&other.id)
                && !other.color.is_empty()
                && matches_target_filter(state, other.id, &filter, &context)
        })
        .min_by_key(|other| {
            let legendary_permanent = is_permanent_card(other)
                && other.card_types.supertypes.contains(&Supertype::Legendary);
            (candidates.contains(&other.id), legendary_permanent)
        })
        .map(|other| other.id)
}

/// CR 602.1b: whether the conditions on activating `card`'s ability at `index`
/// hold on the `board` its opening hand builds. Restrictions on when it may be
/// activated are not asked.
fn activation_conditions_hold<'a>(
    card: &GameObject,
    index: usize,
    ability: &AbilityDefinition,
    player: PlayerId,
    board: impl Fn() -> &'a GameState,
) -> bool {
    let conditions: Vec<ActivationRestriction> = ability
        .activation_restrictions
        .iter()
        .filter(|restriction| {
            matches!(restriction, ActivationRestriction::RequiresCondition { .. })
        })
        .cloned()
        .collect();
    conditions.is_empty()
        || check_activation_restrictions(board(), player, card.id, index, &conditions).is_ok()
}

/// Whether the opening hand supplies the colors `card`'s mana `ability` reads
/// from other cards: a colored (CR 105.2) permanent of the filter on the
/// `board` the hand builds, the card it `exiled` as it enters
/// ([`exiled_on_entry`]), or a commander (CR 903.4f) with a color in its
/// color identity (CR 903.4). An ability that reads no other card needs
/// nothing.
fn hand_supplies_its_colors<'a>(
    card: &GameObject,
    ability: &AbilityDefinition,
    exiled: Option<ObjectId>,
    state: &GameState,
    player: PlayerId,
    board: impl Fn() -> &'a GameState,
) -> bool {
    let Effect::Mana { produced, .. } = &*ability.effect else {
        return true;
    };
    match produced {
        ManaProduction::AnyOneColorAmongPermanents { filter, .. }
        | ManaProduction::DistinctColorsAmongPermanents { filter } => {
            let board = board();
            let context = FilterContext::from_source(board, card.id);
            board.battlefield.iter().any(|id| {
                board.objects.get(id).is_some_and(|object| {
                    object.controller == player
                        && !object.color.is_empty()
                        && matches_target_filter(board, *id, filter, &context)
                })
            })
        }
        ManaProduction::ChoiceAmongExiledColors { .. } => exiled.is_some(),
        ManaProduction::AnyInCommandersColorIdentity { .. } => {
            !engine::game::commander::commander_color_identity(state, player).is_empty()
        }
        _ => true,
    }
}

/// Whether each amount of mana `card`'s mana `ability` makes is above zero
/// on the `board` the opening hand builds (Rofellos, Llanowar Emissary counts
/// the Forests there). A fixed amount is read without building the board.
fn hand_supplies_its_count<'a>(
    card: &GameObject,
    ability: &AbilityDefinition,
    state: &GameState,
    player: PlayerId,
    board: impl Fn() -> &'a GameState,
) -> bool {
    let Effect::Mana { produced, .. } = &*ability.effect else {
        return true;
    };
    let mut counts_the_board = false;
    produced.for_each_quantity_expr(&mut |count| {
        counts_the_board |= !matches!(count, QuantityExpr::Fixed { .. });
    });
    let read_on = if counts_the_board { board() } else { state };
    counts_positive(produced, read_on, player, card.id)
}

/// The sources counted so far while [`one_land_fast_mana`] tries which card
/// each exiling rock takes.
#[derive(Clone)]
struct Tally {
    colors: Vec<ManaType>,
    two_or_more_color_source: bool,
    /// The rocks counted.
    counted: Vec<ObjectId>,
    /// The cards the counted rocks exile as they enter.
    exiled: Vec<ObjectId>,
}

impl Tally {
    fn add(&mut self, rock: ObjectId, made: &[ManaType]) {
        self.two_or_more_color_source |= made.len() >= 2;
        for color in made {
            if !self.colors.contains(color) {
                self.colors.push(*color);
            }
        }
        self.counted.push(rock);
    }
}

/// The one-land hand [`one_land_fast_mana`] reads.
struct OpeningHand<'a> {
    state: &'a GameState,
    cards: &'a [&'a GameObject],
    land: ObjectId,
    /// The land, the artifacts that enter, and what their entry spends.
    spent: &'a [ObjectId],
    /// The cards the entering artifacts discard to enter (CR 614.1a).
    discarded: &'a [ObjectId],
}

impl OpeningHand<'_> {
    /// The hand's first-turn mana once each rock of `exiling` exiles a card
    /// of its filter from the hand as it enters (a colored card nothing else
    /// spends, its colors the rock's), or is left uncounted. The first
    /// assignment that leaves the hand an early castable spell answers.
    fn with_exiles(
        &self,
        exiling: &[(ObjectId, TargetFilter)],
        tally: Tally,
    ) -> Option<OneLandMana> {
        let Some(((rock, filter), rest)) = exiling.split_first() else {
            return self.finish(tally);
        };
        let context = FilterContext::from_source(self.state, *rock);
        for card in self.cards.iter().filter(|card| {
            !self.spent.contains(&card.id)
                && !tally.exiled.contains(&card.id)
                && !card.color.is_empty()
                && matches_target_filter(self.state, card.id, filter, &context)
        }) {
            let mut with = tally.clone();
            with.exiled.push(card.id);
            let made: Vec<ManaType> = card.color.iter().copied().map(ManaType::from).collect();
            with.add(*rock, &made);
            if let Some(mana) = self.with_exiles(rest, with) {
                return Some(mana);
            }
        }
        self.with_exiles(rest, tally)
    }

    /// The hand's first-turn mana with `tally`'s rocks, when it counts one and
    /// leaves the hand a spell, other than the rocks and the cards they exile,
    /// that the land and the rocks can cast early.
    fn finish(&self, tally: Tally) -> Option<OneLandMana> {
        if tally.counted.is_empty() {
            return None;
        }
        let sources = 1 + tally.counted.len() as i64;
        let castable = self.cards.iter().any(|card| {
            !tally.counted.contains(&card.id)
                && !tally.exiled.contains(&card.id)
                && !self.discarded.contains(&card.id)
                && card.id != self.land
                && has_spell_face(card)
                && (spell_face_is_early_castable(
                    &card.card_types.core_types,
                    &card.mana_cost,
                    sources,
                    &tally.colors,
                    tally.two_or_more_color_source,
                ) || modal_back_face(card).is_some_and(|face| {
                    spell_face_is_early_castable(
                        &face.card_types.core_types,
                        &face.mana_cost,
                        sources,
                        &tally.colors,
                        tally.two_or_more_color_source,
                    )
                }))
        });
        castable.then_some(OneLandMana {
            sources,
            colors: tally.colors,
            two_or_more_color_source: tally.two_or_more_color_source,
            rocks: tally.counted,
        })
    }
}

/// What a rock's mana ability makes, as far as the hand can show it.
#[derive(Debug, PartialEq, Eq)]
enum Production {
    /// These colors (none for colorless mana).
    Known(Vec<ManaType>),
    /// The colors of the card it exiles from the hand as it enters, which
    /// must match this filter.
    ExiledCardColors(TargetFilter),
}

/// CR 704.5j: `card` would clash under the legend rule with any of the
/// permanents `existing` (same name and both carry `Legendary`).
fn conflicts_with_legend_rule<'a>(
    card: &GameObject,
    existing: impl IntoIterator<Item = &'a GameObject>,
) -> bool {
    let legendary =
        |object: &GameObject| object.card_types.supertypes.contains(&Supertype::Legendary);
    legendary(card)
        && existing
            .into_iter()
            .any(|other| legendary(other) && other.name == card.name)
}

/// `cards` without each legendary card that shares its name with an earlier
/// one: CR 704.5j keeps only one of them on the battlefield.
fn one_of_each_legend<'a>(cards: impl IntoIterator<Item = &'a GameObject>) -> Vec<&'a GameObject> {
    let mut kept: Vec<&GameObject> = Vec::new();
    for card in cards {
        if !conflicts_with_legend_rule(card, kept.iter().copied()) {
            kept.push(card);
        }
    }
    kept
}

/// Whether `artifact` can enter the battlefield from the hand, and what it
/// spends to: `Some(None)` when it enters freely, `Some(Some(card))` when its
/// own replacement has it enter only by discarding a card instead (CR 614.1a) and
/// `card` is a spare one (not already `spent`, which holds the hand's one
/// land from the start), `None` when it cannot or the hand cannot show it
/// can.
fn entry_fodder(
    artifact: &GameObject,
    cards: &[&GameObject],
    spent: &[ObjectId],
    state: &GameState,
) -> Option<Option<ObjectId>> {
    let mut fodder = None;
    for replacement in artifact.replacement_definitions.as_slice() {
        let own_entry = matches!(
            replacement.event,
            ReplacementEvent::ChangeZone | ReplacementEvent::Moved
        ) && replacement.destination_zone == Some(Zone::Battlefield)
            && replacement.valid_card == Some(TargetFilter::SelfRef);
        if !own_entry {
            continue;
        }
        let ReplacementMode::MayCost {
            cost: AbilityCost::Discard { filter, .. },
            ..
        } = &replacement.mode
        else {
            return None;
        };
        let context = FilterContext::from_source(state, artifact.id);
        let card = cards.iter().find(|card| {
            card.id != artifact.id
                && !spent.contains(&card.id)
                && filter
                    .as_ref()
                    .is_none_or(|filter| matches_target_filter(state, card.id, filter, &context))
        })?;
        fodder = Some(card.id);
    }
    Some(fodder)
}

/// Whether `card` is cast from the hand for a fixed mana cost: it has one
/// (CR 118.6 + CR 202.1b: no mana cost is an unpayable one) and it holds no
/// {X} (CR 107.3; in the hand X is 0, CR 202.3e).
pub(crate) fn has_payable_cost(card: &GameObject) -> bool {
    match &card.mana_cost {
        ManaCost::Cost { shards, .. } => !shards.contains(&ManaCostShard::X),
        _ => false,
    }
}

/// Whether paying `cost` spends nothing but the source: tapping it (when not
/// summoning-sick, CR 302.6), or sacrificing it.
fn costs_only_itself(cost: &AbilityCost, summoning_sick: bool) -> bool {
    match cost {
        AbilityCost::Tap => !summoning_sick,
        AbilityCost::Sacrifice(sacrifice) => sacrifice.target == TargetFilter::SelfRef,
        AbilityCost::Composite { costs } => {
            costs.iter().all(|c| costs_only_itself(c, summoning_sick))
        }
        _ => false,
    }
}

/// What `artifact`'s mana abilities make on the turn-one `board` that can be
/// activated there (CR 602.1b), cost nothing beyond the artifact itself
/// (CR 302.6), carry no spend restrictions (CR 106.6), and make positive mana
/// there.
fn usable_production(
    artifact: &GameObject,
    board: &GameState,
    player: PlayerId,
) -> Option<Production> {
    let summoning_sick = board
        .objects
        .get(&artifact.id)
        .is_some_and(has_summoning_sickness);
    let mut known_colors = Vec::new();
    let mut has_known = false;
    let mut exile_filter = None;
    for (index, ability) in artifact.abilities.iter().enumerate() {
        if ability.kind != AbilityKind::Activated
            || !is_mana_ability(ability)
            || !ability
                .cost
                .as_ref()
                .is_some_and(|cost| costs_only_itself(cost, summoning_sick))
        {
            continue;
        }
        if !ability.activation_restrictions.is_empty()
            && check_activation_restrictions(
                board,
                player,
                artifact.id,
                index,
                &ability.activation_restrictions,
            )
            .is_err()
        {
            continue;
        }
        let Effect::Mana {
            produced,
            restrictions,
            ..
        } = &*ability.effect
        else {
            continue;
        };
        if !restrictions.is_empty() || !makes_mana(produced, board, player, artifact.id) {
            continue;
        }
        match produced {
            ManaProduction::Fixed { .. }
            | ManaProduction::Colorless { .. }
            | ManaProduction::Mixed { .. }
            | ManaProduction::AnyOneColor { .. }
            | ManaProduction::AnyCombination { .. }
            | ManaProduction::ChoiceAmongCombinations { .. } => {
                has_known = true;
                crate::mana_colors::collect_mana_production_colors(&mut known_colors, produced);
            }
            ManaProduction::ChoiceAmongExiledColors { .. } => {
                if exile_filter.is_none() {
                    exile_filter = exiles_from_hand_on_entry(artifact);
                }
            }
            ManaProduction::ChosenColor { .. }
            | ManaProduction::NotedType { .. }
            | ManaProduction::AnyProduceableBy { .. }
            | ManaProduction::AnyInCommandersColorIdentity { .. }
            | ManaProduction::DistinctColorsAmongPermanents { .. }
            | ManaProduction::AnyOneColorAmongPermanents { .. }
            | ManaProduction::AnyCombinationOfObjectColors { .. }
            | ManaProduction::TriggerEventManaType => {}
        }
    }
    if has_known {
        Some(Production::Known(known_colors))
    } else {
        exile_filter.map(Production::ExiledCardColors)
    }
}

/// Swap `object` onto its modal back face if its front face is not a land
/// (CR 712.12), so land-side abilities, types, and entry replacements are read.
fn prepare_land_face(object: &mut GameObject) {
    if object.card_types.core_types.contains(&CoreType::Land) {
        return;
    }
    if modal_back_face(object)
        .is_some_and(|face| face.card_types.core_types.contains(&CoreType::Land))
    {
        swap_object_faces(object);
    }
}

/// Turn-one pre-entry state with `land`'s land face still in hand, for asking
/// the engine's replacement pipeline whether playing it enters tapped.
fn turn_one_pre_land_board(state: &GameState, player: PlayerId, land: ObjectId) -> GameState {
    let mut board = state.clone();
    board.turn_number = 1;
    board.phase = Phase::PreCombatMain;
    board.active_player = player;
    board.priority_player = player;
    board.waiting_for = WaitingFor::Priority { player };
    if let Some(object) = board.objects.get_mut(&land) {
        object.controller = player;
        prepare_land_face(object);
    }
    board
}

/// Outcome of a one-land hand's turn-one land drop under its applicable
/// enters-the-battlefield replacements (CR 614.12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LandEntry {
    Untapped,
    Tapped,
    Blocked,
}

fn combine_land_entry(current: LandEntry, next: LandEntry) -> LandEntry {
    match (current, next) {
        (LandEntry::Blocked, _) | (_, LandEntry::Blocked) => LandEntry::Blocked,
        (LandEntry::Tapped, _) | (_, LandEntry::Tapped) => LandEntry::Tapped,
        (LandEntry::Untapped, LandEntry::Untapped) => LandEntry::Untapped,
    }
}

fn better_land_entry(a: LandEntry, b: LandEntry) -> LandEntry {
    match (a, b) {
        (LandEntry::Untapped, _) | (_, LandEntry::Untapped) => LandEntry::Untapped,
        (LandEntry::Tapped, _) | (_, LandEntry::Tapped) => LandEntry::Tapped,
        (LandEntry::Blocked, LandEntry::Blocked) => LandEntry::Blocked,
    }
}

fn chain_taps_self(ability: &AbilityDefinition) -> bool {
    collect_chain_effects(ability).into_iter().any(|effect| {
        matches!(
            effect,
            Effect::SetTapState {
                target: TargetFilter::SelfRef,
                state: TapStateChange::Tap,
                ..
            }
        )
    })
}

fn chain_blocks_battlefield_entry(ability: &AbilityDefinition) -> bool {
    collect_chain_effects(ability).into_iter().any(|effect| {
        matches!(
            effect,
            Effect::ChangeZone {
                target: TargetFilter::SelfRef,
                destination,
                ..
            } if *destination != Zone::Battlefield
        )
    })
}

/// CR 701.20b: revealing a card from hand does not consume it, and card text
/// ("from your hand") prevents revealing the entering card itself.
fn hand_can_reveal(
    pre_land_board: &GameState,
    land: ObjectId,
    cards: &[&GameObject],
    filter: &TargetFilter,
    context: &FilterContext,
) -> bool {
    // In a one-land hand, a reveal land that asks for another land subtype
    // (Port Town) can never match; a nonland filter (e.g. a creature type) can.
    cards.iter().any(|card| {
        card.id != land && matches_target_filter(pre_land_board, card.id, filter, context)
    })
}

fn entry_branch_outcome(
    branch: Option<&AbilityDefinition>,
    pre_land_board: &GameState,
    land: ObjectId,
    cards: &[&GameObject],
    context: &FilterContext,
) -> LandEntry {
    let Some(ability) = branch else {
        return LandEntry::Untapped;
    };
    let mut tapped = false;
    for effect in collect_chain_effects(ability) {
        match effect {
            Effect::ChangeZone {
                target: TargetFilter::SelfRef,
                destination,
                ..
            } if *destination != Zone::Battlefield => return LandEntry::Blocked,
            Effect::SetTapState {
                target: TargetFilter::SelfRef,
                state: TapStateChange::Tap,
                ..
            } => tapped = true,
            Effect::RevealFromHand {
                filter,
                on_decline: Some(decline),
            } if !hand_can_reveal(pre_land_board, land, cards, filter, context) => {
                if chain_blocks_battlefield_entry(decline) {
                    return LandEntry::Blocked;
                }
                if chain_taps_self(decline) {
                    tapped = true;
                }
            }
            _ => {}
        }
    }
    if tapped {
        LandEntry::Tapped
    } else {
        LandEntry::Untapped
    }
}

/// Fixed non-negative life total required to satisfy `cost` on entry, failing
/// closed (`None`) on any other cost leg (e.g., sacrifice, discard, or behold).
fn fixed_life_entry_cost(cost: &AbilityCost) -> Option<i32> {
    match cost {
        AbilityCost::PayLife {
            amount: QuantityExpr::Fixed { value },
        } if *value >= 0 => Some(*value),
        AbilityCost::Composite { costs } => costs
            .iter()
            .try_fold(0i32, |sum, c| sum.checked_add(fixed_life_entry_cost(c)?)),
        _ => None,
    }
}

/// CR 614.12: classify how `land` enters the battlefield on turn one under all
/// applicable self-ETB replacements (`Mandatory`, reveal-or-tap `RevealFromHand`,
/// `MayCost` shock/bolt/sacrifice replacements, and `Optional` tap choices).
fn land_entry_state(
    pre_land_board: &GameState,
    land: ObjectId,
    cards: &[&GameObject],
    player: PlayerId,
) -> LandEntry {
    let Some(obj) = pre_land_board.objects.get(&land) else {
        return LandEntry::Blocked;
    };
    let mut remaining_life = pre_land_board
        .players
        .get(player.0 as usize)
        .map_or(0, |p| p.life);
    let context = FilterContext::from_source(pre_land_board, land);
    let event = ProposedEvent::zone_change(land, Zone::Hand, Zone::Battlefield, None);
    let mut overall = LandEntry::Untapped;
    for rid in find_applicable_replacements(pre_land_board, &event, replacement_registry()) {
        if rid.source != land {
            continue;
        }
        let Some(replacement) = obj.replacement_definitions.get_by_rid(rid) else {
            continue;
        };
        let own_entry = matches!(
            replacement.event,
            ReplacementEvent::ChangeZone | ReplacementEvent::Moved
        ) && replacement.valid_card == Some(TargetFilter::SelfRef)
            && replacement.destination_zone == Some(Zone::Battlefield);
        if !own_entry {
            continue;
        }
        let outcome = match &replacement.mode {
            ReplacementMode::Mandatory => entry_branch_outcome(
                replacement.execute.as_deref(),
                pre_land_board,
                land,
                cards,
                &context,
            ),
            // CR 119.4 allows paying life equal to current life total; `<` is
            // deliberately conservative so shock/bolt lands never leave the seat
            // at 0 life.
            ReplacementMode::MayCost { cost, decline } => {
                if let Some(life_cost) = fixed_life_entry_cost(cost) {
                    if life_cost < remaining_life {
                        remaining_life -= life_cost;
                        entry_branch_outcome(
                            replacement.execute.as_deref(),
                            pre_land_board,
                            land,
                            cards,
                            &context,
                        )
                    } else {
                        entry_branch_outcome(
                            decline.as_deref(),
                            pre_land_board,
                            land,
                            cards,
                            &context,
                        )
                    }
                } else {
                    entry_branch_outcome(decline.as_deref(), pre_land_board, land, cards, &context)
                }
            }
            ReplacementMode::Optional { decline } => better_land_entry(
                entry_branch_outcome(
                    replacement.execute.as_deref(),
                    pre_land_board,
                    land,
                    cards,
                    &context,
                ),
                entry_branch_outcome(decline.as_deref(), pre_land_board, land, cards, &context),
            ),
        };
        overall = combine_land_entry(overall, outcome);
        if overall == LandEntry::Blocked {
            return LandEntry::Blocked;
        }
    }
    overall
}

/// CR 603.6a: `true` unless one of `land`'s own non-optional self-enters
/// triggers bounces or sacrifices the land itself on `board` (e.g. Simic
/// Growth Chamber returning the only land, Coral Atoll sacrificing itself without
/// an untapped Island to return, or Lotus Field sacrificing two lands when none
/// are available) without an affordable fixed-life `unless_pay` cost (CR 119.4).
fn land_survives_etb_triggers(board: &GameState, land_id: ObjectId, player: PlayerId) -> bool {
    let Some(land) = board.objects.get(&land_id) else {
        return false;
    };
    let life = board.players.get(player.0 as usize).map_or(0, |p| p.life);
    let context = FilterContext::from_source(board, land_id);
    for trigger in land
        .trigger_definitions
        .as_slice()
        .iter()
        .map(|entry| &entry.definition)
    {
        if trigger.optional
            || trigger.mode != TriggerMode::ChangesZone
            || trigger.destination != Some(Zone::Battlefield)
            || trigger.valid_card != Some(TargetFilter::SelfRef)
        {
            continue;
        }
        if trigger
            .unless_pay
            .as_ref()
            .and_then(|unless| fixed_life_entry_cost(&unless.cost))
            .is_some_and(|cost| cost < life)
        {
            continue;
        }
        let Some(exec) = trigger.execute.as_deref() else {
            continue;
        };
        if exec.optional {
            continue;
        }
        let other_matching = |filter: &TargetFilter| -> usize {
            board
                .battlefield
                .iter()
                .filter(|&&id| id != land_id)
                .filter(|&&id| {
                    board
                        .objects
                        .get(&id)
                        .is_some_and(|obj| obj.controller == player)
                        && matches_target_filter(board, id, filter, &context)
                })
                .count()
        };
        for effect in collect_chain_effects(exec) {
            match effect {
                Effect::Sacrifice {
                    target,
                    count,
                    min_count,
                } => {
                    if *target == TargetFilter::SelfRef {
                        return false;
                    }
                    if matches_target_filter(board, land_id, target, &context) {
                        let needed = match count {
                            SacrificeSelection::EntireReferent => return false,
                            SacrificeSelection::Count(QuantityExpr::Fixed { value }) => {
                                (*value).max(1) as usize
                            }
                            SacrificeSelection::Count(expr) => {
                                let resolved =
                                    resolve_quantity(board, expr, player, land_id).max(0) as usize;
                                resolved.max(*min_count)
                            }
                        };
                        if other_matching(target) < needed {
                            return false;
                        }
                    }
                }
                Effect::Bounce { target, .. } => {
                    if *target == TargetFilter::SelfRef {
                        return false;
                    }
                    if matches_target_filter(board, land_id, target, &context)
                        && other_matching(target) == 0
                    {
                        return false;
                    }
                }
                Effect::ChangeZone {
                    target: TargetFilter::SelfRef,
                    destination,
                    ..
                } if *destination != Zone::Battlefield => return false,
                _ => {}
            }
        }
    }
    true
}

/// Costs a lone turn-one land can pay without external mana: tapping,
/// sacrificing itself, and paying fixed life strictly less than current life
/// (CR 119.4 allows paying life equal to current total, so `< life` is
/// deliberately conservative).
fn land_costs_usable_turn_one(cost: &AbilityCost, life: i32) -> bool {
    match cost {
        AbilityCost::Tap => true,
        AbilityCost::Sacrifice(sacrifice) => sacrifice.target == TargetFilter::SelfRef,
        AbilityCost::PayLife {
            amount: QuantityExpr::Fixed { value },
        } => *value >= 0 && *value < life,
        AbilityCost::Composite { costs } => {
            costs.iter().all(|c| land_costs_usable_turn_one(c, life))
        }
        _ => false,
    }
}

/// The colored mana types `land_id` can produce on turn-one `board` via the
/// engine's authoritative [`activatable_land_mana_options`] (enforcing
/// CR 302.6 summoning sickness on land creatures, CR 602.1b activation
/// restrictions, CR 106.5/106.7 dynamic option resolution, and CR 305.6 basic
/// land subtypes), filtered to unrestricted (CR 106.6), conservatively payable
/// (CR 119.4), positive-yielding mana abilities; returns `None` if it cannot
/// produce any mana.
fn land_usable_mana(
    board: &GameState,
    player: PlayerId,
    land_id: ObjectId,
) -> Option<Vec<ManaType>> {
    let land = board.objects.get(&land_id)?;
    let life = board.players.get(player.0 as usize).map_or(0, |p| p.life);
    let mut makes_any = false;
    let mut colors = Vec::new();
    for option in activatable_land_mana_options(board, land_id, player) {
        if !option.restrictions.is_empty() {
            continue;
        }
        if let Some(index) = option.ability_index {
            let ability = land.abilities.get(index)?;
            if !ability
                .cost
                .as_ref()
                .is_some_and(|cost| land_costs_usable_turn_one(cost, life))
            {
                continue;
            }
            let Effect::Mana {
                produced,
                restrictions,
                ..
            } = &*ability.effect
            else {
                continue;
            };
            if !restrictions.is_empty() || !counts_positive(produced, board, player, land_id) {
                continue;
            }
            if matches!(
                produced,
                ManaProduction::ChosenColor {
                    fixed_alternative: None,
                    ..
                }
            ) && land.chosen_color().is_none()
            {
                continue;
            }
        }
        makes_any = true;
        let produced_types = option
            .atomic_combination
            .as_deref()
            .unwrap_or(std::slice::from_ref(&option.mana_type));
        for &mt in produced_types {
            if mt != ManaType::Colorless && !colors.contains(&mt) {
                colors.push(mt);
            }
        }
    }
    makes_any.then_some(colors)
}

/// Whether every mana count in `produced` is a fixed positive integer or
/// resolves above zero on `board` with `source` as the ability's source (an
/// Everflowing Chalice cast from hand has no charge counters; Gaea's Cradle with
/// no creatures resolves to 0).
fn counts_positive(
    produced: &ManaProduction,
    board: &GameState,
    player: PlayerId,
    source: ObjectId,
) -> bool {
    let mut counts_positive = true;
    produced.for_each_quantity_expr(&mut |count| {
        counts_positive &= match count {
            QuantityExpr::Fixed { value } => *value > 0,
            _ => resolve_quantity(board, count, player, source) > 0,
        };
    });
    counts_positive
}

/// Whether `produced` makes at least one mana of a card-local or
/// hand-determinable kind on the turn-one `board`.
fn makes_mana(
    produced: &ManaProduction,
    board: &GameState,
    player: PlayerId,
    source: ObjectId,
) -> bool {
    counts_positive(produced, board, player, source)
        && match produced {
            ManaProduction::Fixed { colors, .. } => !colors.is_empty(),
            ManaProduction::Colorless { .. } => true,
            ManaProduction::Mixed {
                colorless_count,
                colors,
            } => *colorless_count > 0 || !colors.is_empty(),
            ManaProduction::AnyOneColor { color_options, .. }
            | ManaProduction::AnyCombination { color_options, .. } => !color_options.is_empty(),
            ManaProduction::ChoiceAmongCombinations { options } => {
                options.iter().any(|option| !option.is_empty())
            }
            ManaProduction::ChosenColor {
                fixed_alternative, ..
            } => fixed_alternative.is_some(),
            ManaProduction::ChoiceAmongExiledColors { .. } => true,
            ManaProduction::NotedType { .. }
            | ManaProduction::AnyCombinationOfObjectColors { .. }
            | ManaProduction::AnyProduceableBy { .. }
            | ManaProduction::AnyInCommandersColorIdentity { .. }
            | ManaProduction::AnyOneColorAmongPermanents { .. }
            | ManaProduction::DistinctColorsAmongPermanents { .. }
            | ManaProduction::TriggerEventManaType => false,
        }
}

/// The filter of the card `artifact`'s own enters trigger exiles from its
/// controller's hand (CR 603.6a), for a rock whose mana takes that card's
/// colors.
fn exiles_from_hand_on_entry(artifact: &GameObject) -> Option<TargetFilter> {
    artifact
        .trigger_definitions
        .as_slice()
        .iter()
        .map(|entry| &entry.definition)
        .filter(|trigger| {
            trigger.mode == TriggerMode::ChangesZone
                && trigger.destination == Some(Zone::Battlefield)
                && trigger.valid_card == Some(TargetFilter::SelfRef)
        })
        .find_map(
            |trigger| match trigger.execute.as_deref().map(|ability| &*ability.effect) {
                Some(Effect::ChangeZone {
                    origin: Some(Zone::Hand),
                    destination: Zone::Exile,
                    target,
                    ..
                }) => Some(target.clone()),
                _ => None,
            },
        )
}

/// `player`'s first main phase with `land` and `artifacts` on the
/// battlefield, untapped: where the rocks' activation restrictions are asked.
fn turn_one_board(
    state: &GameState,
    player: PlayerId,
    land: ObjectId,
    artifacts: &[&GameObject],
) -> GameState {
    let mut board = board_with(
        state,
        player,
        std::iter::once(land).chain(artifacts.iter().map(|card| card.id)),
    );
    if let Some(object) = board.objects.get_mut(&land) {
        prepare_land_face(object);
    }
    board
}

/// `player`'s main phase with every permanent card of its opening hand
/// (`cards`) but those `off_board` (spent as a source enters) on the
/// battlefield, one of each legendary name (CR 704.5j): what the hand can
/// build over its first turns, where [`cheap_mana_sources`] asks what a card
/// needs from the rest of the hand. CR 903.6 + CR 903.8: the player's
/// commander starts in the command zone and is cast from there for mana the
/// hand must first make, so it is on that battlefield only when it costs
/// nothing to cast: a card whose mana reads a permanent there that only a
/// commander with a mana cost supplies is no fast mana to the opening hand.
fn opening_hand_board(
    state: &GameState,
    player: PlayerId,
    cards: &[&GameObject],
    off_board: &[ObjectId],
) -> GameState {
    let free_commanders = state.command_zone.iter().filter_map(|id| {
        state.objects.get(id).filter(|object| {
            object.owner == player
                && object.is_commander
                && has_payable_cost(object)
                && object.mana_cost.mana_value() == 0
        })
    });
    let permanents = cards
        .iter()
        .copied()
        .filter(|card| !off_board.contains(&card.id))
        .chain(free_commanders)
        .filter(|card| is_permanent_card(card));
    let permanents = one_of_each_legend(permanents)
        .into_iter()
        .map(|card| card.id);
    board_with(state, player, permanents)
}

/// CR 110.4a: whether `card` is a permanent card.
pub(crate) fn is_permanent_card(card: &GameObject) -> bool {
    !card.card_types.core_types.contains(&CoreType::Instant)
        && !card.card_types.core_types.contains(&CoreType::Sorcery)
}

/// `player`'s first main phase with the cards `ids` moved from its hand or
/// its command zone onto the battlefield, untapped, under its control.
fn board_with(
    state: &GameState,
    player: PlayerId,
    ids: impl IntoIterator<Item = ObjectId>,
) -> GameState {
    let mut board = state.clone();
    for id in ids {
        board.players[player.0 as usize]
            .hand
            .retain(|card| *card != id);
        board.command_zone.retain(|card| *card != id);
        board.battlefield.push_back(id);
        if let Some(object) = board.objects.get_mut(&id) {
            object.zone = Zone::Battlefield;
            object.controller = player;
            object.tapped = false;
            // CR 302.6: permanents put onto the battlefield this turn have not
            // been controlled since the turn began.
            object.entered_battlefield_turn = Some(1);
            object.summoning_sick = true;
        }
    }
    board.turn_number = 1;
    board.phase = Phase::PreCombatMain;
    board.active_player = player;
    board.priority_player = player;
    board.waiting_for = WaitingFor::Priority { player };
    board
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use engine::game::bracket_estimate::effective_tier;
    use engine::game::bracket_estimate::CommanderBracketTier;
    use engine::game::scenario::{GameScenario, P0};
    use engine::game::scenario_db::GameScenarioDbExt;
    use engine::types::counter::parse_counter_type;
    use engine::types::keywords::Keyword;

    use super::*;
    use crate::features::DeckFeatures;
    use crate::plan::PlanSnapshot;
    use crate::policies::mulligan::{
        BracketKeepablesMulligan, KeepablesByLandCount, MulliganInputs, MulliganPolicy,
        MulliganScore, TurnOrder,
    };

    /// P0's opening hand of the real cards `names`.
    fn hand_of(names: &[&str]) -> (GameState, Vec<ObjectId>) {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        let hand: Vec<ObjectId> = names
            .iter()
            .map(|name| scenario.add_real_card(P0, name, Zone::Hand, db))
            .collect();
        (scenario.build().state().clone(), hand)
    }

    fn name_of(state: &GameState, id: ObjectId) -> &str {
        &state.objects[&id].name
    }

    fn rocks(names: &[&str]) -> Option<Vec<String>> {
        let (state, hand) = hand_of(names);
        one_land_fast_mana(&hand, &state).map(|mana| {
            mana.rocks
                .iter()
                .map(|id| name_of(&state, *id).to_string())
                .collect()
        })
    }

    /// What KeepablesByLandCount and BracketKeepables (at cEDH) say of the
    /// seven-card hand `names`.
    fn verdicts(names: &[&str]) -> (MulliganScore, MulliganScore) {
        let (state, hand) = hand_of(names);
        let features = DeckFeatures {
            effective_bracket_tier: effective_tier(Some(CommanderBracketTier::Cedh), None),
            ..DeckFeatures::default()
        };
        let plan = PlanSnapshot::default();
        let inputs = MulliganInputs::new(&hand, &state, &features, &plan, TurnOrder::OnPlay, 0);
        (
            KeepablesByLandCount.evaluate(&inputs),
            BracketKeepablesMulligan::new().evaluate(&inputs),
        )
    }

    fn forced_for_lands(score: &MulliganScore) -> bool {
        matches!(
            score,
            MulliganScore::ForceMulligan { reason }
                if reason.kind == "hand_too_few_lands"
                    || reason.kind == "bracket_keepables_too_few_lands"
        )
    }

    const SPELLS: [&str; 4] = ["Lightning Bolt", "Shock", "Brainstorm", "Ponder"];

    fn with_spells<'a>(cards: &[&'a str]) -> Vec<&'a str> {
        let mut hand = cards.to_vec();
        hand.extend(SPELLS.iter().take(7 - cards.len().min(7)));
        hand
    }

    #[test]
    fn a_tapping_or_self_sacrificing_rock_counts_as_a_second_source() {
        for rock in ["Sol Ring", "Mana Crypt", "Lotus Petal"] {
            let hand = with_spells(&["Mountain", rock, "Island"]);
            // Two lands: not a one-land hand.
            assert_eq!(rocks(&hand), None, "{rock} with two lands");
            let hand = with_spells(&["Mountain", rock, "Counterspell"]);
            assert_eq!(rocks(&hand), Some(vec![rock.to_string()]), "{rock}");
            let (keepables, bracket) = verdicts(&hand);
            assert!(
                matches!(&keepables, MulliganScore::Score { reason, .. }
                    if reason.kind == "hand_one_land_with_fast_mana"),
                "{rock}: {keepables:?}"
            );
            assert!(!forced_for_lands(&bracket), "{rock}: {bracket:?}");
        }
    }

    #[test]
    fn a_rock_without_a_second_land_or_another_spell_is_still_a_mulligan() {
        // No land at all.
        let hand = with_spells(&["Sol Ring", "Mana Crypt", "Lotus Petal"]);
        assert_eq!(rocks(&hand), None);
        let (keepables, bracket) = verdicts(&hand);
        assert!(forced_for_lands(&keepables), "{keepables:?}");
        assert!(forced_for_lands(&bracket), "{bracket:?}");

        // A land and a rock, but nothing else the two can cast early.
        let hand = [
            "Island",
            "Sol Ring",
            "Grizzly Bears",
            "Grizzly Bears",
            "Grizzly Bears",
            "Llanowar Elves",
            "Llanowar Elves",
        ];
        assert_eq!(rocks(&hand), None);
        let (keepables, _) = verdicts(&hand);
        assert!(forced_for_lands(&keepables), "{keepables:?}");
    }

    #[test]
    fn a_rock_the_hand_cannot_tap_on_its_first_turn_is_not_counted() {
        for rock in [
            // Metalcraft with one artifact.
            "Mox Opal",
            // Its mana ability discards the hand.
            "Lion's Eye Diamond",
            // Its colors come from a legendary permanent the hand cannot show.
            "Mox Amber",
            // It enters only by discarding the hand's one land.
            "Mox Diamond",
            // Two mana: the one land cannot cast it on the first turn.
            "Arcane Signet",
        ] {
            let hand = with_spells(&["Mountain", rock, "Counterspell"]);
            assert_eq!(rocks(&hand), None, "{rock}");
            let (keepables, bracket) = verdicts(&hand);
            assert!(forced_for_lands(&keepables), "{rock}: {keepables:?}");
            assert!(forced_for_lands(&bracket), "{rock}: {bracket:?}");
        }
    }

    /// A hand of `cards` with colorless spells it cannot cast early filling
    /// it to seven.
    fn with_big_colorless(cards: &[&'static str]) -> Vec<&'static str> {
        let mut hand = cards.to_vec();
        hand.extend(
            [
                "Wurmcoil Engine",
                "Blightsteel Colossus",
                "Myr Battlesphere",
                "Wurmcoil Engine",
            ]
            .iter()
            .take(7 - cards.len()),
        );
        hand
    }

    #[test]
    fn a_rock_without_a_fixed_cost_is_not_cast_from_the_hand() {
        // CR 118.6: Lotus Bloom and Sol Talisman have no mana cost.
        // CR 202.3e: Astral Cornucopia's X is 0 in the hand, so it would
        // enter with no charge counters.
        for rock in ["Lotus Bloom", "Sol Talisman", "Astral Cornucopia"] {
            let hand = with_spells(&["Island", rock, "Counterspell"]);
            assert_eq!(rocks(&hand), None, "{rock}");
        }
    }

    #[test]
    fn a_rock_whose_mana_counts_its_counters_makes_none_from_the_hand() {
        // Everflowing Chalice cast for {0} has no charge counters: its
        // ability adds {C} for each, which is none. (Its own "enters with"
        // replacement already keeps it out of the hand's read.)
        let hand = with_spells(&["Island", "Everflowing Chalice", "Counterspell"]);
        assert_eq!(rocks(&hand), None);

        // The count is read on the board: none with no charge counters, two
        // with two.
        let (state, ids) = hand_of(&["Island", "Everflowing Chalice"]);
        let chalice = &state.objects[&ids[1]];
        let ability = chalice
            .abilities
            .iter()
            .find(|ability| ability.kind == AbilityKind::Activated && is_mana_ability(ability))
            .expect("{T}: add {C} per charge counter");
        let Effect::Mana { produced, .. } = &*ability.effect else {
            panic!("a mana ability makes mana");
        };
        let board = turn_one_board(&state, P0, ids[0], &[chalice]);
        assert!(!makes_mana(produced, &board, P0, chalice.id));
        let mut charged = board.clone();
        charged
            .objects
            .get_mut(&chalice.id)
            .expect("on the board")
            .counters
            .insert(parse_counter_type("charge"), 2);
        assert!(makes_mana(produced, &charged, P0, chalice.id));
    }

    #[test]
    fn the_land_must_make_mana_and_enter_untapped_to_pay_for_a_rock() {
        // Dark Depths has no mana ability: it pays for no Sol Ring and is no
        // source beside a Mana Crypt.
        for rock in ["Sol Ring", "Mana Crypt"] {
            let hand = with_big_colorless(&["Dark Depths", rock, "Myr Retriever"]);
            assert_eq!(rocks(&hand), None, "{rock}");
        }
        // Wastes makes colorless mana and pays for Sol Ring; with it, the two
        // cast Myr Retriever.
        let hand = with_big_colorless(&["Wastes", "Sol Ring", "Myr Retriever"]);
        assert_eq!(rocks(&hand), Some(vec!["Sol Ring".to_string()]));
        let (keepables, bracket) = verdicts(&hand);
        assert!(!forced_for_lands(&keepables), "Wastes: {keepables:?}");
        assert!(!forced_for_lands(&bracket), "Wastes: {bracket:?}");
        // CR 614.12: Remote Isle enters tapped, so it pays for no Sol Ring
        // on its first turn; a zero-cost Mana Crypt still counts.
        let hand = with_spells(&["Remote Isle", "Sol Ring", "Counterspell"]);
        assert_eq!(rocks(&hand), None);
        let hand = with_spells(&["Remote Isle", "Mana Crypt", "Counterspell"]);
        assert_eq!(rocks(&hand), Some(vec!["Mana Crypt".to_string()]));
        // Watery Grave enters untapped when its controller pays 2 life.
        let hand = with_spells(&["Watery Grave", "Sol Ring", "Counterspell"]);
        assert_eq!(rocks(&hand), Some(vec!["Sol Ring".to_string()]));
    }

    #[test]
    fn a_card_a_rock_discards_to_enter_is_not_the_spell_the_hand_casts() {
        // Island, Mana Crypt and Counterspell: Counterspell is the hand's
        // only spell the two cast early, so a rock that discarded it to
        // enter leaves no spell.
        let hand = with_big_colorless(&["Island", "Mana Crypt", "Counterspell"]);
        let (state, ids) = hand_of(&hand);
        let cards: Vec<&GameObject> = ids.iter().map(|id| &state.objects[id]).collect();
        let [land, crypt, counterspell] = [ids[0], ids[1], ids[2]];
        let tally = || Tally {
            colors: vec![ManaType::Blue],
            two_or_more_color_source: false,
            counted: vec![crypt],
            exiled: Vec::new(),
        };
        let opening = |discarded: &[ObjectId]| {
            OpeningHand {
                state: &state,
                cards: &cards,
                land,
                spent: &[land, crypt],
                discarded,
            }
            .finish(tally())
        };
        assert!(opening(&[]).is_some());
        assert_eq!(opening(&[counterspell]), None);
    }

    #[test]
    fn metalcraft_holds_once_the_hand_puts_three_artifacts_on_the_battlefield() {
        let hand = with_spells(&["Island", "Mox Opal", "Memnite", "Ornithopter"]);
        assert_eq!(rocks(&hand), Some(vec!["Mox Opal".to_string()]));
    }

    #[test]
    fn an_exiling_rock_makes_the_colors_of_a_spare_colored_card() {
        // Chrome Mox exiles Counterspell for blue; Lightning Bolt is the
        // spell the Island and the Mox cast.
        let hand = with_spells(&["Island", "Chrome Mox", "Counterspell"]);
        let (state, ids) = hand_of(&hand);
        let mana = one_land_fast_mana(&ids, &state).expect("Chrome Mox counts");
        assert_eq!(mana.sources, 2);
        assert_eq!(
            mana.rocks
                .iter()
                .map(|id| name_of(&state, *id))
                .collect::<Vec<_>>(),
            ["Chrome Mox"]
        );

        // Nothing colored to exile but the hand's only early spell.
        let hand = [
            "Island",
            "Chrome Mox",
            "Ponder",
            "Wurmcoil Engine",
            "Wurmcoil Engine",
            "Blightsteel Colossus",
            "Myr Battlesphere",
        ];
        assert_eq!(rocks(&hand), None);
    }

    #[test]
    fn restricted_rock_mana_does_not_count_as_general_fast_mana() {
        // Jeweled Lotus mana is restricted to casting a commander, so it
        // cannot pay for Demonic Tutor in the hand.
        let hand = with_big_colorless(&["Island", "Jeweled Lotus", "Demonic Tutor"]);
        assert_eq!(rocks(&hand), None);
        let (keepables, bracket) = verdicts(&hand);
        assert!(forced_for_lands(&keepables), "{keepables:?}");
        assert!(forced_for_lands(&bracket), "{bracket:?}");
    }

    #[test]
    fn unusable_turn_one_lands_fail_while_usable_ones_count() {
        // Temple of the False God (needs 5 lands), Cabal Coffers (needs {2}),
        // Gaea's Cradle (0 creatures), and Maze of Ith (no mana ability) make
        // no turn-one mana.
        for land in ["Temple of the False God", "Cabal Coffers", "Maze of Ith"] {
            for rock in ["Sol Ring", "Mana Crypt"] {
                let hand = with_big_colorless(&[land, rock, "Myr Retriever"]);
                assert_eq!(rocks(&hand), None, "{land} + {rock}");
                let (keepables, bracket) = verdicts(&hand);
                assert!(
                    forced_for_lands(&keepables),
                    "{land} + {rock}: {keepables:?}"
                );
                assert!(forced_for_lands(&bracket), "{land} + {rock}: {bracket:?}");
            }
        }
        for rock in ["Sol Ring", "Mana Crypt"] {
            let hand = with_big_colorless(&["Gaea's Cradle", rock, "Myr Retriever"]);
            assert_eq!(rocks(&hand), None, "Gaea's Cradle + {rock}");
            let (keepables, bracket) = verdicts(&hand);
            assert!(
                forced_for_lands(&keepables),
                "Gaea's Cradle + {rock}: {keepables:?}"
            );
            assert!(
                forced_for_lands(&bracket),
                "Gaea's Cradle + {rock}: {bracket:?}"
            );
        }

        // Ancient Tomb ({T}: Add {C}{C}) and Mana Confluence ({T}, Pay 1 life)
        // produce usable mana on turn one.
        let hand = with_big_colorless(&["Ancient Tomb", "Sol Ring", "Myr Retriever"]);
        assert_eq!(rocks(&hand), Some(vec!["Sol Ring".to_string()]));
        let hand = with_spells(&["Mana Confluence", "Sol Ring", "Counterspell"]);
        assert_eq!(rocks(&hand), Some(vec!["Sol Ring".to_string()]));
    }

    #[test]
    fn mdfc_land_face_reads_tapped_entry_and_abilities() {
        // Hagra Mauling's back face (Hagra Broodpit) enters tapped: no Sol
        // Ring, though Mana Crypt still counts (pays for Myr Retriever).
        let hand = with_big_colorless(&["Hagra Mauling", "Sol Ring", "Myr Retriever"]);
        assert_eq!(rocks(&hand), None);
        let hand = with_big_colorless(&["Hagra Mauling", "Mana Crypt", "Myr Retriever"]);
        assert_eq!(rocks(&hand), Some(vec!["Mana Crypt".to_string()]));

        // Shatterskull Smashing's back face may pay 3 life to enter untapped,
        // so Sol Ring is castable turn one.
        let hand = with_spells(&["Shatterskull Smashing", "Sol Ring", "Counterspell"]);
        assert_eq!(rocks(&hand), Some(vec!["Sol Ring".to_string()]));
    }

    #[test]
    fn conditional_etb_tapped_lands_evaluate_against_turn_one_board() {
        // Fast land (Blackcleave Cliffs): enters untapped with 0 other lands.
        let hand = with_spells(&["Blackcleave Cliffs", "Sol Ring", "Counterspell"]);
        assert_eq!(rocks(&hand), Some(vec!["Sol Ring".to_string()]));

        // Checkland (Dragonskull Summit): enters tapped on turn 1 with 0 lands.
        let hand = with_spells(&["Dragonskull Summit", "Sol Ring", "Counterspell"]);
        assert_eq!(rocks(&hand), None);
        let hand = with_spells(&["Dragonskull Summit", "Mana Crypt", "Counterspell"]);
        assert_eq!(rocks(&hand), Some(vec!["Mana Crypt".to_string()]));

        // Battlebond land (Bountiful Promenade): enters tapped with 1 opponent
        // (Mana Crypt still pays for Myr Retriever, Sol Ring does not),
        // untapped in a 4-player pod.
        let crypt_hand =
            with_big_colorless(&["Bountiful Promenade", "Mana Crypt", "Myr Retriever"]);
        assert_eq!(
            rocks(&crypt_hand),
            Some(vec!["Mana Crypt".to_string()]),
            "reach guard: Bountiful Promenade makes mana in 2-player"
        );
        let hand = with_big_colorless(&["Bountiful Promenade", "Sol Ring", "Myr Retriever"]);
        assert_eq!(
            rocks(&hand),
            None,
            "2-player Bountiful Promenade enters tapped"
        );

        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new_n_player(4, 42);
        let hand_ids: Vec<ObjectId> = hand
            .iter()
            .map(|name| scenario.add_real_card(P0, name, Zone::Hand, db))
            .collect();
        let state = scenario.build().state().clone();
        let found = one_land_fast_mana(&hand_ids, &state).map(|mana| {
            mana.rocks
                .iter()
                .map(|id| name_of(&state, *id).to_string())
                .collect::<Vec<_>>()
        });
        assert_eq!(
            found,
            Some(vec!["Sol Ring".to_string()]),
            "4-player Bountiful Promenade enters untapped"
        );
    }

    #[test]
    fn dynamic_lands_without_turn_one_mana_types_do_not_count() {
        // CR 106.5 + CR 106.7: Reflecting Pool, Exotic Orchard, and Meteor
        // Crater have no mana type any land/permanent on a turn-one board can
        // produce.
        for land in ["Reflecting Pool", "Exotic Orchard", "Meteor Crater"] {
            for rock in ["Sol Ring", "Mana Crypt"] {
                let hand = with_big_colorless(&[land, rock, "Myr Retriever"]);
                assert_eq!(rocks(&hand), None, "{land} + {rock}");
                let (keepables, bracket) = verdicts(&hand);
                assert!(
                    forced_for_lands(&keepables),
                    "{land} + {rock}: {keepables:?}"
                );
                assert!(forced_for_lands(&bracket), "{land} + {rock}: {bracket:?}");
            }
        }
    }

    #[test]
    fn summoning_sick_land_creature_does_not_count_on_turn_one() {
        // CR 302.6: Dryad Arbor is a creature land and has summoning sickness
        // the turn it enters, so it cannot tap for mana on turn one.
        for rock in ["Sol Ring", "Mana Crypt"] {
            let hand = with_big_colorless(&["Dryad Arbor", rock, "Myr Retriever"]);
            assert_eq!(rocks(&hand), None, "Dryad Arbor + {rock}");
            let (keepables, bracket) = verdicts(&hand);
            assert!(
                forced_for_lands(&keepables),
                "Dryad Arbor + {rock}: {keepables:?}"
            );
            assert!(
                forced_for_lands(&bracket),
                "Dryad Arbor + {rock}: {bracket:?}"
            );
        }
    }

    #[test]
    fn reveal_lands_enter_tapped_without_a_matching_card_in_hand() {
        // CR 614.12 + CR 701.20b: Port Town enters tapped in a one-land hand
        // that cannot reveal another Plains or Island, so Mana Crypt still
        // counts while Sol Ring cannot be cast turn one.
        let crypt_hand = with_spells(&["Port Town", "Mana Crypt", "Counterspell"]);
        assert_eq!(
            rocks(&crypt_hand),
            Some(vec!["Mana Crypt".to_string()]),
            "reach guard: Port Town still produces mana on turn one for Counterspell"
        );

        let sol_hand = with_spells(&["Port Town", "Sol Ring", "Counterspell"]);
        assert_eq!(rocks(&sol_hand), None);
        let (keepables, bracket) = verdicts(&sol_hand);
        assert!(forced_for_lands(&keepables), "{keepables:?}");
        assert!(forced_for_lands(&bracket), "{bracket:?}");
    }

    #[test]
    fn lands_whose_entry_replacement_blocks_turn_one_entry_fail_and_optional_tap_remains_untapped()
    {
        // Sacrifice-to-enter lands (Lotus Vale, Lake of the Dead) cannot
        // remain on the battlefield turn one when dropped as a lone land.
        for land in ["Lotus Vale", "Lake of the Dead"] {
            for rock in ["Sol Ring", "Mana Crypt"] {
                let hand = with_big_colorless(&[land, rock, "Myr Retriever"]);
                assert_eq!(rocks(&hand), None, "{land} + {rock}");
                let (keepables, bracket) = verdicts(&hand);
                assert!(
                    forced_for_lands(&keepables),
                    "{land} + {rock}: {keepables:?}"
                );
                assert!(forced_for_lands(&bracket), "{land} + {rock}: {bracket:?}");
            }
        }

        // Echoing Deeps has an optional "enter tapped as a copy" replacement:
        // declining keeps it untapped on turn one so it casts Sol Ring.
        let echoing_hand = with_big_colorless(&["Echoing Deeps", "Sol Ring", "Myr Retriever"]);
        assert_eq!(rocks(&echoing_hand), Some(vec!["Sol Ring".to_string()]));

        // CR 119.4 conservative check: at 2 life, paying 2 life for Watery
        // Grave is declined, so it enters tapped (no Sol Ring, Mana Crypt still
        // counts).
        let (mut crypt_state, crypt_ids) = hand_of(&with_spells(&[
            "Watery Grave",
            "Mana Crypt",
            "Counterspell",
        ]));
        crypt_state.players[P0.0 as usize].life = 2;
        assert_eq!(
            one_land_fast_mana(&crypt_ids, &crypt_state).map(|mana| mana.sources),
            Some(2)
        );
        let (mut sol_state, sol_ids) =
            hand_of(&with_spells(&["Watery Grave", "Sol Ring", "Counterspell"]));
        sol_state.players[P0.0 as usize].life = 2;
        assert_eq!(one_land_fast_mana(&sol_ids, &sol_state), None);
    }

    #[test]
    fn duplicate_legendary_rocks_do_not_bypass_the_legend_rule() {
        // CR 704.5j: Two Mox Opals + Memnite put only one Mox Opal and
        // Memnite onto the turn-one battlefield (2 artifacts < 3 metalcraft).
        let hand = with_big_colorless(&["Island", "Mox Opal", "Mox Opal", "Memnite", "Ponder"]);
        assert_eq!(rocks(&hand), None);
        let (keepables, bracket) = verdicts(&hand);
        assert!(forced_for_lands(&keepables), "{keepables:?}");
        assert!(forced_for_lands(&bracket), "{bracket:?}");

        // Counter-case: adding Ornithopter reaches 3 distinct artifacts so one
        // Mox Opal counts (and only one — never both).
        let hand = [
            "Island",
            "Mox Opal",
            "Mox Opal",
            "Memnite",
            "Ornithopter",
            "Ponder",
            "Wurmcoil Engine",
        ];
        assert_eq!(rocks(&hand), Some(vec!["Mox Opal".to_string()]));
    }

    #[test]
    fn lands_removed_by_their_own_etb_triggers_do_not_count() {
        // CR 603.6a: Simic Growth Chamber bounces the only land, Coral Atoll
        // sacrifices itself without an untapped Island, and Lotus Field
        // sacrifices two lands when none are available.
        for land in ["Simic Growth Chamber", "Coral Atoll", "Lotus Field"] {
            for rock in ["Lotus Petal", "Mana Crypt"] {
                let hand = with_spells(&[land, rock, "Counterspell"]);
                assert_eq!(rocks(&hand), None, "{land} + {rock}");
                let (keepables, bracket) = verdicts(&hand);
                assert!(
                    forced_for_lands(&keepables),
                    "{land} + {rock}: {keepables:?}"
                );
                assert!(forced_for_lands(&bracket), "{land} + {rock}: {bracket:?}");
            }
        }
    }

    #[test]
    fn summoning_sick_artifact_creature_cannot_tap_on_turn_one() {
        // CR 302.6: an artifact creature without haste entered this turn and
        // cannot pay a `{T}` mana cost, whereas with haste it counts.
        let (mut state, ids) = hand_of(&["Island", "Wastes", "Memnite"]);
        let tap_for_c = state.objects[&ids[1]].abilities[0].clone();
        Arc::make_mut(&mut state.objects.get_mut(&ids[2]).expect("Memnite").abilities)
            .push(tap_for_c);
        let memnite = state.objects[&ids[2]].clone();
        let board = turn_one_board(&state, P0, ids[0], &[&memnite]);
        assert_eq!(usable_production(&board.objects[&ids[2]], &board, P0), None);

        let mut haste_board = board.clone();
        haste_board
            .objects
            .get_mut(&ids[2])
            .expect("on board")
            .keywords
            .push(Keyword::Haste);
        assert_eq!(
            usable_production(&haste_board.objects[&ids[2]], &haste_board, P0),
            Some(Production::Known(Vec::new()))
        );
    }

    #[test]
    fn no_cost_remaining_spells_do_not_satisfy_early_castable_check() {
        // CR 118.6 + CR 202.1b: Ancestral Vision and Living End have
        // `ManaCost::NoCost` and cannot be cast from hand, so they must not
        // satisfy `finish`'s remaining early-castable spell requirement.
        for unpayable in ["Ancestral Vision", "Living End"] {
            let hand = [
                "Island",
                "Sol Ring",
                unpayable,
                "Omniscience",
                "Omniscience",
                "Omniscience",
                "Omniscience",
            ];
            assert_eq!(rocks(&hand), None, "{unpayable}");
            let (keepables, bracket) = verdicts(&hand);
            assert!(forced_for_lands(&keepables), "{unpayable}: {keepables:?}");
            assert!(forced_for_lands(&bracket), "{unpayable}: {bracket:?}");
        }

        // Counter-cases: real `{0}` (Memnite) and `{U}` (Ponder) spells carry
        // `ManaCost::Cost` and satisfy the early-castable check.
        for castable in ["Memnite", "Ponder"] {
            let hand = [
                "Island",
                "Sol Ring",
                castable,
                "Omniscience",
                "Omniscience",
                "Omniscience",
                "Omniscience",
            ];
            assert_eq!(
                rocks(&hand),
                Some(vec!["Sol Ring".to_string()]),
                "{castable}"
            );
        }
    }

    /// The cards of P0's opening hand `names`, with `commander` in its command
    /// zone, that are fast mana to the hand ([`cheap_mana_sources`]).
    fn fast_mana(names: &[&str], commander: Option<&str>) -> Vec<String> {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        let hand: Vec<ObjectId> = names
            .iter()
            .map(|name| scenario.add_real_card(P0, name, Zone::Hand, db))
            .collect();
        let commander = commander.map(|name| scenario.add_real_card(P0, name, Zone::Command, db));
        let mut state = scenario.build().state().clone();
        if let Some(commander) = commander {
            state.objects.get_mut(&commander).unwrap().is_commander = true;
        }
        cheap_mana_sources(&hand, &state, P0)
            .into_iter()
            .map(|id| name_of(&state, id).to_string())
            .collect()
    }

    #[test]
    fn fast_mana_needs_what_its_mana_ability_reads_from_the_rest_of_the_hand() {
        // Needs nothing else: tapping itself, or a mana creature from its second turn.
        assert_eq!(
            fast_mana(&["Island", "Sol Ring", "Llanowar Elves"], None),
            ["Sol Ring", "Llanowar Elves"]
        );
        // CR 602.1b: metalcraft holds with three artifacts, the Mox among them.
        assert!(fast_mana(&["Island", "Mox Opal", "Ornithopter"], None).is_empty());
        assert_eq!(
            fast_mana(&["Island", "Mox Opal", "Ornithopter", "Memnite"], None),
            ["Mox Opal"]
        );
        // CR 105.2: a colored legendary creature or planeswalker from the
        // hand. CR 903.6 + CR 903.8: a commander starts in the command zone,
        // so it is a legend on the opening hand's battlefield only when it
        // costs nothing to cast.
        assert!(fast_mana(&["Island", "Mox Amber", "Grizzly Bears"], None).is_empty());
        assert_eq!(
            fast_mana(&["Island", "Mox Amber", "Isamaru, Hound of Konda"], None),
            ["Mox Amber"]
        );
        assert!(fast_mana(
            &["Island", "Mox Amber", "Grizzly Bears"],
            Some("Isamaru, Hound of Konda")
        )
        .is_empty());
        assert_eq!(
            fast_mana(
                &["Island", "Mox Amber", "Grizzly Bears"],
                Some("Rograkh, Son of Rohgahh")
            ),
            ["Mox Amber"]
        );
        // The colors of a colored card exiled from the hand as it enters.
        assert!(fast_mana(&["Island", "Chrome Mox", "Ornithopter"], None).is_empty());
        assert_eq!(
            fast_mana(&["Island", "Chrome Mox", "Counterspell"], None),
            ["Chrome Mox"]
        );
        // CR 614.1a: it enters only by discarding a land card, and discarding
        // the hand's only land nets it no mana.
        assert!(fast_mana(&["Mox Diamond", "Counterspell"], None).is_empty());
        assert!(fast_mana(&["Island", "Mox Diamond", "Counterspell"], None).is_empty());
        assert_eq!(
            fast_mana(&["Island", "Swamp", "Mox Diamond", "Counterspell"], None),
            ["Mox Diamond"]
        );
        // CR 704.5j: one of two Mox Opals stays, so a second copy is no fast
        // mana and no artifact for metalcraft.
        assert!(fast_mana(&["Island", "Mox Opal", "Mox Opal", "Ornithopter"], None).is_empty());
        assert_eq!(
            fast_mana(
                &["Island", "Mox Opal", "Mox Opal", "Ornithopter", "Memnite"],
                None
            ),
            ["Mox Opal"]
        );
        // CR 903.4f + CR 903.4: Arcane Signet makes mana only for a player
        // with a commander whose color identity has a color.
        assert!(fast_mana(&["Island", "Arcane Signet"], None).is_empty());
        assert_eq!(
            fast_mana(
                &["Island", "Arcane Signet"],
                Some("Isamaru, Hound of Konda")
            ),
            ["Arcane Signet"]
        );
    }

    /// CR 118.6 + CR 202.1b: a commander with no mana cost has an unpayable
    /// one, so it is no legend on the opening hand's battlefield though its
    /// mana value is 0, as a `{0}` commander's is.
    #[test]
    fn a_commander_with_no_mana_cost_is_not_on_the_opening_board() {
        let db = crate::test_support::shared_integration_card_db();
        let mut scenario = GameScenario::new();
        let hand: Vec<ObjectId> = ["Island", "Mox Amber", "Grizzly Bears"]
            .iter()
            .map(|name| scenario.add_real_card(P0, name, Zone::Hand, db))
            .collect();
        let commander = scenario.add_real_card(P0, "Rograkh, Son of Rohgahh", Zone::Command, db);
        let mut state = scenario.build().state().clone();
        state.objects.get_mut(&commander).unwrap().is_commander = true;
        let fast_mana = |state: &GameState| -> Vec<String> {
            cheap_mana_sources(&hand, state, P0)
                .into_iter()
                .map(|id| name_of(state, id).to_string())
                .collect()
        };
        assert_eq!(fast_mana(&state), ["Mox Amber"], "reach guard: {{0}}");
        state.objects.get_mut(&commander).unwrap().mana_cost = ManaCost::NoCost;
        assert!(fast_mana(&state).is_empty());
    }

    #[test]
    fn fast_mana_that_counts_permanents_needs_them_in_the_hand() {
        // Rofellos, Llanowar Emissary adds {G} for each Forest its controller
        // controls: none without a Forest in the hand.
        assert!(fast_mana(&["Island", "Rofellos, Llanowar Emissary"], None).is_empty());
        assert_eq!(
            fast_mana(&["Forest", "Rofellos, Llanowar Emissary"], None),
            ["Rofellos, Llanowar Emissary"]
        );
    }

    #[test]
    fn fast_mana_makes_mana_spent_on_anything() {
        // CR 106.6: Jeweled Lotus's mana is spent only on a commander.
        assert!(fast_mana(&["Island", "Jeweled Lotus"], None).is_empty());
    }

    #[test]
    fn a_card_spent_as_fast_mana_enters_is_spent_once() {
        // Two Chrome Moxes need two colored cards to exile.
        assert_eq!(
            fast_mana(
                &["Island", "Chrome Mox", "Chrome Mox", "Grizzly Bears"],
                None
            ),
            ["Chrome Mox"]
        );
        assert_eq!(
            fast_mana(
                &[
                    "Island",
                    "Chrome Mox",
                    "Chrome Mox",
                    "Grizzly Bears",
                    "Hill Giant"
                ],
                None
            ),
            ["Chrome Mox", "Chrome Mox"]
        );
        // An exile takes a card that is no fast mana itself first.
        assert_eq!(
            fast_mana(
                &["Island", "Chrome Mox", "Llanowar Elves", "Grizzly Bears"],
                None
            ),
            ["Chrome Mox", "Llanowar Elves"]
        );
        // CR 614.1a: two Mox Diamonds need two lands to discard besides the
        // one the hand plays.
        assert_eq!(
            fast_mana(&["Island", "Swamp", "Mox Diamond", "Mox Diamond"], None),
            ["Mox Diamond"]
        );
        assert_eq!(
            fast_mana(
                &["Island", "Swamp", "Forest", "Mox Diamond", "Mox Diamond"],
                None
            ),
            ["Mox Diamond", "Mox Diamond"]
        );
    }

    #[test]
    fn a_card_spent_as_fast_mana_enters_is_not_on_the_board() {
        // Chrome Mox exiles Isamaru, the one colored card it can take, so
        // Mox Amber has no legend to read: one Mox counts, in either order.
        for moxes in [["Chrome Mox", "Mox Amber"], ["Mox Amber", "Chrome Mox"]] {
            let mut hand = vec!["Plains", "Island"];
            hand.extend(moxes);
            hand.extend(["Isamaru, Hound of Konda", "Ornithopter", "Memnite"]);
            assert_eq!(fast_mana(&hand, None).len(), 1, "{moxes:?}");
            // With Grizzly Bears to exile, the legend stays and both count.
            hand.push("Grizzly Bears");
            let mut counted = fast_mana(&hand, None);
            counted.sort();
            assert_eq!(counted, ["Chrome Mox", "Mox Amber"], "{moxes:?}");
        }
    }
}
