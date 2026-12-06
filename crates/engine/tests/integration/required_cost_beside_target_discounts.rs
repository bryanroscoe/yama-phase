//! CR 601.2f-h + CR 118.3 + CR 119.4: a spell's total is locked in with the
//! target-dependent discounts of its chosen targets (Killian, Ink Duelist's
//! "Spells you cast that target a creature cost {2} less to cast"), but its
//! required additional cost is still paid beside that total: the life it pays
//! and the permanent it sacrifices can't also pay for the mana.
//!
//! Each board is judged through the offer (`legal_actions`) and the
//! castability authority behind it (`can_cast_object_now`), which must agree,
//! beside a control one resource away.
//!
//! Oracle text verified against Scryfall: Fling, Fumarole, Killian, Ink
//! Duelist, K'rrik, Son of Yawgmoth, Phyrexian Altar and Festival of Embers.

use engine::ai_support::legal_actions;
use engine::game::casting::can_cast_object_now;
use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::types::actions::GameAction;
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaColor, ManaCost, ManaCostShard};
use engine::types::phase::Phase;

const FLING: &str = "As an additional cost to cast this spell, sacrifice a creature.\nFling deals damage equal to the sacrificed creature's power to any target.";
const FUMAROLE: &str =
    "As an additional cost to cast this spell, pay 3 life.\nDestroy target creature and target land.";
const KILLIAN: &str = "Lifelink\nMenace (This creature can't be blocked except by two or more creatures.)\nSpells you cast that target a creature cost {2} less to cast.";
const KRRIK: &str = "({B/P} can be paid with either {B} or 2 life.)\nLifelink\nFor each {B} in a cost, you may pay 2 life rather than pay that mana.\nWhenever you cast a black spell, put a +1/+1 counter on K'rrik.";
const PHYREXIAN_ALTAR: &str = "Sacrifice a creature: Add one mana of any color.";
const FESTIVAL_OF_EMBERS: &str = "During your turn, you may cast instant and sorcery spells from your graveyard by paying 1 life in addition to their other costs.\nIf a card or token would be put into your graveyard from anywhere, exile it instead.\n{1}{R}: Sacrifice this enchantment.";

/// The offer and the castability authority agree on `spell`, and that answer
/// is returned.
fn castable(runner: &GameRunner, spell: ObjectId) -> bool {
    let offered = legal_actions(runner.state())
        .iter()
        .any(|a| matches!(a, GameAction::CastSpell { object_id, .. } if *object_id == spell));
    assert_eq!(
        offered,
        can_cast_object_now(runner.state(), P0, spell),
        "the offer and the castability authority must agree"
    );
    offered
}

/// Fling under Killian, Killian the only creature, Phyrexian Altar beside it,
/// and `mountains` Mountains; an opposing creature to aim at.
fn fling_board(mountains: usize) -> (GameRunner, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let fling = scenario
        .add_spell_to_hand_from_oracle(P0, "Fling", true, FLING)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Red],
            generic: 1,
        })
        .id();
    scenario.add_creature_from_oracle(P0, "Killian, Ink Duelist", 2, 2, KILLIAN);
    scenario.add_artifact_from_oracle(P0, "Phyrexian Altar", PHYREXIAN_ALTAR);
    for _ in 0..mountains {
        scenario.add_basic_land(P0, ManaColor::Red);
    }
    scenario.add_creature(P1, "Grizzly Bears", 2, 2);
    (scenario.build(), fling)
}

/// CR 118.3 + CR 601.2g-h: Killian is the only creature, so it is both Fling's
/// sacrifice and the only creature Phyrexian Altar could turn into the {R}
/// Killian's discount leaves. It can't be both.
#[test]
fn fling_cant_sacrifice_killian_twice() {
    let (runner, fling) = fling_board(0);
    assert!(!castable(&runner, fling));
}

/// Control: a Mountain pays the {R}, and Killian is the sacrifice.
#[test]
fn fling_with_a_mountain_sacrifices_killian_once() {
    let (runner, fling) = fling_board(1);
    assert!(castable(&runner, fling));
}

