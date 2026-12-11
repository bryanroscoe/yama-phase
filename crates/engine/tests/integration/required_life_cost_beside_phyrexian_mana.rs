//! CR 119.4 + CR 107.4f + CR 601.2f-h: a required "pay N life" additional cost
//! and life paid for Phyrexian mana come out of one life total. A `{B/P}` spell
//! with a required "pay 2 life", cast with no black source, needs 4 life: at 3
//! each payment can be made on its own, but not both.
//!
//! The spell is synthetic (labelled): no printed card pairs `{B/P}` with a
//! required life payment, but both are ordinary legs of the class.

use engine::ai_support::legal_actions;
use engine::game::casting::can_cast_object_now;
use engine::game::scenario::{GameRunner, GameScenario, P0};
use engine::types::actions::GameAction;
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaCost, ManaCostShard};
use engine::types::phase::Phase;

/// Synthetic (labelled) required life payment.
const PAY_TWO_LIFE: &str = "As an additional cost to cast this spell, pay 2 life.\nDraw a card.";

fn board(life: i32) -> (GameRunner, ObjectId) {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_life(P0, life);
    scenario.with_library_top(P0, &["Card A", "Card B"]);
    let spell = scenario
        .add_spell_to_hand_from_oracle(P0, "Life Rite", true, PAY_TWO_LIFE)
        .with_mana_cost(ManaCost::Cost {
            shards: vec![ManaCostShard::PhyrexianBlack],
            generic: 0,
        })
        .id();
    (scenario.build(), spell)
}

/// The offer (`legal_actions`) and the castability authority agree on `spell`,
/// and that answer is returned.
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

#[test]
fn three_life_cannot_pay_both_the_required_life_and_phyrexian_mana() {
    let (runner, spell) = board(3);
    assert!(!castable(&runner, spell));
}

#[test]
fn four_life_pays_both_down_to_zero() {
    // CR 119.4: a player may pay life down to exactly 0.
    let (runner, spell) = board(4);
    assert!(castable(&runner, spell));
}
