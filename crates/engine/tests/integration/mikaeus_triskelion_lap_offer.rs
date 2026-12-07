//! CR 732.2a: Mikaeus, the Unhallowed ("Other non-Human creatures you control get +1/+1 and have
//! undying.") with Triskelion ("This creature enters with three +1/+1 counters on it. / Remove a
//! +1/+1 counter from this creature: It deals 1 damage to any target.").
//!
//! A lap spends every counter: Triskelion shoots the opponent until it holds as many counters as
//! the damage it still needs to die, then shoots itself. With no +1/+1 counters left it dies
//! (CR 704.5g), undying returns it (CR 702.93a) as a new object (CR 400.7) with a +1/+1 counter,
//! and it enters with three more (CR 122.6 + CR 614.1c: four in all). Every lap after the first
//! ends where the one before it began except for the opponent's life, so the engine should offer
//! the loop as lethal.
//!
//! Driven through the reducer by hand, as `analysis::corpus`'s drivers drive their rows. The
//! offer test is ignored: it records an engine gap found while planning the AI's long-lap search
//! (`analysis::corpus` keeps this row `Deferred(ObjectReentry)`). Triskelion returns with its four
//! counters, but the engine offers only "shoot the opponent again" repeats, never the lap.

use super::support::shared_card_db;
use engine::analysis::loop_check::LoopCertificate;
use engine::analysis::WinKind;
use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::game::scenario_db::GameScenarioDbExt;
use engine::types::ability::{Effect, TargetRef};
use engine::types::actions::GameAction;
use engine::types::counter::CounterType;
use engine::types::game_state::{CastPaymentMode, LoopDetectionMode, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::phase::Phase;
use engine::types::zones::Zone;

/// Opponent's life: Commander's starting total.
const OPPONENT_LIFE: i32 = 40;

/// Activations the drive makes before it gives up on an offer.
const MAX_SHOTS: usize = 24;

fn board() -> (GameRunner, ObjectId) {
    let db = shared_card_db().expect("the integration card fixture");
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_life(P1, OPPONENT_LIFE);
    scenario.add_real_card(P0, "Mikaeus, the Unhallowed", Zone::Battlefield, db);
    let triskelion = scenario.add_real_card(P0, "Triskelion", Zone::Battlefield, db);
    for _ in 0..8 {
        scenario.add_real_card(P0, "Swamp", Zone::Library, db);
        scenario.add_real_card(P1, "Swamp", Zone::Library, db);
    }
    let mut runner = scenario.build();
    let state = runner.state_mut();
    state.loop_detection = LoopDetectionMode::Interactive;
    // CR 122.6: Triskelion enters with three +1/+1 counters; the scenario put it straight onto
    // the battlefield, so give it the counters it would have entered with.
    state
        .objects
        .get_mut(&triskelion)
        .expect("Triskelion")
        .counters
        .insert(CounterType::Plus1Plus1, 3);
    state.layers_dirty.mark_full();
    (runner, triskelion)
}

fn offer(runner: &GameRunner) -> Option<LoopCertificate> {
    match &runner.state().waiting_for {
        WaitingFor::LoopShortcut { certificate, .. } => Some(certificate.clone()),
        _ => None,
    }
}

/// CR 117.4: pass until the stack is empty or the engine offers a loop that ends the game. An
/// offer only to repeat the last shot (CR 732.2a: suggesting a shortcut is optional) is declined,
/// and recorded in `declined`.
fn settle(runner: &mut GameRunner, declined: &mut Vec<LoopCertificate>) -> Option<LoopCertificate> {
    for _ in 0..32 {
        if let Some(certificate) = offer(runner) {
            if certificate.win_kind.is_some() {
                return Some(certificate);
            }
            declined.push(certificate);
            runner
                .act(GameAction::DeclineShortcut)
                .expect("decline the repeat");
            continue;
        }
        if runner.state().stack.is_empty()
            && matches!(runner.state().waiting_for, WaitingFor::Priority { .. })
        {
            return None;
        }
        runner.act(GameAction::PassPriority).expect("pass");
    }
    None
}

/// Activate Triskelion's ability at `target`.
fn shoot(runner: &mut GameRunner, triskelion: ObjectId, target: TargetRef) {
    let ability_index = runner.state().objects[&triskelion]
        .abilities
        .iter()
        .position(|ability| matches!(&*ability.effect, Effect::DealDamage { .. }))
        .expect("Triskelion's damage ability");
    runner
        .act(GameAction::ActivateAbility {
            source_id: triskelion,
            ability_index,
            payment_mode: CastPaymentMode::Auto,
        })
        .expect("activate Triskelion");
    if matches!(
        runner.state().waiting_for,
        WaitingFor::TargetSelection { .. }
    ) {
        runner
            .act(GameAction::ChooseTarget {
                target: Some(target),
            })
            .expect("choose a target");
    }
}

/// Shoot until the engine offers a loop that ends the game: the opponent while Triskelion holds more counters
/// than the damage it still needs to die, itself after that.
fn drive(
    runner: &mut GameRunner,
    triskelion: ObjectId,
    declined: &mut Vec<LoopCertificate>,
) -> Option<LoopCertificate> {
    for _ in 0..MAX_SHOTS {
        let object = &runner.state().objects[&triskelion];
        let counters = object
            .counters
            .get(&CounterType::Plus1Plus1)
            .copied()
            .unwrap_or(0);
        if counters == 0 || object.zone != Zone::Battlefield {
            return None;
        }
        // Once every counter is gone its toughness is what the counters leave: CR 613.4c.
        let bare_toughness = object.toughness.unwrap_or(0) - counters as i32;
        let needed = (bare_toughness - object.damage_marked as i32).max(0) as u32;
        let target = if counters > needed {
            TargetRef::Player(P1)
        } else {
            TargetRef::Object(triskelion)
        };
        shoot(runner, triskelion, target);
        if let Some(certificate) = settle(runner, declined) {
            return Some(certificate);
        }
    }
    None
}

/// CR 122.6 + CR 614.1c + CR 702.93a: undying returns Triskelion with a +1/+1 counter, and it
/// enters with three more.
#[test]
fn undying_returns_triskelion_with_four_counters() {
    let (mut runner, triskelion) = board();
    let mut declined = Vec::new();
    // The first lap: one shot at the opponent, two at itself.
    for target in [
        TargetRef::Player(P1),
        TargetRef::Object(triskelion),
        TargetRef::Object(triskelion),
    ] {
        shoot(&mut runner, triskelion, target);
        assert!(settle(&mut runner, &mut declined).is_none());
    }
    let object = &runner.state().objects[&triskelion];
    assert_eq!(object.zone, Zone::Battlefield, "undying returned it");
    assert_eq!(object.damage_marked, 0, "reach: it died and returned");
    assert_eq!(
        object.counters.get(&CounterType::Plus1Plus1).copied(),
        Some(4)
    );
}

/// CR 732.2a + CR 702.93a + CR 704.5g: once a lap repeats, the engine offers the loop, and the
/// offer is lethal to the opponent.
#[test]
#[ignore = "engine gap (ObjectReentry): the lap is never offered, only single-shot repeats"]
fn mikaeus_triskelion_lap_is_offered_as_lethal() {
    let (mut runner, triskelion) = board();
    let mut declined = Vec::new();
    let certificate = drive(&mut runner, triskelion, &mut declined)
        .unwrap_or_else(|| {
            let state = runner.state();
            let object = &state.objects[&triskelion];
            panic!(
                "no lethal offer: P1 at {}, Triskelion {:?} with {:?}, {} damage; {} repeats declined, the last {:?}",
                state.players[1].life,
                object.zone,
                object.counters,
                object.damage_marked,
                declined.len(),
                declined.last().map(|offer| &offer.per_cycle),
            )
        });
    assert_eq!(
        certificate.win_kind,
        Some(WinKind::LethalDamage),
        "offer: {certificate:?}"
    );
}
