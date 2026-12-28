//! CR 805.10a + CR 805.10d: where teams share their turns, every player of the
//! defending team is a defending player and the team makes one combined block:
//! "Creatures controlled by the defending players can block creatures attacking
//! any player on the defending team". The engine takes the block one teammate at
//! a time, so both may put creatures in front of the same attacker.

use engine::game::combat::{get_valid_block_targets_for_player, AttackTarget};
use engine::game::scenario::{GameRunner, GameScenario};
use engine::types::actions::GameAction;
use engine::types::format::FormatConfig;
use engine::types::game_state::WaitingFor;
use engine::types::identifiers::ObjectId;
use engine::types::keywords::Keyword;
use engine::types::mana::ManaColor;
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;

const AFFLICT_1: &str =
    "Afflict 1 (Whenever this creature becomes blocked, defending player loses 1 life.)";
const FRENZY_1: &str =
    "Frenzy 1 (Whenever this creature attacks and isn't blocked, it gets +1/+0 until end of turn.)";
/// Seifer, Balamb Rival's second ability.
const SEIFER_BLOCKED_BY_TWO: &str = "Whenever a creature attacking one of your opponents becomes \
blocked by two or more creatures, that attacking creature gains deathtouch until end of turn.";

const ATTACKER: PlayerId = PlayerId(0);
/// The player attacked in every game here, and their teammate.
const ATTACKED: PlayerId = PlayerId(2);
const TEAMMATE: PlayerId = PlayerId(3);

fn two_headed_giant() -> GameScenario {
    let mut scenario = GameScenario::new_with_format(FormatConfig::two_headed_giant(), 4, 42);
    scenario.at_phase(Phase::PreCombatMain);
    scenario
}

/// Every player passes until `phase` is over or somebody owes another decision.
fn pass_priority_through(runner: &mut GameRunner, phase: Phase) {
    for _ in 0..8 {
        if runner.state().phase != phase
            || !matches!(runner.state().waiting_for, WaitingFor::Priority { .. })
        {
            return;
        }
        runner
            .act(GameAction::PassPriority)
            .expect("the priority holder may pass");
    }
    panic!("{phase:?} never ended");
}

/// P0 attacks `ATTACKED` with `attacker`, up to the defending team's blocks.
fn attack(runner: &mut GameRunner, attacker: ObjectId) {
    runner.advance_to_combat();
    runner
        .act(GameAction::DeclareAttackers {
            attacks: vec![(attacker, AttackTarget::Player(ATTACKED))],
            bands: vec![],
        })
        .expect("the attack is legal");
    pass_priority_through(runner, Phase::DeclareAttackers);
}

/// The attackers each creature of the player who owes a block may block.
fn offered_to(runner: &GameRunner, player: PlayerId) -> Vec<(ObjectId, Vec<ObjectId>)> {
    let WaitingFor::DeclareBlockers {
        player: declaring,
        valid_block_targets,
        ..
    } = &runner.state().waiting_for
    else {
        panic!(
            "{player:?} declares blockers, got {:?}",
            runner.state().waiting_for
        );
    };
    assert_eq!(*declaring, player);
    valid_block_targets
        .iter()
        .map(|(blocker, attackers)| (*blocker, attackers.clone()))
        .collect()
}

/// A 4/4 attacks one player of the team. Both are asked for blocks, and a 2/2 of
/// each deals it damage: it dies, and the team, whose block it was, loses no life.
#[test]
fn both_teammates_creatures_block_one_attacker() {
    let mut scenario = two_headed_giant();
    let attacker = scenario.add_creature(ATTACKER, "Raider", 4, 4).id();
    let guards = [ATTACKED, TEAMMATE].map(|player| {
        let guard = scenario.add_creature(player, "Household Guard", 2, 2).id();
        (player, guard)
    });
    let mut runner = scenario.build();
    let life_before = runner.life(ATTACKED);

    attack(&mut runner, attacker);
    for (player, guard) in guards {
        assert_eq!(offered_to(&runner, player), [(guard, vec![attacker])]);
        runner
            .act(GameAction::DeclareBlockers {
                assignments: vec![(guard, attacker)],
            })
            .expect("CR 805.10d: either teammate may block an attack on the team");
    }

    let combat = runner.state().combat.as_ref().expect("combat goes on");
    assert_eq!(
        combat.blocker_assignments[&attacker],
        guards.map(|(_, guard)| guard),
        "both guards block the raider"
    );

    pass_priority_through(&mut runner, Phase::DeclareBlockers);
    // CR 510.1c: the raider's damage is divided among both blockers.
    assert!(
        matches!(
            runner.state().waiting_for,
            WaitingFor::AssignCombatDamage { .. }
        ),
        "got {:?}",
        runner.state().waiting_for
    );
    runner
        .act(GameAction::AssignCombatDamage {
            mode: Default::default(),
            assignments: guards.map(|(_, guard)| (guard, 2)).to_vec(),
            trample_damage: 0,
            controller_damage: 0,
        })
        .expect("two damage to each guard is lethal to both");
    assert_eq!(
        runner.state().objects[&attacker].zone,
        Zone::Graveyard,
        "2 + 2 damage kills the 4/4"
    );
    assert_eq!(runner.life(ATTACKED), life_before);
}

