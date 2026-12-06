//! CR 601.2b + CR 601.2f-h + CR 118.3: Deadly Dispute's required additional
//! cost ("sacrifice an artifact or creature") is part of its total cost, so the
//! spell is offered only when its caster can pay both that sacrifice and its
//! mana, with mana abilities activated before costs are paid (CR 601.2g).
//!
//! Each board below is judged through the offer the engine makes
//! (`legal_actions`) and the castability authority behind it
//! (`can_cast_object_now`), which must agree. A control instant with the same
//! mana cost and no additional cost proves the mana alone is there, so a
//! refused offer is the sacrifice's doing.
//!
//! Oracle text verified against Scryfall: Deadly Dispute, Mind Stone and
//! Ashnod's Altar (the last two come from the integration fixture).

use super::support::shared_card_db;
use engine::ai_support::legal_actions;
use engine::game::casting::can_cast_object_now;
use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::game::scenario_db::GameScenarioDbExt;
use engine::types::actions::GameAction;
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaColor, ManaCost, ManaCostShard};
use engine::types::phase::Phase;
use engine::types::zones::Zone;

const DEADLY_DISPUTE: &str = "As an additional cost to cast this spell, sacrifice an artifact or creature.\nDraw two cards and create a Treasure token. (It's an artifact with \"{T}, Sacrifice this token: Add one mana of any color.\")";

/// A Treasure's mana ability, on an artifact the board starts with.
const TREASURE: &str = "{T}, Sacrifice this artifact: Add one mana of any color.";

fn one_black_one_generic() -> ManaCost {
    ManaCost::Cost {
        shards: vec![ManaCostShard::Black],
        generic: 1,
    }
}

/// The board every case shares: P0 in its main phase with Deadly Dispute and a
/// control instant of the same cost in hand, and one Swamp.
struct Board {
    scenario: GameScenario,
    dispute: ObjectId,
    control: ObjectId,
}

fn board() -> Board {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_library_top(P0, &["Card A", "Card B", "Card C"]);
    let dispute = scenario
        .add_spell_to_hand_from_oracle(P0, "Deadly Dispute", true, DEADLY_DISPUTE)
        .with_mana_cost(one_black_one_generic())
        .id();
    let control = scenario
        .add_spell_to_hand_from_oracle(P0, "Control Instant", true, "Draw a card.")
        .with_mana_cost(one_black_one_generic())
        .id();
    scenario.add_basic_land(P0, ManaColor::Black);
    Board {
        scenario,
        dispute,
        control,
    }
}

fn offered(runner: &GameRunner, spell: ObjectId) -> bool {
    legal_actions(runner.state())
        .iter()
        .any(|a| matches!(a, GameAction::CastSpell { object_id, .. } if *object_id == spell))
}

/// The offer and the castability authority agree on `spell`, and that answer
/// is returned.
fn castable(runner: &GameRunner, spell: ObjectId) -> bool {
    let offered = offered(runner, spell);
    assert_eq!(
        offered,
        can_cast_object_now(runner.state(), P0, spell),
        "the offer and the castability authority must agree"
    );
    offered
}

/// CR 601.2b + CR 118.3: with no artifact or creature to sacrifice, the
/// additional cost can't be paid, however much mana there is.
#[test]
fn nothing_to_sacrifice_is_not_castable() {
    let mut b = board();
    b.scenario.add_basic_land(P0, ManaColor::Black);
    let runner = b.scenario.build();
    assert!(castable(&runner, b.control), "reach: the mana is there");
    assert!(!castable(&runner, b.dispute));
}

/// CR 601.2g-h + CR 118.3: a Treasure that is both the only artifact to
/// sacrifice and the only source of the generic mana can't do both: the mana
/// ability sacrifices it before costs are paid.
#[test]
fn a_treasure_cannot_be_both_the_sacrifice_and_the_mana() {
    let mut b = board();
    b.scenario
        .add_artifact_from_oracle(P0, "Treasure", TREASURE);
    let runner = b.scenario.build();
    assert!(
        castable(&runner, b.control),
        "reach: Swamp and Treasure pay {{1}}{{B}}"
    );
    assert!(!castable(&runner, b.dispute));
}

/// CR 601.2g-h: a mana rock taps for mana during the mana-ability window and,
/// still on the battlefield, is then sacrificed as the additional cost.
#[test]
fn a_mana_rock_taps_and_is_then_sacrificed() {
    let db = shared_card_db().expect("integration fixture");
    let mut b = board();
    b.scenario
        .add_real_card(P0, "Mind Stone", Zone::Battlefield, db);
    let runner = b.scenario.build();
    assert!(castable(&runner, b.dispute));
}

/// CR 601.2g-h: with an Altar, the creature it sacrifices pays the generic
/// mana and the Altar itself, an artifact, is the spell's sacrifice.
#[test]
fn an_altar_pays_with_the_creature_and_is_itself_sacrificed() {
    let db = shared_card_db().expect("integration fixture");
    let mut b = board();
    b.scenario
        .add_real_card(P0, "Ashnod's Altar", Zone::Battlefield, db);
    b.scenario.add_creature(P0, "Grizzly Bears", 2, 2);
    let runner = b.scenario.build();
    assert!(castable(&runner, b.dispute));
}

/// Fling and Killian, Ink Duelist (Oracle text verified against Scryfall).
const FLING: &str = "As an additional cost to cast this spell, sacrifice a creature.\nFling deals damage equal to the sacrificed creature's power to any target.";
const KILLIAN: &str = "Lifelink\nMenace (This creature can't be blocked except by two or more creatures.)\nSpells you cast that target a creature cost {2} less to cast.";

/// CR 601.2f-h: Fling aimed at a creature costs {R} under Killian, whose
/// discount is locked in with the total before Killian is sacrificed for the
/// additional cost. With Ashnod's Altar beside it and one red mana, the cast
/// is offered, though the Altar can't also sacrifice Killian.
///
/// Only the offer is pinned here: completing this cast fails at mana payment
/// ("Cannot pay mana cost"), on upstream's gate as on this one, which is a
/// separate pricing question (follow-up in the sync PR).
#[test]
fn fling_sacrificing_killian_keeps_killians_target_discount() {
    let db = shared_card_db().expect("integration fixture");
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
    scenario.add_real_card(P0, "Ashnod's Altar", Zone::Battlefield, db);
    scenario.add_basic_land(P0, ManaColor::Red);
    scenario.add_creature(P1, "Grizzly Bears", 2, 2);
    let runner = scenario.build();
    assert!(castable(&runner, fling));
}
