//! What an AI seat may not see changes nothing it decides.
//!
//! The game the engine hands an AI holds every hand and every library. These
//! tests decide the same position twice: once in the game as it is, once in a
//! *twin* that differs only in what the deciding seat cannot see (which cards
//! its opponents hold and which are in their libraries, the order of its own
//! library, and where the game's random stream stands; CR 400.2, CR 401.2,
//! CR 402.3). A decision that reads any of it differs between the two.
//!
//! Compared is the whole receipt of the decision, so the score of every
//! candidate and not only the action picked.

// `AiSession` is `Send + Sync` (a compile-time assertion in `session.rs` holds that);
// the pinned nightly Clippy still reports `Arc::new(session)` here as non-`Send`.
#![allow(clippy::arc_with_non_send_sync)]

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::Arc;

use engine::ai_support::{visible_identity_test, AiDecisionContract};
use engine::analysis::loop_check::ShortcutResponse;
use engine::database::{CardDatabase, ComboTable};
use engine::game::deck_loading::{
    load_and_hydrate_decks, resolve_deck_list, DeckEntry, DeckList, PlayerDeckList,
};
use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::game::scenario_db::GameScenarioDbExt;
use engine::types::actions::GameAction;
use engine::types::format::FormatConfig;
use engine::types::game_state::{
    GameState, LoopDetectionMode, PlayerDeckPool, RandomDraw, WaitingFor,
};
use engine::types::identifiers::ObjectId;
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;
use phase_ai::auto_play::{eligible_ai_decision, run_ai_action};
use phase_ai::choose_action_with_session_diagnostic;
use phase_ai::combo::CatalogCombo;
use phase_ai::config::{create_config_for_players, AiConfig, AiDifficulty, Platform};
use phase_ai::session::AiSession;
use rand::rngs::SmallRng;
use rand::seq::SliceRandom;
use rand::{RngCore, SeedableRng};

const SEED: u64 = 7;

fn card_db() -> CardDatabase {
    CardDatabase::from_integration_fixture_cached().expect("integration fixture should load")
}

/// A game `viewer` can't tell from `state`: every opponent's unseen cards are
/// dealt again among the hidden places they lie in, `viewer`'s own unseen
/// library cards lie in another order, and the random stream stands elsewhere.
///
/// The opponents' cards trade contents, not places, so the ids in each zone,
/// which are public, stay as they are.
fn twin(state: &GameState, viewer: PlayerId, seed: u64) -> GameState {
    let mut rng = SmallRng::seed_from_u64(seed);
    let mut twin = state.clone();
    let visible = visible_identity_test(state, viewer);
    for seat in state.players.iter().map(|player| player.id) {
        let library: Vec<ObjectId> = state.library_of(seat).iter().copied().collect();
        if seat == viewer {
            let places: Vec<usize> = (0..library.len())
                .filter(|&place| !visible(library[place]))
                .collect();
            let mut unseen: Vec<ObjectId> = places.iter().map(|&place| library[place]).collect();
            unseen.shuffle(&mut rng);
            for (place, id) in places.into_iter().zip(unseen) {
                twin.library_of_mut(seat)[place] = id;
            }
            continue;
        }
        let hand = &state.players[usize::from(seat.0)].hand;
        let slots: Vec<ObjectId> = hand
            .iter()
            .copied()
            .chain(library)
            .filter(|&id| !visible(id))
            .collect();
        let mut dealt = slots.clone();
        dealt.shuffle(&mut rng);
        for (slot, card) in slots.into_iter().zip(dealt) {
            let mut object = state.objects[&card].clone();
            object.id = slot;
            object.zone = state.objects[&slot].zone;
            twin.objects.insert(slot, object);
        }
    }
    for _ in 0..17 {
        twin.rng.draw(RandomDraw::Outcome).next_u64();
    }
    twin.rng_word_pos = twin.rng_word_pos.wrapping_add(34);
    twin
}

