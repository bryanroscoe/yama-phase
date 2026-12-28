//! CR 508.1f-k: attacking taps the chosen creatures before the cost to attack is
//! totalled and mana is made for it. An attacker therefore can't tap for mana
//! toward its own tax, a declined declaration untaps it again, and a chosen
//! creature that stops being one while the tax is paid never attacks.

use engine::game::combat::{attack_tax_is_affordable, AttackTarget};
use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::game::scenario_db::GameScenarioDbExt;
use engine::types::actions::GameAction;
use engine::types::card_type::CoreType;
use engine::types::events::GameEvent;
use engine::types::game_state::{CombatTaxContext, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::keywords::Keyword;
use engine::types::mana::{ManaColor, ManaCost, ManaCostShard};
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;

use super::support::shared_card_db;

const LLANOWAR_ELVES_ORACLE: &str = "{T}: Add {G}.";
const STEWARD_OF_VALERON_ORACLE: &str = "Vigilance\n{T}: Add {G}.";
const BLOOD_PET_ORACLE: &str = "Sacrifice this creature: Add {B}.";
const UNDERWORLD_DREAMS_ORACLE: &str =
    "Whenever an opponent draws a card, this enchantment deals 1 damage to that player.";
const EREBOS_ORACLE: &str = "Indestructible\nAs long as your devotion to black is less than five, \
Erebos isn't a creature. (Each {B} in the mana costs of permanents you control counts toward \
your devotion to black.)\nYour opponents can't gain life.\n{1}{B}, Pay 2 life: Draw a card.";
/// Its controller taxes each attacker {1}.
const BAIRD_ORACLE: &str = "Vigilance\nCreatures can't attack you or planeswalkers you control \
unless their controller pays {1} for each of those creatures.";

fn black_cost(black: usize, generic: u32) -> ManaCost {
    ManaCost::Cost {
        shards: vec![ManaCostShard::Black; black],
        generic,
    }
}

/// P0's main phase with P1 controlling Baird, Steward of Argive.
fn taxed_table() -> GameScenario {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.add_creature_from_oracle(P1, "Baird, Steward of Argive", 2, 4, BAIRD_ORACLE);
    scenario
}

/// Declare `attackers` against P1 and stop at the tax, {1} for each.
fn declare_taxed_attack(runner: &mut GameRunner, attackers: &[ObjectId]) -> Vec<GameEvent> {
    runner.pass_both_players();
    let result = runner
        .act(GameAction::DeclareAttackers {
            attacks: attackers
                .iter()
                .map(|&id| (id, AttackTarget::Player(P1)))
                .collect(),
            bands: vec![],
        })
        .expect("a legal taxed attack opens CombatTaxPayment");
    match &runner.state().waiting_for {
        WaitingFor::CombatTaxPayment {
            player,
            context,
            total_cost,
            ..
        } => {
            assert_eq!(*player, P0, "the attacking player owes the tax");
            assert!(matches!(context, CombatTaxContext::Attacking));
            assert_eq!(total_cost.mana_value(), attackers.len() as u32);
        }
        other => panic!("expected CombatTaxPayment, got {other:?}"),
    }
    result.events
}

fn attacking(runner: &GameRunner, id: ObjectId) -> bool {
    runner
        .state()
        .combat
        .as_ref()
        .is_some_and(|combat| combat.attackers.iter().any(|info| info.object_id == id))
}

fn tapped(runner: &GameRunner, id: ObjectId) -> bool {
    runner.state().objects[&id].tapped
}

fn times_tapped(events: &[GameEvent], id: ObjectId) -> usize {
    events
        .iter()
        .filter(|event| {
            matches!(event, GameEvent::PermanentTapped { object_id, .. } if *object_id == id)
        })
        .count()
}

/// CR 508.1f + CR 508.1i: the Elves are tapped by attacking, so with no other mana
/// P0 can't pay their {1}, and the attack can only be taken back.
#[test]
fn an_attacker_cannot_tap_for_its_own_attack_tax() {
    let mut scenario = taxed_table();
    let elves = scenario
        .add_creature_from_oracle(P0, "Llanowar Elves", 1, 1, LLANOWAR_ELVES_ORACLE)
        .id();
    let mut runner = scenario.build();

    assert!(
        !attack_tax_is_affordable(runner.state(), &[(elves, AttackTarget::Player(P1))]),
        "the only mana source is the attacker itself"
    );
    declare_taxed_attack(&mut runner, &[elves]);
    assert!(
        tapped(&runner, elves),
        "CR 508.1f: attacking taps the Elves"
    );

    assert!(
        runner
            .act(GameAction::PayCombatTax { accept: true })
            .is_err(),
        "a tapped creature can't make the {{1}}"
    );
    assert!(!attacking(&runner, elves));

    let declined = runner
        .act(GameAction::PayCombatTax { accept: false })
        .expect("P0 may take the attack back");
    assert!(
        matches!(
            runner.state().waiting_for,
            WaitingFor::DeclareAttackers { player: P0, .. }
        ),
        "P0 declares again, got {:?}",
        runner.state().waiting_for
    );
    assert!(
        !tapped(&runner, elves),
        "CR 733.1: the undone attack leaves the Elves untapped"
    );
    assert_eq!(
        times_tapped(&declined.events, elves),
        0,
        "nothing sees an undone tap"
    );
}

/// The same attack with a land for the tax: the Elves attack tapped, the land pays,
/// and their tapping is told once.
#[test]
fn a_taxed_attacker_is_tapped_once_by_attacking() {
    let mut scenario = taxed_table();
    let elves = scenario
        .add_creature_from_oracle(P0, "Llanowar Elves", 1, 1, LLANOWAR_ELVES_ORACLE)
        .id();
    let forest = scenario.add_basic_land(P0, ManaColor::Green);
    let mut runner = scenario.build();

    assert!(attack_tax_is_affordable(
        runner.state(),
        &[(elves, AttackTarget::Player(P1))]
    ));
    let quoted = declare_taxed_attack(&mut runner, &[elves]);
    assert_eq!(times_tapped(&quoted, elves), 0, "the attack may be undone");
    let paid = runner
        .act(GameAction::PayCombatTax { accept: true })
        .expect("the Forest pays the {1}");

    assert!(attacking(&runner, elves));
    assert!(tapped(&runner, elves));
    assert!(tapped(&runner, forest));
    assert_eq!(times_tapped(&paid.events, elves), 1);
}

/// CR 702.20b + CR 508.1k: attacking doesn't tap a creature with vigilance, so the
/// Steward may tap for mana toward its own tax and still attacks.
#[test]
fn a_vigilant_attacker_may_tap_for_its_own_attack_tax() {
    let mut scenario = taxed_table();
    let steward = scenario
        .add_creature_from_oracle(P0, "Steward of Valeron", 2, 2, STEWARD_OF_VALERON_ORACLE)
        .id();
    let mut runner = scenario.build();

    declare_taxed_attack(&mut runner, &[steward]);
    assert!(!tapped(&runner, steward));
    runner
        .act(GameAction::PayCombatTax { accept: true })
        .expect("the untapped Steward makes the {1}");
    assert!(tapped(&runner, steward), "it tapped for mana");
    assert!(attacking(&runner, steward));
}

/// CR 508.1f comes once, before the tax: Jetmir gives P0's creatures vigilance while
/// it controls three, so the Bear is not tapped by attacking. Sacrificing Blood Pet
/// for the {1} takes vigilance away, too late to tap the Bear.
#[test]
fn vigilance_lost_while_the_tax_is_paid_does_not_tap_the_attacker() {
    let db = shared_card_db().expect("committed card fixture required");
    let mut scenario = taxed_table();
    scenario.add_real_card(P0, "Jetmir, Nexus of Revels", Zone::Battlefield, db);
    let bear = scenario.add_creature(P0, "Bear", 2, 2).id();
    let pet = scenario
        .add_creature_from_oracle(P0, "Blood Pet", 1, 1, BLOOD_PET_ORACLE)
        .id();
    let mut runner = scenario.build();
    let vigilant =
        |runner: &GameRunner| runner.state().objects[&bear].has_keyword(&Keyword::Vigilance);

    declare_taxed_attack(&mut runner, &[bear]);
    assert!(vigilant(&runner), "reach: three creatures");
    assert!(!tapped(&runner, bear));
    let paid = runner
        .act(GameAction::PayCombatTax { accept: true })
        .expect("the Pet pays the {1}");

    assert_eq!(runner.state().objects[&pet].zone, Zone::Graveyard);
    assert!(!vigilant(&runner), "reach: two creatures");
    assert!(attacking(&runner, bear));
    assert!(!tapped(&runner, bear));
    assert_eq!(times_tapped(&paid.events, bear), 0);
}

/// A game saved at the tax prompt before attackers were tapped ahead of the tax: its
/// attackers are still untapped, and paying taps them.
#[test]
fn a_tax_prompt_saved_before_attackers_tapped_first_taps_them_when_paid() {
    let mut scenario = taxed_table();
    let bear = scenario.add_creature(P0, "Bear", 2, 2).id();
    scenario.add_basic_land(P0, ManaColor::Green);
    let mut runner = scenario.build();
    declare_taxed_attack(&mut runner, &[bear]);

    let mut saved = serde_json::to_value(&runner.state().waiting_for).expect("a prompt serializes");
    let declaration = saved
        .pointer_mut("/data/pending/data")
        .and_then(|declaration| declaration.as_object_mut())
        .expect("the declaration is saved with the prompt");
    assert!(declaration.remove("tapped").is_some());
    let state = runner.state_mut();
    state.waiting_for = serde_json::from_value(saved).expect("the older prompt loads");
    state.objects.get_mut(&bear).expect("the Bear").tapped = false;

    let paid = runner
        .act(GameAction::PayCombatTax { accept: true })
        .expect("the Forest pays the {1}");
    assert!(attacking(&runner, bear));
    assert!(tapped(&runner, bear));
    assert_eq!(times_tapped(&paid.events, bear), 1);
}

/// CR 508.1k + CR 506.3: P0's devotion to black is exactly five (Erebos {3}{B},
/// Underworld Dreams {B}{B}{B}, Blood Pet {B}), so Erebos is a creature when it is
/// declared. Sacrificing the Pet for the {1} drops it to four during CR 508.1i, and
/// the noncreature Erebos never becomes an attacking creature. It stays tapped.
#[test]
fn an_attacker_that_stops_being_a_creature_while_its_tax_is_paid_does_not_attack() {
    let mut scenario = taxed_table();
    let erebos = {
        let mut card =
            scenario.add_creature_from_oracle(P0, "Erebos, God of the Dead", 5, 7, EREBOS_ORACLE);
        card.as_enchantment()
            .as_creature()
            .as_legendary()
            .with_subtypes(vec!["God"])
            .with_mana_cost(black_cost(1, 3));
        card.id()
    };
    scenario
        .add_enchantment_from_oracle(P0, "Underworld Dreams", UNDERWORLD_DREAMS_ORACLE)
        .with_mana_cost(black_cost(3, 0));
    let pet = {
        let mut pet = scenario.add_creature_from_oracle(P0, "Blood Pet", 1, 1, BLOOD_PET_ORACLE);
        pet.with_mana_cost(black_cost(1, 0));
        pet.id()
    };
    let mut runner = scenario.build();

    let is_creature = |runner: &GameRunner| {
        runner.state().objects[&erebos]
            .card_types
            .core_types
            .contains(&CoreType::Creature)
    };
    declare_taxed_attack(&mut runner, &[erebos]);
    assert!(is_creature(&runner), "devotion five: Erebos is a creature");
    runner
        .act(GameAction::PayCombatTax { accept: true })
        .expect("the Pet pays the {1}");

    assert_eq!(runner.state().objects[&pet].zone, Zone::Graveyard);
    assert!(
        !is_creature(&runner),
        "devotion four: Erebos is no creature"
    );
    assert_eq!(runner.state().objects[&erebos].zone, Zone::Battlefield);
    assert!(tapped(&runner, erebos), "CR 508.1f tapped it");
    assert!(
        !attacking(&runner, erebos),
        "CR 506.3: only a creature can attack"
    );
}

/// A player who leaves while asked for an attack tax takes the unfinished attack
/// along: the next player's attack still triggers its own abilities.
#[test]
fn conceding_at_the_tax_leaves_the_next_attack_its_triggers() {
    let p2 = PlayerId(2);
    let mut scenario = GameScenario::new_n_player(3, 42);
    scenario.at_phase(Phase::PreCombatMain);
    for player in [P0, P1, p2] {
        scenario.with_library_top(player, &["Wastes"; 5]);
    }
    scenario.add_creature_from_oracle(P1, "Baird, Steward of Argive", 2, 4, BAIRD_ORACLE);
    let bear = scenario.add_creature(P0, "Bear", 2, 2).id();
    let herald = scenario
        .add_creature_from_oracle(
            P1,
            "Herald",
            2,
            2,
            "Whenever this creature attacks, you gain 1 life.",
        )
        .id();
    let mut runner = scenario.build();

    runner.advance_to_combat();
    runner
        .act(GameAction::DeclareAttackers {
            attacks: vec![(bear, AttackTarget::Player(P1))],
            bands: vec![],
        })
        .expect("a legal taxed attack opens CombatTaxPayment");
    assert!(matches!(
        runner.state().waiting_for,
        WaitingFor::CombatTaxPayment { .. }
    ));
    runner
        .act(GameAction::Concede { player_id: P0 })
        .expect("a player may concede at any time");

    for _ in 0..60 {
        if matches!(
            runner.state().waiting_for,
            WaitingFor::DeclareAttackers { player: P1, .. }
        ) {
            break;
        }
        runner
            .act(GameAction::PassPriority)
            .expect("nobody has anything to do before P1's attack");
    }
    let life_before = runner.life(P1);
    runner
        .act(GameAction::DeclareAttackers {
            attacks: vec![(herald, AttackTarget::Player(p2))],
            bands: vec![],
        })
        .expect("P2 taxes nothing");
    runner.advance_until_stack_empty();
    assert_eq!(runner.life(P1), life_before + 1, "the Herald triggered");
}
