//! CR 509.1d-g: a blocking tax is quoted for an already-legal declaration, and
//! the chosen creatures still controlled by the defending player become blockers
//! once it is paid. Paying that tax with a chosen blocker's own mana ability —
//! tapping it, or sacrificing it — must not void the declaration.

use engine::game::combat::AttackTarget;
use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::parser::oracle_static::parse_static_line;
use engine::types::actions::GameAction;
use engine::types::card_type::CoreType;
use engine::types::game_state::{CombatTaxContext, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaColor, ManaCost, ManaCostShard};
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;

const LLANOWAR_ELVES_ORACLE: &str = "{T}: Add {G}.";
const BLOOD_PET_ORACLE: &str = "Sacrifice this creature: Add {B}.";
const EREBOS_ORACLE: &str = "Indestructible\nAs long as your devotion to black is less than five, \
Erebos isn't a creature. (Each {B} in the mana costs of permanents you control counts toward \
your devotion to black.)\nYour opponents can't gain life.\n{1}{B}, Pay 2 life: Draw a card.";
const UNDERWORLD_DREAMS_ORACLE: &str =
    "Whenever an opponent draws a card, this enchantment deals 1 damage to that player.";

fn black_cost(black: usize, generic: u32) -> ManaCost {
    ManaCost::Cost {
        shards: vec![ManaCostShard::Black; black],
        generic,
    }
}

fn add_blood_pet(scenario: &mut GameScenario) -> ObjectId {
    let mut pet = scenario.add_creature_from_oracle(P1, "Blood Pet", 1, 1, BLOOD_PET_ORACLE);
    pet.with_mana_cost(black_cost(1, 0));
    pet.id()
}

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

fn is_creature(runner: &GameRunner, object: ObjectId) -> bool {
    runner.state().objects[&object]
        .card_types
        .core_types
        .contains(&CoreType::Creature)
}

/// CR 509.1g + CR 506.3: only a creature can block. P1's black devotion is
/// exactly five — Erebos {3}{B}, Underworld Dreams {B}{B}{B}, Blood Pet {B} —
/// so Erebos is a creature when it and the Pet are declared against the raider.
/// Paying the locked-in `{2}` taps the Forest and sacrifices the Pet, dropping
/// devotion to four: Erebos stops being a creature during CR 509.1e and never
/// becomes a blocking creature. With no chosen blocker left, the raider is
/// unblocked (CR 509.1h) and deals its damage to P1.
#[test]
fn blocker_that_stops_being_a_creature_while_paying_block_tax_does_not_block() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let attacker = add_block_tax_attacker(&mut scenario);
    let erebos = {
        let mut card =
            scenario.add_creature_from_oracle(P1, "Erebos, God of the Dead", 5, 7, EREBOS_ORACLE);
        card.as_enchantment()
            .as_creature()
            .as_legendary()
            .with_subtypes(vec!["God"])
            .with_mana_cost(black_cost(1, 3));
        card.id()
    };
    scenario
        .add_enchantment_from_oracle(P1, "Underworld Dreams", UNDERWORLD_DREAMS_ORACLE)
        .with_mana_cost(black_cost(3, 0));
    let pet = add_blood_pet(&mut scenario);
    let forest = scenario.add_basic_land(P1, ManaColor::Green);
    let mut runner = scenario.build();

    attack_and_reach_declare_blockers(&mut runner, attacker);
    assert!(
        is_creature(&runner, erebos),
        "five black devotion makes Erebos a creature when declared"
    );
    declare_taxed_blocks(&mut runner, vec![(erebos, attacker), (pet, attacker)]);

    runner
        .act(GameAction::PayCombatTax { accept: true })
        .expect("paying the block tax commits the surviving declaration");

    assert!(runner.state().objects[&forest].tapped);
    assert_eq!(
        runner.state().objects[&pet].zone,
        Zone::Graveyard,
        "the Pet was sacrificed for {{B}}"
    );
    assert!(
        !is_creature(&runner, erebos),
        "four black devotion: Erebos is a noncreature enchantment"
    );
    assert_eq!(runner.state().objects[&erebos].zone, Zone::Battlefield);
    assert!(
        !blocks(&runner, erebos, attacker),
        "CR 506.3: the noncreature Erebos does not become a blocking creature"
    );
    assert!(!blocks(&runner, pet, attacker));
    assert!(
        !attacker_is_blocked(&runner, attacker),
        "CR 509.1h: no chosen blocker survived, so the raider is unblocked"
    );
    assert!(matches!(
        runner.state().waiting_for,
        WaitingFor::Priority { player: P0 }
    ));

    // CR 510.1b: the unblocked raider deals its damage to the defending player.
    runner.pass_both_players();
    assert_eq!(runner.life(P1), 17);
}

