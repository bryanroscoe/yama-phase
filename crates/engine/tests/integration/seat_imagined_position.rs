//! `ai_support::imagined_position`: the position an AI seat decides from holds
//! everything the seat knows and nothing it doesn't.

use std::collections::BTreeMap;

use engine::ai_support::{imagined_position, known_position, visible_identity_test};
use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::game::scenario_db::GameScenarioDbExt;
use engine::types::ability::ChosenAttribute;
use engine::types::actions::GameAction;
use engine::types::game_state::{GameState, RandomDraw, WaitingFor};
use engine::types::identifiers::ObjectId;
use engine::types::mana::{ManaType, ManaUnit};
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;
use rand::RngCore;

use crate::support::shared_card_db;

const LIBRARY: [&str; 8] = [
    "Lightning Bolt",
    "Shock",
    "Island",
    "Island",
    "Mountain",
    "Counterspell",
    "Grizzly Bears",
    "Hill Giant",
];

/// P0 with `LIBRARY`, P1 with a library and a hand of cards named nowhere else.
fn scenario(p0_hand: &[&str]) -> Option<GameScenario> {
    let db = shared_card_db()?;
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    for name in p0_hand {
        scenario.add_real_card(P0, name, Zone::Hand, db);
    }
    for name in LIBRARY {
        scenario.add_real_card(P0, name, Zone::Library, db);
    }
    for name in ["Serra Angel", "Wrath of God"] {
        scenario.add_real_card(P1, name, Zone::Hand, db);
    }
    for name in ["Baneslayer Angel", "Savannah Lions"] {
        scenario.add_real_card(P1, name, Zone::Library, db);
    }
    Some(scenario)
}

fn library_names(state: &GameState, seat: PlayerId) -> Vec<String> {
    state
        .library_of(seat)
        .iter()
        .map(|id| state.objects[id].name.clone())
        .collect()
}

fn counted(mut names: Vec<String>) -> BTreeMap<String, usize> {
    names.sort_unstable();
    names.into_iter().fold(BTreeMap::new(), |mut count, name| {
        *count.entry(name).or_default() += 1;
        count
    })
}

/// Where `state` names `card`, but for the deck lists, which name every card of
/// a deck.
fn places_naming(state: &GameState, card: &str) -> Vec<String> {
    fn walk(value: &serde_json::Value, card: &str, path: &str, found: &mut Vec<String>) {
        match value {
            serde_json::Value::String(text) if text.contains(card) => found.push(path.to_owned()),
            serde_json::Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    walk(item, card, &format!("{path}[{index}]"), found);
                }
            }
            serde_json::Value::Object(fields) => {
                for (name, field) in fields {
                    if name.contains(card) {
                        found.push(format!("{path}.{name}"));
                    }
                    walk(field, card, &format!("{path}.{name}"), found);
                }
            }
            _ => {}
        }
    }
    let mut state = state.clone();
    state.deck_pools.clear();
    let mut found = Vec::new();
    let value = serde_json::to_value(&state).expect("a game state serializes");
    walk(&value, card, "state", &mut found);
    found
}

fn reverse_library(state: &mut GameState, seat: PlayerId) {
    let reversed = state.library_of(seat).iter().rev().copied().collect();
    *state.library_of_mut(seat) = reversed;
}