/// The action `owner`'s seat takes at `state` and the receipt that ranks every
/// candidate, from a fresh session and the same private random stream.
fn decision(state: &GameState, owner: PlayerId, config: &AiConfig) -> (Option<GameAction>, String) {
    decision_with(state, owner, config, &AiSession::arc_from_game(state))
}

/// [`decision`] by a seat that remembers `session`.
fn decision_with(
    state: &GameState,
    owner: PlayerId,
    config: &AiConfig,
    session: &Arc<AiSession>,
) -> (Option<GameAction>, String) {
    let contract = AiDecisionContract::issue(state, owner);
    let selection = choose_action_with_session_diagnostic(
        state,
        config,
        &mut SmallRng::seed_from_u64(SEED),
        session,
        &contract,
    );
    let receipt = serde_json::to_string_pretty(&selection.receipt).expect("receipt serializes");
    (selection.action, receipt)
}

/// `owner`'s seat decides alike at `state` and at each of `twins` twins of it.
fn assert_decides_alike(
    state: &GameState,
    owner: PlayerId,
    config: &AiConfig,
    twins: u64,
    context: &str,
) {
    let viewer = engine::game::turn_control::authorized_submitter_for_player(state, owner);
    let as_dealt = decision(state, owner, config);
    for seed in 0..twins {
        let other = twin(state, viewer, seed);
        let redealt = decision(&other, owner, config);
        assert_eq!(
            as_dealt.0, redealt.0,
            "{context}: {owner:?} picks by what it cannot see (twin {seed})"
        );
        assert_eq!(
            as_dealt.1, redealt.1,
            "{context}: {owner:?} scores by what it cannot see (twin {seed})"
        );
    }
}

fn measured(difficulty: AiDifficulty, players: u8) -> AiConfig {
    create_config_for_players(difficulty, Platform::Native, players).into_measurement(SEED)
}

fn deck(cards: &[(&str, usize)]) -> PlayerDeckList {
    PlayerDeckList {
        main_deck: cards
            .iter()
            .flat_map(|&(name, count)| std::iter::repeat_n(name.to_owned(), count))
            .collect(),
        ..Default::default()
    }
}

/// Creatures, tricks, card selection, removal and a counterspell: a deck whose
/// hidden cards matter to every kind of decision made against it.
fn blue_green() -> PlayerDeckList {
    deck(&[
        ("Forest", 9),
        ("Island", 9),
        ("Llanowar Elves", 4),
        ("Grizzly Bears", 4),
        ("Ambush Viper", 4),
        ("Centaur Courser", 4),
        ("Giant Growth", 6),
        ("Counterspell", 6),
        ("Brainstorm", 4),
        ("Ponder", 4),
        ("Opt", 4),
        ("Fog", 2),
    ])
}

fn black_red() -> PlayerDeckList {
    deck(&[
        ("Swamp", 9),
        ("Mountain", 9),
        ("Goblin Guide", 4),
        ("Monastery Swiftspear", 4),
        ("Vampire Nighthawk", 4),
        ("Duress", 4),
        ("Dark Ritual", 4),
        ("Lightning Bolt", 4),
        ("Lava Spike", 4),
        ("Doom Blade", 4),
        ("Demonic Tutor", 4),
        ("Sign in Blood", 6),
    ])
}

