//! CR 509.1d-g: a blocking tax is quoted for an already-legal declaration, and
//! the chosen creatures still controlled by the defending player become blockers
//! once it is paid. Paying that tax with a chosen blocker's own mana ability —
//! tapping it, or sacrificing it — must not void the declaration.

use engine::game::combat::AttackTarget;
use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::parser::oracle_static::parse_static_line;
use engine::types::actions::GameAction;
use engine::types::game_state::{CombatTaxContext, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::mana::ManaColor;
use engine::types::phase::Phase;
use engine::types::zones::Zone;

const LLANOWAR_ELVES_ORACLE: &str = "{T}: Add {G}.";
const BLOOD_PET_ORACLE: &str = "Sacrifice this creature: Add {B}.";

/// Archangel of Tithes' block-tax static on a ground creature shell, so a
/// creature without reach can legally block it. Archangel's own flying is not
/// under test; the per-blocker `{1}` tax is.
fn add_block_tax_attacker(scenario: &mut GameScenario) -> ObjectId {
    let block_tax = parse_static_line(
        "As long as this creature is attacking, creatures can't block unless their controller pays {1} for each of those creatures.",
    )
    .expect("Archangel of Tithes' block-tax static should parse");
    let mut builder = scenario.add_creature(P0, "Taxing Raider", 3, 3);
    builder.with_static_definition(block_tax);
    builder.id()
}

/// Move P0's attack into P1's declare-blockers step.
fn attack_and_reach_declare_blockers(runner: &mut GameRunner, attacker: ObjectId) {
    runner.pass_both_players();
    runner
        .act(GameAction::DeclareAttackers {
            attacks: vec![(attacker, AttackTarget::Player(P1))],
            bands: vec![],
        })
        .expect("the untaxed attack must commit");
    runner.pass_both_players();
    assert!(
        matches!(
            runner.state().waiting_for,
            WaitingFor::DeclareBlockers { player: P1, .. }
        ),
        "P1 must be declaring blockers, got {:?}",
        runner.state().waiting_for
    );
}

fn declare_taxed_blocks(runner: &mut GameRunner, assignments: Vec<(ObjectId, ObjectId)>) {
    let blockers = assignments.len() as u32;
    runner
        .act(GameAction::DeclareBlockers { assignments })
        .expect("a legal taxed block must open CombatTaxPayment");
    match &runner.state().waiting_for {
        WaitingFor::CombatTaxPayment {
            player,
            context,
            total_cost,
            ..
        } => {
            assert_eq!(*player, P1, "the defending player owes the block tax");
            assert!(matches!(context, CombatTaxContext::Blocking));
            assert_eq!(total_cost.mana_value(), blockers, "{{1}} per blocker");
        }
        other => panic!("expected CombatTaxPayment, got {other:?}"),
    }
}

fn blocks(runner: &GameRunner, blocker: ObjectId, attacker: ObjectId) -> bool {
    runner.state().combat.as_ref().is_some_and(|combat| {
        combat
            .blocker_to_attacker
            .get(&blocker)
            .is_some_and(|attackers| attackers.contains(&attacker))
    })
}

fn attacker_is_blocked(runner: &GameRunner, attacker: ObjectId) -> bool {
    runner.state().combat.as_ref().is_some_and(|combat| {
        combat
            .attackers
            .iter()
            .any(|info| info.object_id == attacker && info.blocked)
    })
}

/// CR 509.1a + CR 509.1d-g: an untapped mana creature is a legal blocker when
/// declared. The defending player's only mana is that creature, so paying the
/// locked-in `{1}` taps it during CR 509.1e. It still becomes a blocking
/// creature: CR 509.1g asks only that it is still controlled by the defender.
#[test]
fn blocker_tapped_for_its_own_block_tax_still_blocks() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let attacker = add_block_tax_attacker(&mut scenario);
    let elves = scenario
        .add_creature_from_oracle(P1, "Llanowar Elves", 1, 1, LLANOWAR_ELVES_ORACLE)
        .id();
    let mut runner = scenario.build();

    attack_and_reach_declare_blockers(&mut runner, attacker);
    declare_taxed_blocks(&mut runner, vec![(elves, attacker)]);
    assert!(
        !runner.state().objects[&elves].tapped,
        "the Elves are untapped when declared"
    );

    runner
        .act(GameAction::PayCombatTax { accept: true })
        .expect("CR 509.1g: tapping a chosen blocker to pay its tax must not void the block");

    assert!(
        runner.state().objects[&elves].tapped,
        "the Elves paid the {{1}} tax by tapping for mana"
    );
    assert!(
        blocks(&runner, elves, attacker),
        "the tapped Elves still block the raider"
    );
    assert!(attacker_is_blocked(&runner, attacker));
    assert!(
        matches!(
            runner.state().waiting_for,
            WaitingFor::Priority { player: P0 }
        ),
        "combat proceeds with priority to the active player, got {:?}",
        runner.state().waiting_for
    );

    // CR 510.1c: the tapped blocker still exchanges combat damage.
    runner.pass_both_players();
    let state = runner.state();
    assert_eq!(
        state.objects[&elves].zone,
        Zone::Graveyard,
        "the 1/1 blocker took the raider's damage"
    );
    assert_eq!(
        state.players[P1.0 as usize].life, 20,
        "a blocked attacker deals no damage to the defending player"
    );
}

