//! Payoffs that are not X spells: the permanents of a seat's deck list that can
//! turn what a combo makes without bound into a win from the battlefield.
//!
//! A combo that only makes something (mana, deaths, entries, tokens) wins with
//! another card of the deck. An X spell in hand spends mana; a rehearsal has
//! tried those since the start ([`super::plan`]). Most other payoffs have to be
//! on the battlefield before the loop runs: a repeatable mana sink (Walking
//! Ballista's "{4}: Put a +1/+1 counter on this creature."), a drain on deaths
//! (Blood Artist, Zulaport Cutthroat), damage on entries (Impact Tremors).
//!
//! Which cards those are is read off the engine's static ability graph
//! ([`engine::analysis::ability_graph::ability_nodes`]), one printed card at a
//! time: an ability that spends one of the axes the loop made, repeatably (no
//! tap), and presses an opponent ([`AbilityNode::presses_an_opponent`]), alone
//! or through one more ability of the same card. That over-approximates on
//! purpose: nothing here is a claim that the card wins. Only a rehearsal that
//! plays the line to a won game counts (CR 104.2a).

use std::collections::BTreeSet;

use engine::analysis::ability_graph::{
    ability_nodes, axis_matches, AbilityNode, AbilitySlot, AbilitySource, AxisKey,
    ModelCompleteness,
};
use engine::types::ability::{
    AbilityCondition, AbilityDefinition, AbilityKind, CountScope, Effect, PlayerFilter,
    QuantityExpr, QuantityRef, TargetFilter, ZoneRef,
};
use engine::types::card::CardFace;
use engine::types::card_type::CoreType;

use crate::ability_chain::{collect_scoped_nodes, AbilityScope};
use crate::features::lifegain::filter_is_opponent_scoped;

/// The graveyard finishers of each [`FinishKind`] a mill line looks for in a
/// deck list.
pub(crate) const MAX_FINISHERS: usize = 3;

/// How a card a mill line casts or activates last turns milled libraries into
/// a won game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FinishKind {
    /// CR 104.2b: it wins the game for its controller, gated on how many cards
    /// are in that player's library (Thassa's Oracle): the seat mills itself.
    EmptyLibrary,
    /// CR 121.4 + CR 704.5b: it makes every opponent draw (Faerie Mastermind),
    /// and a player who draws from an empty library loses: the seat mills them.
    ForcedDraw,
}

/// How `face` finishes a mill line, read off its abilities' typed effects
/// alone: an effect that wins the game under a condition on the number of
/// cards in its controller's library ([`FinishKind::EmptyLibrary`]), or a
/// draw every opponent makes ([`FinishKind::ForcedDraw`]). `None` for any
/// other card. Nothing here says the card wins: only a line the reducer plays
/// to a won game counts (CR 104.2).
pub(crate) fn graveyard_finisher(face: &CardFace) -> Option<FinishKind> {
    ability_roots(face)
        .flat_map(|root| collect_scoped_nodes(root, AbilityScope::Unconditional))
        .filter_map(finish_of)
        .min()
}

fn ability_roots(face: &CardFace) -> impl Iterator<Item = &AbilityDefinition> {
    face.abilities.iter().chain(
        face.triggers
            .iter()
            .filter_map(|trigger| trigger.execute.as_deref()),
    )
}

/// The deck-list cards of `faces` that finish a mill line
/// ([`graveyard_finisher`]), one of each name, at most [`MAX_FINISHERS`] of
/// each [`FinishKind`], by name so the answer does not depend on the list's
/// order, and so the cards of one kind never crowd out the other's.
pub(crate) fn graveyard_finishers<'a>(
    faces: impl IntoIterator<Item = &'a CardFace>,
) -> Vec<(&'a CardFace, FinishKind)> {
    let mut found: Vec<(&CardFace, FinishKind)> = faces
        .into_iter()
        .filter_map(|face| graveyard_finisher(face).map(|kind| (face, kind)))
        .collect();
    found.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    found.dedup_by(|later, earlier| later.0.name == earlier.0.name);
    found.sort_by(|a, b| (a.1, &a.0.name).cmp(&(b.1, &b.0.name)));
    let mut kept: Vec<(&CardFace, FinishKind)> = Vec::new();
    for (face, kind) in found {
        if kept.iter().filter(|(_, of)| *of == kind).count() < MAX_FINISHERS {
            kept.push((face, kind));
        }
    }
    kept
}