/// Fumarole under Killian (aimed at a creature: {1}{B}{R}) with K'rrik's
/// permission to pay its {B} with 2 life, two Mountains and `life` life; an
/// opposing creature and land to aim at, and `crowd` more of each.
fn fumarole_board(life: i32, crowd: usize) -> (GameRunner, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_life(P0, life);
    let fumarole = scenario
        .add_spell_to_hand_from_oracle(P0, "Fumarole", false, FUMAROLE)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::Black, ManaCostShard::Red],
            generic: 3,
        })
        .id();
    scenario.add_creature_from_oracle(P0, "Killian, Ink Duelist", 2, 2, KILLIAN);
    scenario.add_creature_from_oracle(P0, "K'rrik, Son of Yawgmoth", 2, 2, KRRIK);
    scenario.add_basic_land(P0, ManaColor::Red);
    scenario.add_basic_land(P0, ManaColor::Red);
    for _ in 0..=crowd {
        scenario.add_creature(P1, "Grizzly Bears", 2, 2);
        scenario.add_basic_land(P1, ManaColor::Green);
    }
    (scenario.build(), fumarole)
}

/// CR 119.4 + CR 601.2h: the required 3 life and K'rrik's 2 life for the {B}
/// come out of one total: 5, more than 4.
#[test]
fn fumarole_cant_pay_its_life_and_krriks_from_four() {
    let (runner, fumarole) = fumarole_board(4, 0);
    assert!(!castable(&runner, fumarole));
}

/// Control: at 5 life both are paid, down to exactly 0 (CR 119.4).
#[test]
fn fumarole_pays_its_life_and_krriks_from_five() {
    let (runner, fumarole) = fumarole_board(5, 0);
    assert!(castable(&runner, fumarole));
}

/// Fumarole in the graveyard under Festival of Embers, which adds 1 life to its
/// cost, with Killian, K'rrik, two Mountains and `life` life; an opposing
/// creature and land to aim at.
fn festival_board(life: i32) -> (GameRunner, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_life(P0, life);
    let mut builder = scenario.add_spell_to_graveyard(P0, "Fumarole", false);
    builder.from_oracle_text(FUMAROLE);
    builder.with_mana_cost(ManaCost::Cost {
        shards: vec![ManaCostShard::Black, ManaCostShard::Red],
        generic: 3,
    });
    let fumarole = builder.id();
    scenario.add_enchantment_from_oracle(P0, "Festival of Embers", FESTIVAL_OF_EMBERS);
    scenario.add_creature_from_oracle(P0, "Killian, Ink Duelist", 2, 2, KILLIAN);
    scenario.add_creature_from_oracle(P0, "K'rrik, Son of Yawgmoth", 2, 2, KRRIK);
    scenario.add_basic_land(P0, ManaColor::Red);
    scenario.add_basic_land(P0, ManaColor::Red);
    scenario.add_creature(P1, "Grizzly Bears", 2, 2);
    scenario.add_basic_land(P1, ManaColor::Green);
    (scenario.build(), fumarole)
}

/// CR 601.2f + CR 119.4: cast from the graveyard, Fumarole commits 3 life,
/// Festival's 1 and K'rrik's 2 for the {B}: 6, more than 5.
#[test]
fn a_permissions_life_is_reserved_with_the_spells() {
    let (runner, fumarole) = festival_board(5);
    assert!(!castable(&runner, fumarole));
}

/// Control: at 6 life all three are paid.
#[test]
fn a_permissions_life_is_paid_from_six() {
    let (runner, fumarole) = festival_board(6);
    assert!(castable(&runner, fumarole));
}

/// CR 119.4 + CR 601.2f-h: with 65 opposing creatures and 65 opposing lands,
/// more target assignments than the pricing judges one by one, the spell is
/// judged at its best total with the required cost's life still reserved: not
/// castable at 4 life.
#[test]
fn a_crowded_board_still_reserves_the_required_life() {
    let (runner, fumarole) = fumarole_board(4, 64);
    assert!(!castable(&runner, fumarole));
}

/// Control: the same crowd at 5 life.
#[test]
fn a_crowded_board_pays_the_required_life_from_five() {
    let (runner, fumarole) = fumarole_board(5, 64);
    assert!(castable(&runner, fumarole));
}
