//! CR 400.2 + CR 401.2 + CR 402.3: `ai_support::hidden_information_footprint` moves with each kind
//! of hidden state (a library's order, a draw, a private look, the random stream) and not with
//! public state.

use engine::ai_support::hidden_information_footprint;
use engine::game::scenario::{GameScenario, P0, P1};
use engine::types::phase::Phase;

#[test]
fn the_footprint_moves_with_hidden_state_and_not_with_public_state() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    scenario.with_library_top(P0, &["Card A", "Card B", "Card C"]);
    scenario.with_library_top(P1, &["Card D", "Card E"]);
    let bear = scenario.add_creature(P0, "Bear", 2, 2).id();
    let runner = scenario.build();
    let state = runner.state().clone();
    let base = hidden_information_footprint(&state);

    let mut public = state.clone();
    public.players[P1.0 as usize].life -= 3;
    public.objects.get_mut(&bear).expect("the Bear").tapped = true;
    assert_eq!(
        hidden_information_footprint(&public),
        base,
        "life and tapping are public"
    );

    let mut reordered = state.clone();
    reordered.library_of_mut(P0).swap(0, 1);
    assert_ne!(
        hidden_information_footprint(&reordered),
        base,
        "library order"
    );

    let mut drawn = state.clone();
    let top = drawn.library_of_mut(P0).pop_front().expect("a card on top");
    drawn.players[P0.0 as usize].hand.push_back(top);
    assert_ne!(hidden_information_footprint(&drawn), base, "a draw");

    let mut looked = state.clone();
    looked.private_look_ids = vec![top];
    assert_ne!(
        hidden_information_footprint(&looked),
        base,
        "a private look"
    );

    let mut random = state.clone();
    let position = random.rng.get_word_pos();
    random.rng.set_word_pos(position + 8);
    assert_ne!(
        hidden_information_footprint(&random),
        base,
        "the random stream"
    );
}
