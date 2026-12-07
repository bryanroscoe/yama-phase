//! CR 709.4 + CR 709.4a: in every zone but the stack a split card has both halves' names, so
//! "a card with the chosen name" finds Toil // Trouble in a library when the name chosen is
//! "Trouble".
//!
//! Demonic Consultation ("Choose a card name. Exile the top six cards of your library, then
//! reveal cards from the top of your library until you reveal a card with the chosen name. Put
//! that card into your hand and exile all other cards revealed this way.") names Trouble over a
//! library whose eighth card is Toil // Trouble. Unmoored Ego ("Choose a card name. Search
//! target opponent's graveyard, hand, and library for up to four cards with that name and exile
//! them.") names Trouble and finds the opponent's Toil // Trouble.

use engine::ai_support::AiDecisionContract;
use engine::game::game_object::BackFaceData;
use engine::game::scenario::{GameScenario, P0, P1};
use engine::game::scenario_db::GameScenarioDbExt;
use engine::types::ability::ChoiceType;
use engine::types::actions::GameAction;
use engine::types::card::LayoutKind;
use engine::types::game_state::WaitingFor;
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaType, ManaUnit};
use engine::types::phase::Phase;
use engine::types::zones::Zone;

use crate::support::shared_card_db;

#[test]
fn a_reveal_until_the_name_finds_a_split_card_by_its_second_name() {
    let db = shared_card_db().expect("the integration card fixture");
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let consultation = scenario.add_real_card(P0, "Demonic Consultation", Zone::Hand, db);
    let toil = scenario.add_real_card(P0, "Toil", Zone::Library, db);
    let swamps: Vec<ObjectId> = (0..11)
        .map(|_| scenario.add_real_card(P0, "Swamp", Zone::Library, db))
        .collect();
    scenario.with_mana_pool(
        P0,
        vec![ManaUnit::new(ManaType::Black, ObjectId(0), false, vec![])],
    );
    let mut runner = scenario.build();
    let trouble = db
        .get_face_by_name("Trouble")
        .expect("Trouble, Toil // Trouble's right half");
    let state = runner.state_mut();
    state.all_card_names = db.shared_card_names();
    // Toil // Trouble ("Toil {2}{B}: Target player draws two cards and loses 2 life. / Trouble
    // {2}{R}: Trouble deals damage to target player equal to the number of cards in that
    // player's hand."): the right half is the split card's second face.
    state.objects.get_mut(&toil).expect("Toil").back_face = Some(BackFaceData {
        name: trouble.name.clone(),
        layout_kind: Some(LayoutKind::Split),
        ..Default::default()
    });
    // Six Swamps, a seventh, then Toil // Trouble, then four more Swamps.
    *state.library_of_mut(P0) = swamps[..7]
        .iter()
        .chain([&toil])
        .chain(&swamps[7..])
        .copied()
        .collect();

    let outcome = runner.cast(consultation).resolve();
    assert!(
        matches!(
            outcome.final_waiting_for(),
            WaitingFor::NamedChoice {
                player: P0,
                choice_type: ChoiceType::CardName { .. },
                ..
            }
        ),
        "reach: Consultation asks for a name, got {:?}",
        outcome.final_waiting_for()
    );
    runner
        .act(GameAction::ChooseOption {
            choice: "Trouble".to_string(),
        })
        .expect("name Trouble");

    let state = runner.state();
    assert_eq!(
        state.objects[&toil].zone,
        Zone::Hand,
        "Toil // Trouble has the name Trouble in the library"
    );
    assert_eq!(
        state.library_of(P0).len(),
        4,
        "the reveal stopped at Toil // Trouble"
    );
}

/// CR 709.4a + CR 701.23a: a search for "cards with that name" finds a split card in a library
/// by its second half's name.
#[test]
fn a_search_for_the_name_finds_a_split_card_by_its_second_name() {
    let db = shared_card_db().expect("the integration card fixture");
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let ego = scenario.add_real_card(P0, "Unmoored Ego", Zone::Hand, db);
    let toil = scenario.add_real_card(P1, "Toil", Zone::Library, db);
    for _ in 0..6 {
        scenario.add_real_card(P1, "Swamp", Zone::Library, db);
    }
    scenario.with_mana_pool(
        P0,
        vec![
            ManaUnit::new(ManaType::Blue, ObjectId(0), false, vec![]),
            ManaUnit::new(ManaType::Black, ObjectId(0), false, vec![]),
            ManaUnit::new(ManaType::Colorless, ObjectId(0), false, vec![]),
        ],
    );
    let mut runner = scenario.build();
    let trouble = db
        .get_face_by_name("Trouble")
        .expect("Trouble, Toil // Trouble's right half");
    let state = runner.state_mut();
    state.all_card_names = db.shared_card_names();
    state.objects.get_mut(&toil).expect("Toil").back_face = Some(BackFaceData {
        name: trouble.name.clone(),
        layout_kind: Some(LayoutKind::Split),
        ..Default::default()
    });

    let outcome = runner.cast(ego).target_player(P1).resolve();
    assert!(
        matches!(
            outcome.final_waiting_for(),
            WaitingFor::NamedChoice {
                player: P0,
                choice_type: ChoiceType::CardName { .. },
                ..
            }
        ),
        "reach: Unmoored Ego asks for a name, got {:?}",
        outcome.final_waiting_for()
    );
    runner
        .act(GameAction::ChooseOption {
            choice: "Trouble".to_string(),
        })
        .expect("name Trouble");
    let takes_toil = AiDecisionContract::issue(runner.state(), P0)
        .candidates
        .into_iter()
        .map(|candidate| candidate.action)
        .find(|action| matches!(action, GameAction::SelectCards { cards } if cards.contains(&toil)))
        .unwrap_or_else(|| {
            panic!(
                "the search offers Toil // Trouble as a card named Trouble, at {:?}",
                runner.state().waiting_for
            )
        });
    runner.act(takes_toil).expect("exile Toil // Trouble");
    assert_eq!(runner.state().objects[&toil].zone, Zone::Exile);
}