/// Play the first `actions` of a game among AI seats and take its decisions
/// twice, in the game and in a twin: every answer to a prompt, and one in
/// `sampled` of the decisions made with priority.
fn a_game_ignores_hidden_cards(
    players: u8,
    difficulty: AiDifficulty,
    actions: usize,
    sampled: usize,
) {
    let db = card_db();
    let list = DeckList {
        player: black_red(),
        opponent: blue_green(),
        ai_decks: (2..players)
            .map(|seat| {
                if seat % 2 == 0 {
                    black_red()
                } else {
                    blue_green()
                }
            })
            .collect(),
        ..Default::default()
    };
    let payload = resolve_deck_list(&db, &ComboTable::default(), &list);
    let mut state = GameState::new(FormatConfig::free_for_all(), players, SEED);
    load_and_hydrate_decks(&mut state, &payload, Some(&db));
    engine::game::engine::start_game(&mut state);

    let seats: HashSet<PlayerId> = (0..players).map(PlayerId).collect();
    let config = measured(difficulty, players);
    let configs: HashMap<PlayerId, AiConfig> =
        seats.iter().map(|&seat| (seat, config.clone())).collect();
    let session = AiSession::arc_from_game(&state);
    let mut rng = SmallRng::seed_from_u64(SEED);
    let mut kinds: HashSet<&'static str> = HashSet::new();
    for taken in 0..actions {
        let Some((owner, _)) = eligible_ai_decision(&state, &seats) else {
            break;
        };
        let kind = state.waiting_for.variant_name();
        if !matches!(state.waiting_for, WaitingFor::Priority { .. }) || taken % sampled == 0 {
            kinds.insert(kind);
            assert_decides_alike(
                &state,
                owner,
                &config,
                1,
                &format!(
                    "action {taken}, turn {}, {:?}, {kind}",
                    state.turn_number, state.phase
                ),
            );
        }
        if let ControlFlow::Break(stop) =
            run_ai_action(&mut state, &seats, &configs, &mut rng, &session)
        {
            panic!("the game stopped after {taken} actions: {stop:?}");
        }
        if matches!(state.waiting_for, WaitingFor::GameOver { .. }) {
            break;
        }
    }
    // Reach guard: the game got past its opening hands and into combat.
    for kind in ["MulliganDecision", "Priority", "DeclareAttackers"] {
        assert!(
            kinds.contains(kind),
            "{kind} never came up by turn {}: {kinds:?}",
            state.turn_number
        );
    }
}

#[test]
fn a_two_player_game_decides_alike_whatever_is_hidden() {
    a_game_ignores_hidden_cards(2, AiDifficulty::Medium, 240, 2);
}

#[test]
fn a_four_player_game_decides_alike_whatever_is_hidden() {
    a_game_ignores_hidden_cards(4, AiDifficulty::Medium, 1000, 25);
}

/// A two-player board of real cards, P0 to act in its first main phase.
struct Board<'a> {
    scenario: GameScenario,
    db: &'a CardDatabase,
}

impl<'a> Board<'a> {
    fn new(db: &'a CardDatabase) -> Self {
        let mut scenario = GameScenario::new();
        scenario.at_phase(Phase::PreCombatMain);
        Board { scenario, db }
    }

    fn put(&mut self, player: PlayerId, zone: Zone, names: &[&str]) -> &mut Self {
        for name in names {
            self.scenario.add_real_card(player, name, zone, self.db);
        }
        self
    }

    fn build(self) -> GameRunner {
        self.scenario.build()
    }
}

/// `build` makes the same board but for the hidden cards it is given; `owner`
/// decides alike on both, scores and all.
fn assert_boards_decide_alike(
    owner: PlayerId,
    difficulty: AiDifficulty,
    build: impl Fn(&[&str]) -> GameState,
    hidden: [&[&str]; 2],
) {
    let config = measured(difficulty, 2);
    let [one, other] = hidden.map(|cards| {
        assert_eq!(
            cards.len(),
            hidden[0].len(),
            "both boards show as many cards"
        );
        decision(&build(cards), owner, &config)
    });
    assert!(one.0.is_some(), "the seat owes a decision");
    assert_eq!(one, other, "{hidden:?} is hidden from {owner:?}");
}