/// CR 509.1e-g + CR 400.7: the defending player sacrifices one chosen blocker
/// for mana while paying the locked-in `{2}`. That blocker is a new object in
/// the graveyard and is dropped; the other chosen blocker still blocks.
#[test]
fn blocker_sacrificed_for_block_tax_mana_is_dropped_and_the_rest_block() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let attacker = add_block_tax_attacker(&mut scenario);
    let pet = scenario
        .add_creature_from_oracle(P1, "Blood Pet", 1, 1, BLOOD_PET_ORACLE)
        .id();
    let bears = scenario.add_creature(P1, "Grizzly Bears", 2, 2).id();
    let forest = scenario.add_basic_land(P1, ManaColor::Green);
    let mut runner = scenario.build();

    attack_and_reach_declare_blockers(&mut runner, attacker);
    declare_taxed_blocks(&mut runner, vec![(pet, attacker), (bears, attacker)]);

    // CR 509.1e-f: the Forest and the Pet are P1's only mana, so paying the
    // locked-in {2} taps the Forest and sacrifices the chosen Pet.
    runner
        .act(GameAction::PayCombatTax { accept: true })
        .expect("CR 509.1g: a blocker sacrificed for the tax's mana must not void the block");

    assert!(runner.state().objects[&forest].tapped);
    assert_eq!(
        runner.state().objects[&pet].zone,
        Zone::Graveyard,
        "the Pet was sacrificed for {{B}}"
    );
    assert!(
        !blocks(&runner, pet, attacker),
        "CR 400.7: the sacrificed Pet is a new object and does not block"
    );
    assert!(
        blocks(&runner, bears, attacker),
        "the surviving Bears still block the raider"
    );
    assert!(attacker_is_blocked(&runner, attacker));
    assert_eq!(
        runner.state().players[P1.0 as usize].mana_pool.total(),
        0,
        "the full locked-in {{2}} was paid"
    );
    assert!(matches!(
        runner.state().waiting_for,
        WaitingFor::Priority { player: P0 }
    ));
}

/// CR 509.1a: a creature that is already tapped when declared can't block, so
/// the declaration fails before any tax is quoted. The same creature untapped
/// opens the tax prompt.
#[test]
fn tapped_creature_declared_as_blocker_fails_before_the_tax_quote() {
    let setup = || {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        let attacker = add_block_tax_attacker(&mut scenario);
        let elves = scenario
            .add_creature_from_oracle(P1, "Llanowar Elves", 1, 1, LLANOWAR_ELVES_ORACLE)
            .id();
        let mut runner = scenario.build();
        attack_and_reach_declare_blockers(&mut runner, attacker);
        (runner, attacker, elves)
    };

    let (mut untapped, attacker, elves) = setup();
    declare_taxed_blocks(&mut untapped, vec![(elves, attacker)]);

    let (mut tapped, attacker, elves) = setup();
    tapped.state_mut().objects.get_mut(&elves).unwrap().tapped = true;
    let result = tapped.act(GameAction::DeclareBlockers {
        assignments: vec![(elves, attacker)],
    });
    assert!(
        result.is_err(),
        "CR 509.1a: a tapped creature can't be declared as a blocker"
    );
    assert!(
        matches!(
            tapped.state().waiting_for,
            WaitingFor::DeclareBlockers { player: P1, .. }
        ),
        "no tax is quoted for an illegal declaration, got {:?}",
        tapped.state().waiting_for
    );
    assert!(!blocks(&tapped, elves, attacker));
}
