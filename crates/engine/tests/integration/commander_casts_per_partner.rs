//! CR 903.8 + CR 702.124d: with two commanders, "the number of times it's been
//! cast from the command zone this game" is the one commander's own count. "When
//! casting a commander with partner, ignore how many times your other commander
//! has been cast."
//!
//! Myth Unbound, Opal Palace and Study Hall each say "it's been cast" about the
//! commander being cast, and each read both partners' casts together. Myth
//! Unbound's discount also has to know that the spell being cast is a commander
//! (CR 903.3d). "You've cast your commander" (Skull Storm) still counts them
//! together.

use engine::game::commander::record_commander_cast;
use engine::game::quantity::resolve_quantity;
use engine::game::scenario::{GameRunner, GameScenario, P0};
use engine::parser::oracle::parse_oracle_text;
use engine::types::ability::{Effect, PlayerScope, QuantityExpr, QuantityRef};
use engine::types::counter::CounterType;
use engine::types::game_state::WaitingFor;
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaCost, ManaSpellGrant, ManaType, ManaUnit};
use engine::types::phase::Phase;
use engine::types::zones::Zone;

/// Verbatim Oracle text (Scryfall).
const MYTH_UNBOUND: &str = "Your commander costs {1} less to cast for each time it's been cast from the command zone this game.\nWhenever your commander is put into the command zone from anywhere, draw a card.";
const OPAL_PALACE: &str = "{T}: Add {C}.\n{1}, {T}: Add one mana of any color in your commander's color identity. If you spend this mana to cast your commander, it enters with a number of additional +1/+1 counters on it equal to the number of times it's been cast from the command zone this game.";
const STUDY_HALL: &str = "{T}: Add {C}.\n{1}, {T}: Add one mana of any color. When you spend this mana to cast your commander, scry X, where X is the number of times it's been cast from the command zone this game.";

fn mana_grants(oracle: &str, name: &str) -> Vec<ManaSpellGrant> {
    parse_oracle_text(oracle, name, &[], &["Land".to_string()], &[])
        .abilities
        .iter()
        .find_map(|ability| match &*ability.effect {
            Effect::Mana { grants, .. } if !grants.is_empty() => Some(grants.clone()),
            _ => None,
        })
        .expect("the land's second ability makes mana with a rider")
}

fn colorless(count: usize) -> Vec<ManaUnit> {
    vec![ManaUnit::new(ManaType::Colorless, ObjectId(0), false, vec![]); count]
}

/// P0's two commanders in the command zone, each printed at {4}: the first cast
/// `first` times from there this game, the second `second` times. `add` puts the
/// card under test and P0's mana in place.
fn partners(
    first: u32,
    second: u32,
    add: impl FnOnce(&mut GameScenario),
) -> (GameRunner, ObjectId, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_library_top(P0, &["One", "Two", "Three", "Four", "Five", "Six"]);
    let mut commander = |name: &str| {
        let id = scenario
            .add_creature(P0, name, 2, 2)
            .with_mana_cost(ManaCost::generic(4))
            .id();
        scenario.with_commander(id);
        id
    };
    let (one, other) = (commander("First Partner"), commander("Second Partner"));
    add(&mut scenario);
    let mut runner = scenario.build();
    runner.state_mut().format_config.command_zone = true;
    for (id, casts) in [(one, first), (other, second)] {
        for _ in 0..casts {
            record_commander_cast(runner.state_mut(), id);
        }
    }
    (runner, one, other)
}

/// The mana P0 has left of `floating` after casting `commander`.
fn paid(runner: &mut GameRunner, commander: ObjectId, floating: usize) -> usize {
    let commit = runner.cast(commander).commit();
    assert_eq!(commit.state().objects[&commander].zone, Zone::Stack);
    floating - commit.state().players[0].mana_pool.total()
}