/// Main phase: whether the opponent holds counterspells or lands (CR 402.3).
#[test]
fn casting_into_open_mana_does_not_read_the_opponents_hand() {
    let db = card_db();
    assert_boards_decide_alike(
        P0,
        AiDifficulty::VeryHard,
        |held| {
            let mut board = Board::new(&db);
            board
                .put(P0, Zone::Battlefield, &["Swamp", "Swamp", "Mountain"])
                .put(P0, Zone::Hand, &["Vampire Nighthawk", "Lightning Bolt"])
                .put(P0, Zone::Library, &["Swamp"; 10])
                .put(
                    P1,
                    Zone::Battlefield,
                    &["Island", "Island", "Grizzly Bears"],
                )
                .put(P1, Zone::Hand, held)
                .put(P1, Zone::Library, &["Island"; 10]);
            board.build().state().clone()
        },
        [&["Counterspell", "Counterspell"], &["Island", "Island"]],
    );
}

/// Combat: whether the defender holds a Fog and a flash blocker or lands.
#[test]
fn attacking_does_not_read_the_opponents_hand() {
    let db = card_db();
    assert_boards_decide_alike(
        P0,
        AiDifficulty::VeryHard,
        |held| {
            let mut board = Board::new(&db);
            board
                .put(P0, Zone::Battlefield, &["Grizzly Bears", "Centaur Courser"])
                .put(P0, Zone::Library, &["Forest"; 10])
                .put(
                    P1,
                    Zone::Battlefield,
                    &["Forest", "Forest", "Grizzly Bears"],
                )
                .put(P1, Zone::Hand, held)
                .put(P1, Zone::Library, &["Forest"; 10]);
            let mut runner = board.build();
            runner.advance_to_combat();
            assert!(
                matches!(
                    runner.state().waiting_for,
                    WaitingFor::DeclareAttackers { player: P0, .. }
                ),
                "P0 declares attackers, got {}",
                runner.waiting_for_kind()
            );
            runner.state().clone()
        },
        [&["Fog", "Ambush Viper"], &["Forest", "Forest"]],
    );
}

/// Combat: whether the attacker holds Giant Growths or lands.
#[test]
fn blocking_does_not_read_the_attackers_hand() {
    let db = card_db();
    assert_boards_decide_alike(
        P1,
        AiDifficulty::VeryHard,
        |held| {
            let mut board = Board::new(&db);
            board
                .put(
                    P0,
                    Zone::Battlefield,
                    &["Forest", "Forest", "Grizzly Bears"],
                )
                .put(P0, Zone::Hand, held)
                .put(P0, Zone::Library, &["Forest"; 10])
                .put(P1, Zone::Battlefield, &["Centaur Courser", "Grizzly Bears"])
                .put(P1, Zone::Library, &["Forest"; 10]);
            let mut runner = board.build();
            let attacker = runner
                .state()
                .battlefield
                .iter()
                .copied()
                .find(|id| {
                    let object = &runner.state().objects[id];
                    object.controller == P0 && object.name == "Grizzly Bears"
                })
                .expect("P0 has a creature");
            runner.advance_to_combat();
            runner
                .declare_attackers(&[(attacker, engine::game::combat::AttackTarget::Player(P1))])
                .expect("the attack is legal");
            runner.pass_both_players();
            assert!(
                matches!(
                    runner.state().waiting_for,
                    WaitingFor::DeclareBlockers { player: P1, .. }
                ),
                "P1 declares blockers, got {}",
                runner.waiting_for_kind()
            );
            runner.state().clone()
        },
        [&["Giant Growth", "Giant Growth"], &["Forest", "Forest"]],
    );
}

