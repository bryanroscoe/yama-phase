//! CR 702.180a + CR 702.56a + CR 601.2h: a creature the spell holds for one
//! cost can't also pay another. Exterminate! cast with harmonize from the
//! graveyard (as Songcrafter Mage grants it), one Swamp and Dalek Drone as the
//! only untapped creature: harmonize can tap the Dalek to pay the {2}, or
//! replicate can tap it, not both. Replicate is not offered; the cast is, and
//! completes with the Dalek tapped for harmonize.
//!
//! Oracle text verified against Scryfall: Exterminate!, Dalek Drone and
//! Songcrafter Mage.

use engine::ai_support::legal_actions;
use engine::game::casting::can_cast_object_now;
use engine::game::scenario::{GameScenario, P0, P1};
use engine::types::ability::{ContinuousModification, Duration, TargetFilter, TargetRef};
use engine::types::actions::GameAction;
use engine::types::game_state::{CastPaymentMode, CastingVariant, WaitingFor};
use engine::types::keywords::Keyword;
use engine::types::mana::{parse_mtgjson_mana_cost, ManaColor, ManaCost};
use engine::types::phase::Phase;
use engine::types::zones::Zone;

const EXTERMINATE: &str = "Replicate\u{2014}Tap an untapped Dalek you control. (When you cast this spell, copy it for each time you paid its replicate cost. You may choose new targets for the copies.)\nDestroy target creature. Its controller loses 3 life.";
const DALEK_DRONE: &str = "Flying, menace\nExterminate! \u{2014} When this creature enters, destroy target creature an opponent controls. That player loses 3 life.";

#[test]
fn harmonize_and_replicate_cant_both_tap_the_only_dalek() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let mut builder = scenario.add_spell_to_graveyard(P0, "Exterminate!", false);
    builder.from_oracle_text(EXTERMINATE);
    builder.with_mana_cost(parse_mtgjson_mana_cost("{2}{B}"));
    let spell = builder.id();
    let mage = scenario.add_creature(P0, "Songcrafter Mage", 3, 3).id();
    let dalek = scenario
        .add_creature_from_oracle(P0, "Dalek Drone", 3, 3, DALEK_DRONE)
        .as_artifact_creature()
        .with_subtypes(vec!["Dalek"])
        .with_mana_cost(parse_mtgjson_mana_cost("{3}{B}{B}"))
        .id();
    let swamp = scenario.add_basic_land(P0, ManaColor::Black);
    let bears = scenario.add_creature(P1, "Grizzly Bears", 2, 2).id();
    let mut runner = scenario.build();
    {
        let state = runner.state_mut();
        state.all_creature_types = ["Dalek", "Human", "Bard", "Bear"]
            .into_iter()
            .map(str::to_string)
            .collect();
        state.objects.get_mut(&mage).expect("the Mage").tapped = true;
        // CR 702.180a: harmonize granted at the card's mana cost.
        state.add_transient_continuous_effect(
            mage,
            P0,
            Duration::UntilEndOfTurn,
            TargetFilter::SpecificObject { id: spell },
            vec![ContinuousModification::AddKeyword {
                keyword: Keyword::Harmonize(ManaCost::SelfManaCost),
            }],
            None,
        );
        state.layers_dirty.mark_full();
    }
    assert!(
        can_cast_object_now(runner.state(), P0, spell),
        "the harmonize cast is castable"
    );
    let card_id = runner.state().objects[&spell].card_id;
    runner
        .act(GameAction::CastSpell {
            object_id: spell,
            card_id,
            targets: vec![],
            payment_mode: CastPaymentMode::Auto,
        })
        .expect("the cast starts");

    let mut replicate_offered = None;
    let mut harmonize_offer = None;
    for _ in 0..20 {
        let action = match runner.state().waiting_for.clone() {
            WaitingFor::CastingVariantChoice { options, .. } => GameAction::ChooseCastingVariant {
                index: options
                    .iter()
                    .position(|option| option.variant == CastingVariant::Harmonize)
                    .expect("reach: harmonize is offered"),
            },
            WaitingFor::OptionalCostChoice { .. } => {
                replicate_offered = Some(
                    legal_actions(runner.state())
                        .iter()
                        .any(|a| matches!(a, GameAction::DecideOptionalCost { index: 0 })),
                );
                GameAction::DecideOptionalCost { index: 1 }
            }
            WaitingFor::TargetSelection { .. } => GameAction::ChooseTarget {
                target: Some(TargetRef::Object(bears)),
            },
            WaitingFor::HarmonizeTapChoice {
                eligible_creatures, ..
            } => {
                harmonize_offer = Some(eligible_creatures);
                GameAction::HarmonizeTap {
                    creature_id: Some(dalek),
                }
            }
            WaitingFor::ManaPayment { .. } => GameAction::PassPriority,
            WaitingFor::Priority { .. } => break,
            other => panic!("unexpected prompt: {other:?}"),
        };
        runner
            .act(action)
            .expect("each step of the cast is accepted");
    }
    // The engine may skip the prompt when no payment is offerable, or show it
    // without the "pay" answer; either way replicate isn't offered.
    assert_ne!(
        replicate_offered,
        Some(true),
        "replicate can't tap the Dalek harmonize needs"
    );
    assert_eq!(harmonize_offer, Some(vec![dalek]));
    let state = runner.state();
    assert_eq!(
        state.objects[&spell].zone,
        Zone::Stack,
        "the cast completed"
    );
    assert!(state.objects[&dalek].tapped);
    assert!(state.objects[&swamp].tapped);
}
