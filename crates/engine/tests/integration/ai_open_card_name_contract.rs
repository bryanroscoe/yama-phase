//! CR 201.4: the AI decision contract at a "choose a card name" prompt.
//!
//! Demonic Consultation ("Choose a card name. Exile the top six cards of your library, then
//! reveal cards from the top of your library until you reveal a card with the chosen name. Put
//! that card into your hand and exile all other cards revealed this way.") parks on the open
//! card-name prompt, whose domain is every name in the Oracle card reference. The candidate
//! sample offers a few names; the contract admits any name the resolution seam accepts, and no
//! other. A closed, Oracle-listed domain keeps to its listed names.

use engine::ai_support::{apply_ai_action_proposal, AiDecisionContract, AiProposalApplication};
use engine::game::scenario::{GameRunner, GameScenario, P0};
use engine::game::scenario_db::GameScenarioDbExt;
use engine::types::ability::{ChoiceType, NameDistinctness};
use engine::types::actions::GameAction;
use engine::types::game_state::{GameState, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaType, ManaUnit};
use engine::types::phase::Phase;
use engine::types::zones::Zone;

use crate::support::shared_card_db as load_db;

/// Demonic Consultation cast and resolved to its card-name prompt, with the card names seeded
/// from the database as live hosts seed them, and P0's library of twelve Swamps.
fn consultation_at_its_name_prompt() -> Option<GameRunner> {
    let db = load_db()?;
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let consultation = scenario.add_real_card(P0, "Demonic Consultation", Zone::Hand, db);
    for _ in 0..12 {
        scenario.add_real_card(P0, "Swamp", Zone::Library, db);
    }
    scenario.with_mana_pool(
        P0,
        vec![ManaUnit::new(ManaType::Black, ObjectId(0), false, vec![])],
    );
    let mut runner = scenario.build();
    runner.state_mut().all_card_names = db.shared_card_names();
    let outcome = runner.cast(consultation).resolve();
    assert!(
        matches!(
            outcome.final_waiting_for(),
            WaitingFor::NamedChoice {
                player: P0,
                choice_type: ChoiceType::CardName { options, .. },
                ..
            } if options.is_empty()
        ),
        "Demonic Consultation must park on its open card-name prompt, got {:?}",
        outcome.final_waiting_for()
    );
    Some(runner)
}

fn issued_names(contract: &AiDecisionContract) -> Vec<String> {
    contract
        .candidates
        .iter()
        .filter_map(|candidate| match &candidate.action {
            GameAction::ChooseOption { choice } => Some(choice.clone()),
            _ => None,
        })
        .collect()
}

/// A name in the Oracle card reference that the contract's sample does not hold.
fn unsampled_name(state: &GameState, issued: &[String]) -> String {
    state
        .all_card_names
        .iter()
        .find(|name| !issued.iter().any(|known| known.eq_ignore_ascii_case(name)))
        .expect("the card reference holds more names than the sample")
        .clone()
}

#[test]
fn the_contract_admits_any_legal_card_name_at_an_open_name_prompt() {
    let Some(mut runner) = consultation_at_its_name_prompt() else {
        return;
    };
    let state = runner.state().clone();
    let contract = AiDecisionContract::issue(&state, P0);
    let issued = issued_names(&contract);
    // Reach guard: the sample exists, so the admissions below are of names beyond it.
    assert!(!issued.is_empty(), "the prompt issues a sample of names");

    let beyond = unsampled_name(&state, &issued);
    let named = GameAction::ChooseOption {
        choice: beyond.clone(),
    };
    assert!(
        contract.contains_action(&state, &named),
        "a name in the card reference is in the domain even when the sample leaves it out"
    );
    // CR 201.4: case does not make a different name.
    assert!(contract.contains_action(
        &state,
        &GameAction::ChooseOption {
            choice: beyond.to_uppercase(),
        }
    ));
    assert!(
        !contract.contains_action(
            &state,
            &GameAction::ChooseOption {
                choice: "Not A Card Anyone Printed".to_string(),
            }
        ),
        "a name outside the card reference is refused"
    );

    // The admitted name is one the resolution seam takes: the proposal applies.
    match apply_ai_action_proposal(runner.state_mut(), &contract, P0, named) {
        AiProposalApplication::AppliedAction { .. } => {}
        other => panic!("the contract admitted a name the reducer refused: {other:?}"),
    }
    assert!(
        !matches!(runner.state().waiting_for, WaitingFor::NamedChoice { .. }),
        "the answer settled the prompt"
    );
}

#[test]
fn an_empty_card_reference_admits_no_name() {
    let Some(mut runner) = consultation_at_its_name_prompt() else {
        return;
    };
    let sampled = issued_names(&AiDecisionContract::issue(runner.state(), P0));
    assert!(
        !sampled.is_empty(),
        "with names seeded the prompt issues some"
    );
    runner.state_mut().all_card_names = Vec::new().into();
    let state = runner.state();
    let contract = AiDecisionContract::issue(state, P0);
    assert!(issued_names(&contract).is_empty());
    for choice in sampled {
        assert!(
            !contract.contains_action(state, &GameAction::ChooseOption { choice }),
            "a host that never seeded the reference admits nothing"
        );
    }
}

#[test]
fn a_closed_name_domain_still_admits_only_its_listed_names() {
    let Some(mut runner) = consultation_at_its_name_prompt() else {
        return;
    };
    let listed = vec!["Disenchant".to_string(), "Terror".to_string()];
    let state = runner.state_mut();
    let WaitingFor::NamedChoice {
        choice_type,
        options,
        ..
    } = &mut state.waiting_for
    else {
        unreachable!("parked on the prompt");
    };
    // Garth One-Eye's shape: an Oracle-listed domain the engine enumerates and enforces.
    *choice_type = ChoiceType::card_name_from(listed.clone(), NameDistinctness::Repeatable);
    *options = listed.clone();
    let state = runner.state();
    let contract = AiDecisionContract::issue(state, P0);
    assert_eq!(issued_names(&contract), listed);
    let unlisted = state
        .all_card_names
        .iter()
        .find(|name| !listed.contains(name))
        .expect("the reference holds an unlisted name")
        .clone();
    assert!(!contract.contains_action(state, &GameAction::ChooseOption { choice: unlisted }));
    assert!(contract.contains_action(
        state,
        &GameAction::ChooseOption {
            choice: "Terror".to_string(),
        }
    ));
}

/// CR 701.20a + CR 400.3: Demonic Consultation reveals its caster's library until the chosen
/// name, so a name the caster owns no card of empties that library. That miss is among the
/// names its prompt offers.
#[test]
fn the_consultation_prompt_offers_a_name_its_library_cannot_hold() {
    let Some(runner) = consultation_at_its_name_prompt() else {
        return;
    };
    let state = runner.state();
    let absent =
        engine::ai_support::absent_card_name(state, P0).expect("a name P0 owns no card of");
    assert!(
        !state
            .objects
            .values()
            .any(|object| object.owner == P0 && object.name.eq_ignore_ascii_case(&absent)),
        "P0 owns no {absent}"
    );
    let issued = issued_names(&AiDecisionContract::issue(state, P0));
    assert!(issued.contains(&absent), "{absent} is offered: {issued:?}");
}