/// CR 121.1 + CR 121.4: how many cards the seat must keep in its library to
/// survive its own draw when `face`, a [`FinishKind::ForcedDraw`] finisher,
/// makes its players draw: the fixed count each player draws, one for a count
/// the game decides (Windfall), and none when only opponents draw. The most
/// any of its forced draws asks. `None` for a card that is no such finisher.
pub(crate) fn forced_draw_keep(face: &CardFace) -> Option<usize> {
    ability_roots(face)
        .flat_map(|root| collect_scoped_nodes(root, AbilityScope::Unconditional))
        .filter(|node| finish_of(node) == Some(FinishKind::ForcedDraw))
        .map(|node| match (&*node.effect, node.player_scope.as_ref()) {
            (
                Effect::Draw {
                    count: QuantityExpr::Fixed { value },
                    ..
                },
                Some(PlayerFilter::All),
            ) => usize::try_from(*value).unwrap_or(0),
            (Effect::Draw { .. }, Some(PlayerFilter::All)) => 1,
            _ => 0,
        })
        .max()
}

/// The finish one ability node makes, if any.
fn finish_of(node: &AbilityDefinition) -> Option<FinishKind> {
    match &*node.effect {
        // CR 104.2b: "you win the game", if your library holds few enough cards.
        Effect::WinTheGame {
            target: None | Some(TargetFilter::Controller),
        } if node
            .condition
            .as_ref()
            .is_some_and(counts_controllers_library) =>
        {
            Some(FinishKind::EmptyLibrary)
        }
        // CR 121.4: each player, each opponent, or a target opponent draws.
        Effect::Draw { target, .. }
            if matches!(
                node.player_scope,
                Some(PlayerFilter::All | PlayerFilter::Opponent)
            ) || filter_is_opponent_scoped(Some(target)) =>
        {
            Some(FinishKind::ForcedDraw)
        }
        _ => None,
    }
}

/// Whether `condition` compares a quantity with the number of cards in its
/// controller's library (CR 401.3: any player may count them).
fn counts_controllers_library(condition: &AbilityCondition) -> bool {
    let library = |expr: &QuantityExpr| {
        matches!(
            expr,
            QuantityExpr::Ref {
                qty: QuantityRef::ZoneCardCount {
                    zone: ZoneRef::Library,
                    scope: CountScope::Controller,
                    ..
                }
            }
        )
    };
    matches!(condition, AbilityCondition::QuantityCheck { lhs, rhs, .. } if library(lhs) || library(rhs))
}

/// How a permanent spends a resource on a win: the order payoffs are tried in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Spend {
    /// One ability spends the resource and presses an opponent.
    Directly,
    /// One ability spends the resource on something another ability of the
    /// same card spends on pressing an opponent (Walking Ballista: mana on a
    /// counter, a counter on damage).
    ThroughItself,
}

/// A permanent that may spend what a loop made, and how sure the graph is of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PayoffRank {
    spend: Spend,
    /// Whether some ability on the way has an effect the graph does not model.
    unmodeled: bool,
}

/// What a loop that made `made` without bound also made without bound, by the
/// rules for what those events are:
///
/// - CR 111.1 + CR 603.6a: a token is put onto the battlefield, so every token
///   made is a permanent entering it.
/// - CR 700.4 + CR 603.6c: a creature that dies leaves the battlefield.
/// - CR 701.21a + CR 603.6c: a sacrificed permanent moves from the battlefield
///   to its owner's graveyard, leaving the battlefield.
pub(crate) fn spendable(made: &BTreeSet<AxisKey>) -> BTreeSet<AxisKey> {
    let mut axes = made.clone();
    for axis in made {
        match axis {
            AxisKey::Tokens => {
                axes.insert(AxisKey::Etb);
            }
            AxisKey::Death | AxisKey::Sac => {
                axes.insert(AxisKey::Ltb);
            }
            AxisKey::Mana
            | AxisKey::Damage
            | AxisKey::Life
            | AxisKey::Library
            | AxisKey::Counter(..)
            | AxisKey::AnyCounter
            | AxisKey::Trigger(_)
            | AxisKey::Casts
            | AxisKey::Draw
            | AxisKey::Tap
            | AxisKey::ExtraTurn
            | AxisKey::Etb
            | AxisKey::Ltb
            | AxisKey::Landfall
            | AxisKey::Combat
            | AxisKey::ReturnToHand
            | AxisKey::MainPhase => {}
        }
    }
    axes
}