/// The seat's own library: whether the next card wins the game or is a land
/// (CR 401.2). The opponent is at 3 life, and P0 can draw and cast it.
#[test]
fn drawing_does_not_read_the_next_card() {
    let db = card_db();
    assert_boards_decide_alike(
        P0,
        AiDifficulty::VeryHard,
        |library| {
            let mut board = Board::new(&db);
            board.scenario.with_life(P1, 3);
            board
                .put(P0, Zone::Battlefield, &["Island", "Mountain", "Mountain"])
                .put(P0, Zone::Hand, &["Opt", "Hill Giant"])
                .put(P0, Zone::Library, &["Lightning Bolt"])
                .put(P0, Zone::Library, &["Island"; 3])
                .put(P1, Zone::Battlefield, &["Grizzly Bears"])
                .put(P1, Zone::Library, &["Forest"; 10]);
            let mut state = board.build().state().clone();
            // The same cards with the same ids: only their order differs.
            let mut cards: Vec<ObjectId> = state.library_of(P0).iter().copied().collect();
            let order = library.iter().map(|name| {
                let place = cards.iter().position(|id| state.objects[id].name == *name);
                cards.remove(place.expect("the library holds the card"))
            });
            let order: Vec<ObjectId> = order.collect();
            *state.library_of_mut(P0) = order.into_iter().collect();
            state
        },
        [
            &["Lightning Bolt", "Island", "Island", "Island"],
            &["Island", "Island", "Island", "Lightning Bolt"],
        ],
    );
}