/// CR 601.2f + CR 903.8: cast twice before, a {4} commander costs {4} + {4} tax
/// less {2} from Myth Unbound (its 2018-07-13 ruling: "this reduces the commander
/// tax to {1}"). Its partner's three casts take nothing off.
#[test]
fn myth_unbound_takes_off_only_that_commanders_casts() {
    let (mut runner, one, _) = partners(2, 3, |scenario| {
        scenario.add_enchantment_from_oracle(P0, "Myth Unbound", MYTH_UNBOUND);
        scenario.with_mana_pool(P0, colorless(12));
    });
    assert_eq!(paid(&mut runner, one, 12), 6);

    let (mut runner, _, other) = partners(2, 3, |scenario| {
        scenario.add_enchantment_from_oracle(P0, "Myth Unbound", MYTH_UNBOUND);
        scenario.with_mana_pool(P0, colorless(12));
    });
    assert_eq!(paid(&mut runner, other, 12), 7);
}

/// A commander cast for the first time costs its mana cost however often its
/// partner was cast.
#[test]
fn myth_unbound_gives_a_first_cast_no_discount() {
    let (mut runner, one, _) = partners(0, 3, |scenario| {
        scenario.add_enchantment_from_oracle(P0, "Myth Unbound", MYTH_UNBOUND);
        scenario.with_mana_pool(P0, colorless(12));
    });
    assert_eq!(paid(&mut runner, one, 12), 4);
}

/// Opal Palace's 2020-11-10 ruling: the count "includes the most recent time".
/// Cast once before and once now, the commander enters with two counters.
#[test]
fn opal_palace_counts_only_that_commanders_casts() {
    let (mut runner, one, _) = partners(1, 3, |scenario| {
        let opal = scenario
            .add_land_from_oracle(P0, "Opal Palace", OPAL_PALACE)
            .id();
        let mut mana = colorless(5);
        let mut rider = ManaUnit::new(ManaType::Colorless, opal, false, vec![]);
        rider.grants = mana_grants(OPAL_PALACE, "Opal Palace");
        mana.push(rider);
        scenario.with_mana_pool(P0, mana);
    });
    runner
        .cast(one)
        .resolve()
        .assert_zone(&[one], Zone::Battlefield);
    assert_eq!(
        runner.state().objects[&one]
            .counters
            .get(&CounterType::Plus1Plus1),
        Some(&2)
    );
}

/// CR 603.3: Study Hall's trigger resolves above the commander, which has now been
/// cast twice, so P0 scries 2 and not the five casts of both partners.
#[test]
fn study_hall_counts_only_that_commanders_casts() {
    let (mut runner, one, _) = partners(1, 3, |scenario| {
        let hall = scenario
            .add_land_from_oracle(P0, "Study Hall", STUDY_HALL)
            .id();
        let mut mana = colorless(5);
        let mut rider = ManaUnit::new(ManaType::Colorless, hall, false, vec![]);
        rider.grants = mana_grants(STUDY_HALL, "Study Hall");
        mana.push(rider);
        scenario.with_mana_pool(P0, mana);
    });
    runner.cast(one).commit();
    assert_eq!(
        runner.state().stack.len(),
        2,
        "the commander and Study Hall's trigger"
    );
    runner.pass_both_players();
    let WaitingFor::ScryChoice { player, cards } = &runner.state().waiting_for else {
        panic!("expected a scry, got {:?}", runner.state().waiting_for);
    };
    assert_eq!((*player, cards.len()), (P0, 2));
}

/// CR 702.124e: "each time you've cast your commander" is true of either partner,
/// so Skull Storm's count stays both together.
#[test]
fn each_time_you_have_cast_your_commander_counts_both() {
    let skull_storm = parse_oracle_text(
        "When you cast this spell, copy it for each time you've cast your commander from the command zone this game.\nEach opponent sacrifices a creature of their choice. Each opponent who can't loses half their life, rounded up.",
        "Skull Storm",
        &[],
        &["Sorcery".to_string()],
        &[],
    );
    let count = skull_storm.triggers[0]
        .execute
        .as_ref()
        .and_then(|execute| execute.repeat_for.clone())
        .expect("Skull Storm repeats its copy");
    assert!(matches!(
        &count,
        QuantityExpr::Ref {
            qty: QuantityRef::CommanderCastFromCommandZoneCount {
                player: PlayerScope::Controller,
                ..
            }
        }
    ));
    let (runner, one, _) = partners(1, 3, |_| {});
    assert_eq!(resolve_quantity(runner.state(), &count, P0, one), 4);
}