/// The events the abilities of `faces` make happen, which a permanent beside
/// them may trigger on (CR 603.2): what a loop of those cards that the engine
/// offers as a plain repeat makes each time around, though its certificate
/// names nothing it makes without bound (nothing in play listens to it yet). A
/// sacrifice cost, for one, makes a creature die and leave the battlefield
/// (CR 701.21a, CR 700.4). A spell the loop casts over again is no ability's
/// doing: the search that found the loop names what that makes happen
/// ([`super::certify::LineSearch::recast`]).
pub(crate) fn events_of<'a>(faces: impl IntoIterator<Item = &'a CardFace>) -> BTreeSet<AxisKey> {
    let sources: Vec<AbilitySource<'_>> = faces.into_iter().map(AbilitySource::from).collect();
    let mut events = BTreeSet::new();
    for node in ability_nodes(&sources) {
        for axis in node.produces {
            let event = match axis {
                AxisKey::Death
                | AxisKey::Etb
                | AxisKey::Ltb
                | AxisKey::Sac
                | AxisKey::Tokens
                | AxisKey::Casts
                | AxisKey::Draw
                | AxisKey::Landfall
                | AxisKey::Trigger(_) => true,
                AxisKey::Mana
                | AxisKey::Damage
                | AxisKey::Life
                | AxisKey::Library
                | AxisKey::Counter(..)
                | AxisKey::AnyCounter
                | AxisKey::Tap
                | AxisKey::ExtraTurn
                | AxisKey::Combat
                | AxisKey::ReturnToHand
                | AxisKey::MainPhase => false,
            };
            if event {
                events.insert(axis);
            }
        }
    }
    events
}

/// How `face` may spend one of `axes` on a win from the battlefield, or `None`
/// when it cannot: it is no permanent a rehearsal can set out ahead of the
/// loop (`set_out_ahead`: a land, which a practice position puts out on its own
/// terms, an instant or sorcery, an Aura, a card cast for X), or none of its
/// abilities spends one of them on an opponent.
pub(crate) fn battlefield_payoff(
    face: &CardFace,
    axes: &BTreeSet<AxisKey>,
    set_out_ahead: impl Fn(&CardFace) -> bool,
) -> Option<PayoffRank> {
    if face.card_type.core_types.contains(&CoreType::Land) || !set_out_ahead(face) {
        return None;
    }
    // CR 602.1 + CR 701.26a: an ability whose cost taps its source is used once
    // until something untaps it, so it spends no unbounded resource, unless
    // what the loop makes without bound is untapping.
    let untaps = axes.contains(&AxisKey::Tap);
    let nodes: Vec<AbilityNode> = ability_nodes(&[AbilitySource::from(face)])
        .into_iter()
        .filter(|node| untaps || !node.requires.contains(&AxisKey::Tap))
        .collect();
    let modeled = |node: &AbilityNode| node.completeness == ModelCompleteness::FullyModeled;
    let mut best: Option<PayoffRank> = None;
    for spender in nodes
        .iter()
        .filter(|node| axes.iter().any(|axis| spends(face, node, *axis)))
    {
        let rank = if spender.presses_an_opponent() {
            Some(PayoffRank {
                spend: Spend::Directly,
                unmodeled: !modeled(spender),
            })
        } else {
            nodes
                .iter()
                .filter(|finisher| {
                    finisher.presses_an_opponent()
                        && spender.produces.iter().any(|produced| {
                            finisher
                                .requires
                                .iter()
                                .any(|required| axis_matches(produced, required))
                        })
                })
                .map(|finisher| PayoffRank {
                    spend: Spend::ThroughItself,
                    unmodeled: !modeled(spender) || !modeled(finisher),
                })
                .min()
        };
        best = best.into_iter().chain(rank).min();
    }
    best
}