/// CR 400.2 + CR 402.3: an opponent's cards are named nowhere in it, not even in
/// the turn's record of the cards that opponent drew.
#[test]
fn an_opponents_unseen_cards_are_named_nowhere() {
    let Some(db) = shared_card_db() else { return };
    let mut scenario = scenario(&["Mountain"]).expect("the fixture is there");
    let divination = scenario.add_real_card(P1, "Divination", Zone::Hand, db);
    scenario.with_mana_pool(
        P1,
        vec![ManaUnit::new(ManaType::Blue, ObjectId(0), false, vec![]); 3],
    );
    let mut runner = scenario.build();
    {
        let state = runner.state_mut();
        state.active_player = P1;
        state.priority_player = P1;
        state.waiting_for = WaitingFor::Priority { player: P1 };
    }
    runner.cast(divination).resolve();
    let state = runner.state();
    // Reach guard: P1 drew two cards this turn, and the game's own record names them.
    let drawn = |state: &GameState| {
        state
            .zone_changes_this_turn
            .iter()
            .filter(|change| change.owner == P1 && change.to_zone == Zone::Hand)
            .map(|change| change.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(drawn(state), ["Baneslayer Angel", "Savannah Lions"]);

    for (kind, view) in [
        ("imagined", imagined_position(state, P0)),
        ("known", known_position(state, P0)),
    ] {
        for name in [
            "Serra Angel",
            "Wrath of God",
            "Baneslayer Angel",
            "Savannah Lions",
        ] {
            assert_eq!(
                places_naming(&view, name),
                Vec::<String>::new(),
                "the {kind} position names {name}"
            );
        }
        assert_eq!(
            drawn(&view).len(),
            2,
            "the {kind} position still records that two cards were drawn"
        );
        assert_eq!(
            view.players[1].hand.len(),
            state.players[1].hand.len(),
            "CR 402.3: any player may count a hand"
        );
        assert!(
            !places_naming(&view, "Divination").is_empty(),
            "the spell both players saw stays named"
        );
    }
}

/// CR 406.3: Necropotence's card went from the library into exile and from there
/// into its owner's hand without anybody else seeing it.
#[test]
fn a_card_taken_back_from_face_down_exile_is_named_nowhere() {
    let mut scenario = GameScenario::new();
    scenario.at_phase(Phase::PreCombatMain);
    let necropotence = scenario
        .add_enchantment_from_oracle(
            P0,
            "Necropotence",
            "Skip your draw step.\nWhenever you discard a card, exile that card from your \
             graveyard.\nPay 1 life: Exile the top card of your library face down. Put that card \
             into your hand at the beginning of your next end step.",
        )
        .id();
    scenario.with_library_top(P0, &["Secret Card", "Wastes", "Wastes"]);
    let mut runner = scenario.build();
    runner.activate(necropotence, 0).resolve();
    runner.advance_to_end_step();
    runner.advance_until_stack_empty();
    let state = runner.state();
    let moved = |state: &GameState| {
        state
            .zone_changes_this_turn
            .iter()
            .filter(|change| change.from_zone == Some(Zone::Exile) && change.to_zone == Zone::Hand)
            .map(|change| change.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(moved(state), ["Secret Card"], "reach: it is back in hand");
    for view in [imagined_position(state, P1), known_position(state, P1)] {
        assert_eq!(places_naming(&view, "Secret Card"), Vec::<String>::new());
        assert_eq!(moved(&view).len(), 1, "that a card moved is public");
    }
    assert!(!places_naming(&imagined_position(state, P0), "Secret Card").is_empty());
}

/// CR 708.5 + CR 701.40a: the turn's record of a card put onto the battlefield
/// face down doesn't say to its controller's opponents which card it is, whether
/// it came from the library or out of a shuffled pile in exile.
#[test]
fn the_move_of_a_manifested_card_does_not_name_it() {
    for text in [
        "Manifest the top card of your library.",
        "Exile all creature cards from target player's graveyard in a face-down pile, shuffle \
         that pile, then manifest those cards.",
    ] {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        let from_library = text.starts_with("Manifest");
        if from_library {
            scenario.with_library_top(P0, &["Secret Card"]);
        } else {
            scenario.add_creature_to_graveyard(P0, "Secret Card", 3, 3);
        }
        let spell = scenario
            .add_spell_to_hand_from_oracle(P0, "Manifester", false, text)
            .id();
        let mut runner = scenario.build();
        let cast = runner.cast(spell);
        if from_library {
            cast.resolve();
        } else {
            cast.target_player(P0).resolve();
        }
        let state = runner.state();
        let entries = |state: &GameState| -> Vec<String> {
            state
                .zone_changes_this_turn
                .iter()
                .filter(|change| change.to_zone == Zone::Battlefield)
                .map(|change| serde_json::to_string(change).expect("a record serializes"))
                .collect()
        };
        assert_eq!(entries(state).len(), 1, "reach: it was manifested: {text}");
        assert!(entries(state)[0].contains("Secret Card"), "reach: {text}");
        for view in [imagined_position(state, P1), known_position(state, P1)] {
            assert_eq!(entries(&view).len(), 1, "that a card entered is public");
            assert!(!entries(&view)[0].contains("Secret Card"), "{text}");
        }
        assert!(entries(&imagined_position(state, P0))[0].contains("Secret Card"));
    }
}

/// Wheel of Misfortune: "Each player secretly chooses a number 0 or greater". The
/// second player to choose can't tell which number the first one chose.
#[test]
fn a_number_another_player_chose_in_secret_is_not_in_it() {
    let choosing = |number: &str| -> GameState {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        let wheel = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Wheel of Misfortune",
                false,
                "Each player secretly chooses a number 0 or greater, then all players reveal \
                 those numbers simultaneously and determine the highest and lowest numbers \
                 revealed this way. Wheel of Misfortune deals damage equal to the highest number \
                 to each player who chose that number. Each player who didn't choose the lowest \
                 number discards their hand, then draws seven cards.",
            )
            .id();
        let mut runner = scenario.build();
        runner.cast(wheel).commit();
        runner.pass_both_players();
        runner
            .act(GameAction::ChooseOption {
                choice: number.to_owned(),
            })
            .expect("P0 chooses first");
        assert!(
            matches!(
                runner.state().waiting_for,
                WaitingFor::NamedChoice { player: P1, .. }
            ),
            "P1 chooses next, got {}",
            runner.waiting_for_kind()
        );
        runner.state().clone()
    };
    let chosen = |state: &GameState| state.players[0].chosen_attributes.clone();
    let [low, high] = ["1", "13"].map(choosing);
    assert_eq!(chosen(&low), [ChosenAttribute::Number(1)]);
    assert_eq!(chosen(&high), [ChosenAttribute::Number(13)]);
    for view in [imagined_position, known_position] {
        assert_eq!(chosen(&view(&low, P0)), chosen(&low), "its own choice");
        assert_eq!(chosen(&view(&low, P1)), chosen(&view(&high, P1)));
        assert_eq!(chosen(&view(&low, P1)).len(), 1, "that P0 chose is known");
    }
}

/// Truth or Consequences: "Each player secretly votes for truth or consequences".
#[test]
fn another_players_secret_vote_is_not_in_it() {
    let voting = |vote: &str| -> GameState {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        let spell = scenario
            .add_spell_to_hand_from_oracle(
                P0,
                "Truth or Consequences",
                false,
                "Secret council — Each player secretly votes for truth or consequences, \
                 then those votes are revealed. You draw cards equal to the number of truth \
                 votes. Then choose an opponent at random. Truth or Consequences deals 3 damage \
                 to that player for each consequences vote.",
            )
            .id();
        let mut runner = scenario.build();
        runner.cast(spell).commit();
        runner.pass_both_players();
        runner
            .act(GameAction::ChooseOption {
                choice: vote.to_owned(),
            })
            .expect("P0 votes first");
        runner.state().clone()
    };
    let count = |state: &GameState| -> (Vec<u32>, usize) {
        let WaitingFor::VoteChoice {
            player: P1,
            tallies,
            ballots,
            ..
        } = &state.waiting_for
        else {
            panic!("P1 votes next, got {}", state.waiting_for.variant_name());
        };
        (tallies.clone(), ballots.len())
    };
    let votes = ["truth", "consequences"].map(voting);
    assert_eq!(
        votes.each_ref().map(count),
        [(vec![1, 0], 1), (vec![0, 1], 1)]
    );
    for state in &votes {
        assert_eq!(
            count(&imagined_position(state, P0)),
            count(state),
            "its own"
        );
        assert_eq!(count(&imagined_position(state, P1)), (vec![0, 0], 0));
    }
}

/// CR 401.2: a seat knows which cards its library holds, not their order.
#[test]
fn a_seats_own_library_keeps_its_cards_and_loses_its_order() {
    let Some(scenario) = scenario(&["Mountain"]) else {
        return;
    };
    let runner = scenario.build();
    let state = runner.state();
    let imagined = imagined_position(state, P0);
    assert_eq!(
        counted(library_names(&imagined, P0)),
        counted(library_names(state, P0)),
        "the same cards"
    );

    let mut reversed = state.clone();
    reverse_library(&mut reversed, P0);
    assert_ne!(library_names(&reversed, P0), library_names(state, P0));
    assert_eq!(
        imagined_position(&reversed, P0).library_of(P0),
        imagined.library_of(P0),
        "in an order the real one does not change"
    );

    // The order is an imagined one, so it is another in another turn or game.
    let orders: std::collections::BTreeSet<Vec<String>> = (0..8)
        .map(|seed| {
            let mut other = state.clone();
            other.rng_seed = seed;
            library_names(&imagined_position(&other, P0), P0)
        })
        .collect();
    assert!(orders.len() > 1, "every game imagines the same order");
}

/// CR 705.1 + CR 706.1: no player knows how the next random result comes out.
#[test]
fn the_games_next_random_result_is_not_in_it() {
    let Some(scenario) = scenario(&[]) else {
        return;
    };
    let runner = scenario.build();
    let next = |state: &GameState| state.rng.clone().draw(RandomDraw::Outcome).next_u64();
    let state = runner.state();
    let mut later = state.clone();
    later.rng.draw(RandomDraw::Outcome).next_u64();
    assert_ne!(next(state), next(&later));
    let imagined = imagined_position(state, P0);
    assert_eq!(next(&imagined), next(&imagined_position(&later, P0)));
    assert_ne!(next(&imagined), next(state));
}

/// CR 701.22a: a card the seat scried and kept on top stays where the seat put
/// it, and is the card it draws there.
#[test]
fn a_card_the_seat_put_somewhere_stays_there() {
    let Some(db) = shared_card_db() else { return };
    let mut scenario = scenario(&[]).expect("the fixture is there");
    let ponder = scenario.add_real_card(P0, "Ponder", Zone::Hand, db);
    scenario.with_mana_pool(
        P0,
        vec![ManaUnit::new(ManaType::Blue, ObjectId(0), false, vec![])],
    );
    let mut runner = scenario.build();
    runner.cast(ponder).resolve();
    // Ponder: look at the top three, put them back in any order, may shuffle, draw.
    settle(&mut runner);
    let state = runner.state();
    let known = visible_identity_test(state, P0);
    let library: Vec<ObjectId> = state.library_of(P0).iter().copied().collect();
    let seen: Vec<usize> = (0..library.len())
        .filter(|&place| known(library[place]))
        .collect();
    assert_eq!(seen, [0, 1], "two of the three looked at are still on top");
    let imagined = imagined_position(state, P0);
    for place in seen {
        assert_eq!(imagined.library_of(P0)[place], library[place]);
        assert_eq!(
            imagined.objects[&library[place]].name,
            state.objects[&library[place]].name
        );
    }

    // The opponent did not see them.
    let opponents = imagined_position(state, P1);
    assert!(library_names(&opponents, P0)
        .iter()
        .all(|name| !LIBRARY.contains(&name.as_str())));
}

/// Answer every prompt of a resolving Ponder: keep the order, do not shuffle.
fn settle(runner: &mut GameRunner) {
    for _ in 0..8 {
        let action = match &runner.state().waiting_for {
            WaitingFor::Priority { .. } => return,
            WaitingFor::DigChoice { cards, .. } | WaitingFor::ScryChoice { cards, .. } => {
                GameAction::SelectCards {
                    cards: cards.clone(),
                }
            }
            WaitingFor::OptionalEffectChoice { .. } => {
                GameAction::DecideOptionalEffect { accept: false }
            }
            other => panic!("unexpected prompt {}", other.variant_name()),
        };
        runner.act(action).expect("the answer is legal");
    }
    panic!("Ponder never finished");
}

/// CR 406.3: while one of its own cards lies in exile face down where nobody may
/// look at it, a seat can't tell its library's cards from that card. So which
/// one is out there changes nothing in the library it imagines.
#[test]
fn a_card_exiled_unseen_is_not_given_away_by_the_library() {
    let Some(db) = shared_card_db() else { return };
    let mut scenario = scenario(&[]).expect("the fixture is there");
    // Bomat Courier: "Whenever this creature attacks, exile the top card of your
    // library face down. (You can't look at it.)"
    let courier = scenario.add_real_card(P0, "Bomat Courier", Zone::Battlefield, db);
    let mut runner = scenario.build();
    register_library_as_deck_list(runner.state_mut(), db);
    let exile_top = |mut runner: GameRunner| -> GameState {
        runner.advance_to_combat();
        runner
            .declare_attackers(&[(courier, engine::game::combat::AttackTarget::Player(P1))])
            .expect("the attack is legal");
        runner.advance_until_stack_empty();
        let state = runner.state().clone();
        assert_eq!(state.library_of(P0).len(), LIBRARY.len() - 1);
        assert!(!state
            .exile
            .iter()
            .any(|id| visible_identity_test(&state, P0)(*id)));
        state
    };
    let mut reversed = runner.state().clone();
    reverse_library(&mut reversed, P0);
    let bolt_exiled = exile_top(GameRunner::from_state(runner.state().clone()));
    let giant_exiled = exile_top(GameRunner::from_state(reversed));
    let exiled = |state: &GameState| state.objects[&state.exile[0]].name.clone();
    assert_eq!(
        [exiled(&bolt_exiled), exiled(&giant_exiled)],
        ["Lightning Bolt", "Hill Giant"]
    );

    let imagined = imagined_position(&bolt_exiled, P0);
    assert_eq!(
        library_names(&imagined, P0),
        library_names(&imagined_position(&giant_exiled, P0), P0),
        "the seat imagines the same library whichever card is out of it"
    );
    assert_eq!(imagined.library_of(P0).len(), LIBRARY.len() - 1);
    assert_eq!(
        imagined.next_object_id, bolt_exiled.next_object_id,
        "an object the copy makes has the id the game would give it"
    );
    let text = exiled(&imagined);
    assert!(
        !LIBRARY.contains(&text.as_str()),
        "the exiled card is {text}"
    );
}

fn register_library_as_deck_list(state: &mut GameState, db: &engine::database::CardDatabase) {
    use engine::game::deck_loading::DeckEntry;
    use engine::types::game_state::PlayerDeckPool;
    let entries = counted(LIBRARY.iter().map(|name| (*name).to_string()).collect())
        .into_iter()
        .map(|(name, count)| DeckEntry {
            card: db
                .get_face_by_name(&name)
                .expect("the fixture holds the card")
                .clone(),
            count: u32::try_from(count).expect("a small deck"),
        })
        .collect();
    state.deck_pools.retain(|pool| pool.player != P0);
    state.deck_pools.push(PlayerDeckPool {
        player: P0,
        current_main: std::sync::Arc::new(entries),
        ..Default::default()
    });
}