/// CR 101.1 + CR 101.4b: a player knows the choices made before its own, but
/// Wheel of Misfortune says its numbers are chosen in secret. The second player to
/// choose decides alike whatever the first one chose.
#[test]
fn choosing_a_number_does_not_read_a_number_chosen_in_secret() {
    let db = card_db();
    assert_boards_decide_alike(
        P1,
        AiDifficulty::VeryHard,
        |chosen| {
            let mut board = Board::new(&db);
            let wheel = board
                .scenario
                .add_real_card(P0, "Wheel of Misfortune", Zone::Hand, &db);
            board
                .put(P0, Zone::Battlefield, &["Mountain"; 3])
                .put(P0, Zone::Library, &["Mountain"; 10])
                .put(P1, Zone::Hand, &["Lightning Bolt", "Mountain"])
                .put(P1, Zone::Library, &["Mountain"; 10]);
            let mut runner = board.build();
            runner.cast(wheel).commit();
            runner.pass_both_players();
            runner
                .act(GameAction::ChooseOption {
                    choice: chosen[0].to_owned(),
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
        },
        [&["0"], &["13"]],
    );
}

/// P0 with Basalt Monolith ("{T}: Add {C}{C}{C}." and "{3}: Untap this
/// artifact.") on the battlefield, `hand` in hand and `library` in its library,
/// against two open Islands and three cards. Every seat's deck list is known,
/// as a host that loads decks makes it (CR 401.1).
fn combo_board(db: &CardDatabase, hand: &[&str], library: &[&str]) -> GameState {
    let mut board = Board::new(db);
    board
        .put(P0, Zone::Battlefield, &["Basalt Monolith"])
        .put(P0, Zone::Battlefield, &["Island"; 5])
        .put(P0, Zone::Hand, hand)
        .put(P0, Zone::Library, library)
        .put(P1, Zone::Battlefield, &["Island"; 2])
        .put(P1, Zone::Hand, &["Island"; 3])
        .put(P1, Zone::Library, &["Counterspell"; 4])
        .put(P1, Zone::Library, &["Island"; 16]);
    let mut state = board.build().state().clone();
    state.loop_detection = LoopDetectionMode::Interactive;
    for player in [P0, P1] {
        let mut counts: std::collections::BTreeMap<String, u32> = Default::default();
        for card in state.objects.values().filter(|card| card.owner == player) {
            *counts.entry(card.name.clone()).or_default() += 1;
        }
        let list: Vec<DeckEntry> = counts
            .into_iter()
            .map(|(name, count)| DeckEntry {
                card: db.get_face_by_name(&name).expect("a real card").clone(),
                count,
            })
            .collect();
        let list = Arc::new(list);
        state.deck_pools.retain(|pool| pool.player != player);
        state.deck_pools.push(PlayerDeckPool {
            player,
            registered_main: Arc::clone(&list),
            current_main: list,
            ..PlayerDeckPool::default()
        });
    }
    state
}

/// A session whose P0 deck holds the Basalt Monolith + Power Artifact combo.
fn combo_session(state: &GameState) -> Arc<AiSession> {
    Arc::new(AiSession::from_game(state).with_combos(
        P0,
        vec![CatalogCombo {
            id: "monolith".to_owned(),
            cards: vec!["Basalt Monolith".to_owned(), "Power Artifact".to_owned()],
        }],
    ))
}

/// A combo in the seat's hand and on its board, played out to the win: every
/// decision on the way (rehearsing the combo, finding the line, playing its
/// steps) is the same whatever the opponent holds and however the seat's library
/// lies. The opponent answers nothing, so nothing hidden comes to light.
#[test]
fn a_combo_is_played_out_alike_whatever_is_hidden() {
    let db = card_db();
    let config = measured(AiDifficulty::Medium, 2);
    let state = combo_board(
        &db,
        &["Power Artifact", "Walking Ballista"],
        &[
            "Island",
            "Opt",
            "Counterspell",
            "Grizzly Bears",
            "Brainstorm",
        ],
    );
    let sessions = [combo_session(&state), combo_session(&state)];
    let mut games = [
        GameRunner::from_state(state.clone()),
        GameRunner::from_state(twin(&state, P0, 0)),
    ];
    let hidden = |game: &GameRunner| -> Vec<String> {
        let state = game.state();
        let held = state.players[1].hand.iter();
        held.chain(state.library_of(P0))
            .map(|id| state.objects[id].name.clone())
            .collect()
    };
    assert_ne!(hidden(&games[0]), hidden(&games[1]), "reach: other cards");
    for taken in 0..200 {
        if let WaitingFor::GameOver { winner } = games[0].state().waiting_for {
            assert_eq!(winner, Some(P0), "the combo wins");
            assert!(taken > 0);
            return;
        }
        let action = match games[0].state().waiting_for {
            WaitingFor::RespondToShortcut { player: P1, .. } => GameAction::RespondToShortcut {
                response: ShortcutResponse::Accept,
            },
            WaitingFor::Priority { player: P1 } => GameAction::PassPriority,
            _ => {
                let [one, other] = [0, 1]
                    .map(|game| decision_with(games[game].state(), P0, &config, &sessions[game]));
                assert_eq!(one, other, "action {taken}");
                one.0.expect("P0 owes a decision")
            }
        };
        for game in &mut games {
            game.act(action.clone())
                .unwrap_or_else(|error| panic!("action {taken}, {action:?}: {error}"));
        }
    }
    panic!("the combo did not win in 200 actions");
}

/// A combo whose missing half is in the seat's library, with card draw in hand:
/// whether the next cards hold it is hidden (CR 401.2), so the seat decides
/// alike with it on top and at the bottom.
#[test]
fn a_combo_seat_does_not_read_where_its_missing_piece_lies() {
    let db = card_db();
    let config = measured(AiDifficulty::Medium, 2);
    let mut library = vec!["Power Artifact"];
    library.extend(["Island"; 9]);
    let on_top = combo_board(&db, &["Brainstorm", "Walking Ballista"], &library);
    let mut at_the_bottom = on_top.clone();
    let order = on_top.library_of(P0).iter().rev().copied().collect();
    *at_the_bottom.library_of_mut(P0) = order;
    let top_card = |state: &GameState| state.objects[&state.library_of(P0)[0]].name.clone();
    assert_eq!(
        [&on_top, &at_the_bottom].map(top_card),
        ["Power Artifact", "Island"]
    );
    let [one, other] = [&on_top, &at_the_bottom]
        .map(|state| decision_with(state, P0, &config, &combo_session(state)));
    assert!(one.0.is_some(), "the seat owes a decision");
    assert_eq!(one, other);
}