/// Whether `node` of `face` spends the unbounded `axis`. Every cost "requires"
/// mana, so for mana only an activated ability counts (CR 602.1): one the
/// controller can pay again and again while the mana lasts. For anything else,
/// an ability that requires it: a trigger on the event (CR 603.2), or a cost.
fn spends(face: &CardFace, node: &AbilityNode, axis: AxisKey) -> bool {
    match axis {
        AxisKey::Mana => {
            node.requires.contains(&AxisKey::Mana)
                && match node.origin.slot {
                    AbilitySlot::Ability(index) => face
                        .abilities
                        .get(index)
                        .is_some_and(|ability| ability.kind == AbilityKind::Activated),
                    AbilitySlot::Trigger(_)
                    | AbilitySlot::Replacement(_)
                    | AbilitySlot::Granted { .. } => false,
                }
        }
        AxisKey::Damage
        | AxisKey::Life
        | AxisKey::Library
        | AxisKey::Counter(..)
        | AxisKey::AnyCounter
        | AxisKey::Trigger(_)
        | AxisKey::Tokens
        | AxisKey::Casts
        | AxisKey::Draw
        | AxisKey::Tap
        | AxisKey::ExtraTurn
        | AxisKey::Etb
        | AxisKey::Ltb
        | AxisKey::Death
        | AxisKey::Sac
        | AxisKey::Landfall
        | AxisKey::Combat
        | AxisKey::ReturnToHand
        | AxisKey::MainPhase => node
            .requires
            .iter()
            .any(|required| axis_matches(&axis, required)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(name: &str) -> &'static CardFace {
        crate::test_support::shared_integration_card_db()
            .get_face_by_name(name)
            .unwrap_or_else(|| panic!("{name} is in the card fixture"))
    }

    fn payoff_for(name: &str, made: &[AxisKey]) -> Option<PayoffRank> {
        let made: BTreeSet<AxisKey> = made.iter().copied().collect();
        let face = face(name);
        battlefield_payoff(face, &spendable(&made), |face| {
            !face.mana_cost.has_x() && !face.card_type.core_types.contains(&CoreType::Sorcery)
        })
    }

    /// CR 603.2: a drain on deaths spends deaths, and damage on entries spends the tokens a
    /// loop makes (CR 111.1 + CR 603.6a: each one enters the battlefield). Neither spends mana.
    #[test]
    fn a_trigger_that_drains_or_burns_spends_the_events_it_triggers_on() {
        let directly = Some(PayoffRank {
            spend: Spend::Directly,
            unmodeled: false,
        });
        assert_eq!(
            payoff_for("Zulaport Cutthroat", &[AxisKey::Death]),
            directly
        );
        assert_eq!(payoff_for("Blood Artist", &[AxisKey::Death]), directly);
        assert_eq!(payoff_for("Impact Tremors", &[AxisKey::Tokens]), directly);
        assert_eq!(payoff_for("Impact Tremors", &[AxisKey::Death]), None);
        assert_eq!(payoff_for("Zulaport Cutthroat", &[AxisKey::Mana]), None);
    }

    /// A card that spends nothing on an opponent is no payoff a rehearsal sets out: Soul Warden
    /// only gains life, Grizzly Bears has no ability, and Walking Ballista is cast for X (it is
    /// tried in hand instead).
    #[test]
    fn a_card_that_cannot_spend_a_resource_on_an_opponent_is_no_payoff() {
        assert_eq!(payoff_for("Soul Warden", &[AxisKey::Tokens]), None);
        assert_eq!(payoff_for("Grizzly Bears", &[AxisKey::Mana]), None);
        assert_eq!(payoff_for("Walking Ballista", &[AxisKey::Mana]), None);
    }

    /// Rocket Launcher, printed from its Oracle text through the card-data pipeline (it is not
    /// in the test fixture): "{2}: This artifact deals 1 damage to any target. ..." A
    /// repeatable mana sink that presses an opponent directly, so it spends mana, not deaths.
    #[test]
    fn a_repeatable_mana_sink_spends_mana() {
        let card: engine::database::mtgjson::AtomicCard = serde_json::from_value(serde_json::json!({
            "name": "Rocket Launcher",
            "manaCost": "{4}",
            "colors": [],
            "colorIdentity": [],
            "text": "{2}: Rocket Launcher deals 1 damage to any target. Destroy Rocket Launcher at the beginning of the next end step. Activate only if you've controlled Rocket Launcher continuously since the beginning of your most recent turn.",
            "layout": "normal",
            "type": "Artifact",
            "types": ["Artifact"],
            "subtypes": [],
            "supertypes": [],
            "manaValue": 4.0,
            "identifiers": {"scryfallOracleId": "11720db4-5b6b-49ba-bf31-4d944921d6f1"},
            "isGameChanger": false,
            "foreignData": [],
            "relatedCards": {},
        }))
        .expect("an MTGJSON atomic card");
        let launcher = engine::database::synthesis::build_oracle_face(&card, None);
        let made = |axes: &[AxisKey]| spendable(&axes.iter().copied().collect());
        let ahead = |face: &CardFace| !face.mana_cost.has_x();
        // Its delayed "destroy" is beyond the graph's model, which the rank says.
        assert_eq!(
            battlefield_payoff(&launcher, &made(&[AxisKey::Mana]), ahead),
            Some(PayoffRank {
                spend: Spend::Directly,
                unmodeled: true,
            })
        );
        assert_eq!(
            battlefield_payoff(&launcher, &made(&[AxisKey::Death]), ahead),
            None
        );
    }

    /// CR 120.1 + CR 120.3a: Aether Flash ("Whenever a creature enters, this enchantment deals 2
    /// damage to it."), printed from its Oracle text, damages the entering creature, never a
    /// player: no payoff for a token loop, where Impact Tremors, whose damage is dealt to each
    /// opponent, is.
    #[test]
    fn damage_to_the_entering_creature_spends_no_entries() {
        let card: engine::database::mtgjson::AtomicCard =
            serde_json::from_value(serde_json::json!({
                "name": "Aether Flash",
                "manaCost": "{2}{R}{R}",
                "colors": ["R"],
                "colorIdentity": ["R"],
                "text": "Whenever a creature enters, Aether Flash deals 2 damage to it.",
                "layout": "normal",
                "type": "Enchantment",
                "types": ["Enchantment"],
                "subtypes": [],
                "supertypes": [],
                "manaValue": 4.0,
                "identifiers": {},
                "isGameChanger": false,
                "foreignData": [],
                "relatedCards": {},
            }))
            .expect("an MTGJSON atomic card");
        let flash = engine::database::synthesis::build_oracle_face(&card, None);
        let tokens: BTreeSet<AxisKey> = spendable(&BTreeSet::from([AxisKey::Tokens]));
        assert_eq!(battlefield_payoff(&flash, &tokens, |_| true), None);
        assert!(battlefield_payoff(face("Impact Tremors"), &tokens, |_| true).is_some());
    }

    /// CR 701.26a: Prodigal Pyromancer's "{T}: This creature deals 1 damage to any target." is
    /// used once until it untaps, so it spends no unbounded mana; a loop that untaps without
    /// bound pays its cost every time.
    #[test]
    fn a_tap_ability_spends_only_an_unbounded_untap() {
        assert_eq!(payoff_for("Prodigal Pyromancer", &[AxisKey::Mana]), None);
        assert!(payoff_for("Prodigal Pyromancer", &[AxisKey::Tap]).is_some());
    }

    /// CR 701.21a + CR 700.4: a sacrifice cost kills a creature, so a loop of Phyrexian Altar
    /// makes deaths each time around; Grizzly Bears makes nothing.
    #[test]
    fn a_sacrifice_cost_makes_deaths() {
        let events = events_of([face("Phyrexian Altar")]);
        assert!(events.contains(&AxisKey::Death), "{events:?}");
        assert!(events_of([face("Grizzly Bears")]).is_empty());
    }

    /// CR 104.2b + CR 121.4: forced-draw finishers that sort ahead of
    /// Thassa's Oracle by name never crowd it out: each kind keeps its own
    /// [`MAX_FINISHERS`], so the fourth forced draw, Windfall, is dropped.
    #[test]
    fn each_kind_of_finisher_keeps_its_own_cap() {
        let names = [
            "Day's Undoing",
            "Echo of Eons",
            "Faerie Mastermind",
            "Thassa's Oracle",
            "Windfall",
        ];
        let finishers = graveyard_finishers(names.iter().map(|name| face(name)));
        let kinds: Vec<(&str, FinishKind)> = finishers
            .iter()
            .map(|(face, kind)| (face.name.as_str(), *kind))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("Thassa's Oracle", FinishKind::EmptyLibrary),
                ("Day's Undoing", FinishKind::ForcedDraw),
                ("Echo of Eons", FinishKind::ForcedDraw),
                ("Faerie Mastermind", FinishKind::ForcedDraw),
            ]
        );
    }

    /// CR 121.1 + CR 121.4: the seat keeps as many cards as a forced draw makes
    /// it draw: one for Faerie Mastermind's "Each player draws a card.", seven
    /// for Wheel of Fortune's. A card that is no forced-draw finisher has none.
    #[test]
    fn a_forced_draw_keeps_the_cards_the_seat_draws() {
        assert_eq!(forced_draw_keep(face("Faerie Mastermind")), Some(1));
        assert_eq!(forced_draw_keep(face("Wheel of Fortune")), Some(7));
        assert_eq!(forced_draw_keep(face("Thassa's Oracle")), None);
    }
}