fn block(blocks: &[(ObjectId, ObjectId)]) -> GameAction {
    GameAction::DeclareBlockers {
        assignments: blocks.to_vec(),
    }
}

/// A creature of each player of the defending team, in the order they block.
fn a_guard_each(scenario: &mut GameScenario) -> [ObjectId; 2] {
    [ATTACKED, TEAMMATE].map(|player| scenario.add_creature(player, "Household Guard", 2, 2).id())
}

/// CR 509.3c: "becomes blocked" triggers once, though each teammate declares a
/// blocker of its own.
#[test]
fn becoming_blocked_by_both_teammates_triggers_once() {
    let mut scenario = two_headed_giant();
    let khenra = scenario
        .add_creature(ATTACKER, "Khenra Eternal", 2, 2)
        .from_oracle_text_with_keywords(&["afflict"], AFFLICT_1)
        .id();
    let guards = a_guard_each(&mut scenario);
    let mut runner = scenario.build();
    let life_before = runner.life(ATTACKED);

    attack(&mut runner, khenra);
    for guard in guards {
        runner
            .act(block(&[(guard, khenra)]))
            .expect("a legal block");
    }
    assert_eq!(runner.state().stack.len(), 1, "one afflict trigger");
    runner.advance_until_stack_empty();
    assert_eq!(runner.life(ATTACKED), life_before - 1);
}

/// CR 702.68a: "attacks and isn't blocked" is asked once, when the whole team has
/// declared, not once for each teammate.
#[test]
fn an_attacker_the_team_leaves_unblocked_triggers_once() {
    let mut scenario = two_headed_giant();
    let sliver = scenario
        .add_creature(ATTACKER, "Raider", 1, 1)
        .from_oracle_text_with_keywords(&["frenzy"], FRENZY_1)
        .id();
    a_guard_each(&mut scenario);
    let mut runner = scenario.build();

    attack(&mut runner, sliver);
    for _ in [ATTACKED, TEAMMATE] {
        runner.act(block(&[])).expect("nobody has to block");
    }
    assert_eq!(runner.state().stack.len(), 1, "one frenzy trigger");
    runner.advance_until_stack_empty();
    assert_eq!(runner.state().objects[&sliver].power, Some(2));
}

/// CR 509.3e: "becomes blocked by two or more creatures" counts the team's
/// blockers together, one from each teammate here.
#[test]
fn a_count_of_blockers_adds_both_teammates() {
    let mut scenario = two_headed_giant();
    let raider = scenario.add_creature(ATTACKER, "Raider", 4, 4).id();
    scenario.add_creature_from_oracle(
        ATTACKER,
        "Seifer, Balamb Rival",
        4,
        3,
        SEIFER_BLOCKED_BY_TWO,
    );
    let guards = a_guard_each(&mut scenario);
    let mut runner = scenario.build();

    attack(&mut runner, raider);
    for guard in guards {
        runner
            .act(block(&[(guard, raider)]))
            .expect("a legal block");
    }
    assert_eq!(runner.state().stack.len(), 1, "one trigger for the raider");
    runner.advance_until_stack_empty();
    assert!(runner.state().objects[&raider].has_keyword(&Keyword::Deathtouch));
}

/// CR 702.111b + CR 805.10d: two of one player's creatures block an attacker with
/// menace, so one more from the teammate makes a legal block of three.
#[test]
fn a_teammate_may_add_one_blocker_to_a_menace_block() {
    let mut scenario = two_headed_giant();
    let brute = scenario
        .add_creature(ATTACKER, "Boggart Brute", 3, 2)
        .menace()
        .id();
    let first = [(); 2].map(|()| {
        scenario
            .add_creature(ATTACKED, "Household Guard", 2, 2)
            .id()
    });
    let third = scenario
        .add_creature(TEAMMATE, "Household Guard", 2, 2)
        .id();
    let mut runner = scenario.build();

    attack(&mut runner, brute);
    assert!(
        runner.act(block(&[(first[0], brute)])).is_err(),
        "one creature alone may not block it"
    );
    runner
        .act(block(&first.map(|guard| (guard, brute))))
        .expect("two may");
    let WaitingFor::DeclareBlockers {
        player: TEAMMATE,
        block_requirements,
        ..
    } = &runner.state().waiting_for
    else {
        panic!(
            "the teammate blocks next, got {:?}",
            runner.state().waiting_for
        );
    };
    assert!(
        !block_requirements.contains_key(&brute),
        "the requirement is already met"
    );
    runner
        .act(block(&[(third, brute)]))
        .expect("a third creature may join them");
}