/// CR 509.1e-h + CR 509.3c: Blood Pet is the only chosen blocker and P1's only
/// mana, so paying the locked-in `{1}` sacrifices it. It never becomes a
/// blocking creature, so no creature was declared as a blocker for the raider:
/// the raider is unblocked and its damage reaches P1.
#[test]
fn sole_blocker_sacrificed_to_pay_its_own_block_tax_leaves_attacker_unblocked() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let attacker = add_block_tax_attacker(&mut scenario);
    let pet = add_blood_pet(&mut scenario);
    let mut runner = scenario.build();

    attack_and_reach_declare_blockers(&mut runner, attacker);
    declare_taxed_blocks(&mut runner, vec![(pet, attacker)]);

    runner
        .act(GameAction::PayCombatTax { accept: true })
        .expect("sacrificing the sole blocker for its tax must not error");

    assert_eq!(
        runner.state().objects[&pet].zone,
        Zone::Graveyard,
        "the Pet was sacrificed for {{B}}"
    );
    assert!(!blocks(&runner, pet, attacker));
    assert!(
        !attacker_is_blocked(&runner, attacker),
        "CR 509.1h: no creature was declared as a blocker, so the raider is unblocked"
    );
    assert!(matches!(
        runner.state().waiting_for,
        WaitingFor::Priority { player: P0 }
    ));

    runner.pass_both_players();
    assert_eq!(
        runner.life(P1),
        17,
        "CR 510.1b: the unblocked raider deals its 3 damage to P1"
    );
}

/// CR 802.4 + CR 800.4a: a defending player who leaves while asked for a block tax
/// takes only that block along. The next defending player still declares blockers.
#[test]
fn leaving_at_a_block_tax_leaves_the_next_defender_its_blocks() {
    let p2 = PlayerId(2);
    let mut scenario = GameScenario::new_n_player(3, 42);
    scenario.at_phase(Phase::PreCombatMain);
    let taxing = add_block_tax_attacker(&mut scenario);
    let bear = scenario.add_creature(P0, "Bear", 2, 2).id();
    let [guard, other_guard] =
        [P1, p2].map(|player| scenario.add_creature(player, "Guard", 1, 4).id());
    scenario.add_basic_land(p2, ManaColor::White);
    let mut runner = scenario.build();

    runner.advance_to_combat();
    runner
        .act(GameAction::DeclareAttackers {
            attacks: vec![
                (bear, AttackTarget::Player(P1)),
                (taxing, AttackTarget::Player(p2)),
            ],
            bands: vec![],
        })
        .expect("P0 may attack both opponents");
    while matches!(runner.state().waiting_for, WaitingFor::Priority { .. }) {
        runner
            .act(GameAction::PassPriority)
            .expect("the priority holder may pass");
    }
    declare_taxed_blocks(&mut runner, vec![(guard, bear)]);
    runner
        .act(GameAction::Concede { player_id: P1 })
        .expect("a player may concede at any time");

    assert!(
        matches!(
            runner.state().waiting_for,
            WaitingFor::DeclareBlockers { player, .. } if player == p2
        ),
        "P2 declares blockers next, got {:?}",
        runner.state().waiting_for
    );
    runner
        .act(GameAction::DeclareBlockers {
            assignments: vec![(other_guard, taxing)],
        })
        .expect("a legal taxed block");
    runner
        .act(GameAction::PayCombatTax { accept: true })
        .expect("the Plains pays the {1}");
    assert!(blocks(&runner, other_guard, taxing));
}

/// CR 802.4 + CR 509.2a + CR 800.4a: when the last defending player leaves at the block
/// tax, the declaration is over and combat goes on without it.
#[test]
fn the_last_defender_leaving_at_a_block_tax_ends_the_declaration() {
    let mut scenario = GameScenario::new_n_player(3, 42);
    scenario.at_phase(Phase::PreCombatMain);
    let taxing = add_block_tax_attacker(&mut scenario);
    let guard = scenario.add_creature(P1, "Guard", 1, 4).id();
    let mut runner = scenario.build();

    runner.advance_to_combat();
    runner
        .act(GameAction::DeclareAttackers {
            attacks: vec![(taxing, AttackTarget::Player(P1))],
            bands: vec![],
        })
        .expect("a legal attack");
    while matches!(runner.state().waiting_for, WaitingFor::Priority { .. }) {
        runner
            .act(GameAction::PassPriority)
            .expect("the priority holder may pass");
    }
    declare_taxed_blocks(&mut runner, vec![(guard, taxing)]);
    runner
        .act(GameAction::Concede { player_id: P1 })
        .expect("a player may concede at any time");

    assert!(
        matches!(
            runner.state().waiting_for,
            WaitingFor::Priority { player: P0 }
        ),
        "the active player gets priority, got {:?}",
        runner.state().waiting_for
    );
    assert_eq!(runner.state().phase, Phase::DeclareBlockers);
    for _ in 0..20 {
        if runner.state().phase == Phase::PostCombatMain {
            break;
        }
        runner
            .act(GameAction::PassPriority)
            .expect("combat goes on for the players left");
    }
    assert_eq!(runner.state().phase, Phase::PostCombatMain);
}