/// CR 506.5: Mogg Flunkies ("This creature can't attack or block alone.") doesn't
/// block alone when its controller's teammate has a blocker too.
#[test]
fn a_teammates_blocker_is_company_for_one_that_cannot_block_alone() {
    for company in [false, true] {
        let mut scenario = two_headed_giant();
        let raider = scenario.add_creature(ATTACKER, "Raider", 4, 4).id();
        let guard = scenario
            .add_creature(ATTACKED, "Household Guard", 2, 2)
            .id();
        let flunkies = scenario
            .add_creature_from_oracle(
                TEAMMATE,
                "Mogg Flunkies",
                3,
                3,
                "This creature can't attack or block alone.",
            )
            .id();
        let mut runner = scenario.build();

        attack(&mut runner, raider);
        let first: &[_] = if company { &[(guard, raider)] } else { &[] };
        runner.act(block(first)).expect("a legal block");
        assert_eq!(
            runner.act(block(&[(flunkies, raider)])).is_ok(),
            company,
            "a teammate's creature blocks: {company}"
        );
    }
}

/// CR 805.10d: the combined block "must be legal as a whole", so a teammate's
/// blocker counts toward "can't be blocked by more than one creature".
#[test]
fn a_limit_on_blockers_counts_the_whole_team() {
    let mut scenario = two_headed_giant();
    let tiger = scenario
        .add_creature_from_oracle(
            ATTACKER,
            "Stalking Tiger",
            3,
            3,
            "This creature can't be blocked by more than one creature.",
        )
        .id();
    let guards = [ATTACKED, TEAMMATE]
        .map(|player| scenario.add_creature(player, "Household Guard", 2, 2).id());
    let mut runner = scenario.build();

    attack(&mut runner, tiger);
    let block_with = |guard: ObjectId| GameAction::DeclareBlockers {
        assignments: vec![(guard, tiger)],
    };
    runner
        .act(block_with(guards[0]))
        .expect("one creature may block the tiger");
    assert!(
        runner.act(block_with(guards[1])).is_err(),
        "a second creature may not, whoever controls it"
    );
    runner
        .act(GameAction::DeclareBlockers {
            assignments: vec![],
        })
        .expect("the teammate may stay out of it");
    assert_eq!(
        runner.state().combat.as_ref().unwrap().blocker_assignments[&tiger],
        [guards[0]]
    );
}

/// CR 702.14c + CR 805.10e: islandwalk asks whether the player being attacked
/// controls an Island, not the teammate whose creature would block.
#[test]
fn landwalk_reads_the_attacked_players_lands() {
    for (island_of, teammate_may_block) in [(ATTACKED, false), (TEAMMATE, true)] {
        let mut scenario = two_headed_giant();
        let attacker = scenario
            .add_creature(ATTACKER, "Merfolk Raider", 2, 2)
            .with_keyword(Keyword::Landwalk("Island".to_string()))
            .id();
        scenario.add_basic_land(island_of, ManaColor::Blue);
        let guard = scenario
            .add_creature(TEAMMATE, "Household Guard", 2, 2)
            .id();
        let mut runner = scenario.build();

        attack(&mut runner, attacker);
        let offered = get_valid_block_targets_for_player(runner.state(), TEAMMATE);
        assert_eq!(
            offered.get(&guard).is_some_and(|may| may == &[attacker]),
            teammate_may_block,
            "Island under {island_of:?}"
        );
    }
}

/// Three players, each for themselves: P0 attacks both others and each blocks its own
/// attacker. The declarations are read together, but each trigger keeps to its attacker
/// and that attacker's defending player.
#[test]
fn separate_defenders_blocks_trigger_apart() {
    let (one, other) = (PlayerId(1), PlayerId(2));
    let mut scenario = GameScenario::new_n_player(3, 42);
    scenario.at_phase(Phase::PreCombatMain);
    let mut attacks = Vec::new();
    let mut blocks = Vec::new();
    for defender in [one, other] {
        let eternal = scenario
            .add_creature(ATTACKER, "Khenra Eternal", 2, 2)
            .from_oracle_text_with_keywords(&["afflict"], AFFLICT_1)
            .id();
        let guard = scenario.add_creature(defender, "Guard", 1, 4).id();
        attacks.push((eternal, AttackTarget::Player(defender)));
        blocks.push((guard, eternal));
    }
    let mut runner = scenario.build();
    runner.advance_to_combat();
    runner
        .act(GameAction::DeclareAttackers {
            attacks,
            bands: vec![],
        })
        .expect("P0 may attack both opponents");
    pass_priority_through(&mut runner, Phase::DeclareAttackers);
    let life_before = [one, other].map(|player| runner.life(player));
    for pair in blocks {
        runner.act(block(&[pair])).expect("a legal block");
    }
    if matches!(runner.state().waiting_for, WaitingFor::OrderTriggers { .. }) {
        runner
            .act(GameAction::OrderTriggers { order: vec![0, 1] })
            .expect("either order");
    }
    assert_eq!(runner.state().stack.len(), 2, "one trigger an attacker");
    runner.advance_until_stack_empty();
    assert_eq!(
        [one, other].map(|player| runner.life(player)),
        life_before.map(|life| life - 1)
    );
}
