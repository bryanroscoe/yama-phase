//! Combo-execution bench: given an assembled combo of real cards, does the AI win with it?
//!
//! Each case puts a known combo's pieces where a player would have them (battlefield, or a
//! payoff in hand), opens the engine's loop detector (CR 732.2a, `LoopDetectionMode::Interactive`)
//! and lets the AI seats play P0's turn. The bench records whether P0 won, whether the engine
//! offered a loop shortcut, and what the seat did with it.
//!
//! The cases cover the shapes a combo takes:
//!
//! - a loop that kills by itself (Heliod + Walking Ballista),
//! - a loop that only makes a resource, beside a payoff that turns it into a win
//!   (Basalt Monolith + Power Artifact with Walking Ballista in hand),
//! - a loop whose every cycle makes a new object (Kiki-Jiki + Felidar Guardian),
//! - a two-card win with no loop (Thassa's Oracle + Demonic Consultation),
//! - a mandatory drain the seat only has to start (Exquisite Blood + Sanguine Bond).
//!
//! `#[ignore]`: this is a measurement, not a gate. It prints one row per case and difficulty.
//! Run it with
//! `cargo test -p phase-ai --test combo_execution -- --ignored --nocapture`.

// `AiSession` is `Send + Sync` (a compile-time assertion in `session.rs` holds that);
// the pinned nightly Clippy still reports `Arc::new(session)` here as non-`Send`.
#![allow(clippy::arc_with_non_send_sync)]

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::{Arc, OnceLock};

use engine::ai_support::AiDecisionContract;
use engine::analysis::ability_graph::AxisKey;
use engine::analysis::loop_check::ShortcutResponse;
use engine::analysis::{CounterClass, ObjectClass};
use engine::analysis::{IterationCount, WinKind};
use engine::database::card_db::CardDbHandle;
use engine::database::CardDatabase;
use engine::game::bracket_estimate::{effective_tier, CommanderBracketTier};
use engine::game::deck_loading::DeckEntry;
use engine::game::game_object::GameObject;
use engine::game::scenario::{GameRunner, GameScenario, P0, P1};
use engine::game::scenario_db::GameScenarioDbExt;
use engine::types::ability::{ChoiceType, TargetRef};
use engine::types::actions::{GameAction, MulliganChoice};
use engine::types::card::CardFace;
use engine::types::counter::CounterType;
use engine::types::events::GameEvent;
use engine::types::game_state::{
    CastPaymentMode, GameState, LoopDetectionMode, MulliganBottomEntry, MulliganDecisionEntry,
    MulliganDecisionPhase, OpeningHandBottomReason, PendingMulliganAction, PlayerDeckPool,
    WaitingFor,
};
use engine::types::identifiers::ObjectId;
use engine::types::phase::Phase;
use engine::types::player::PlayerId;
use engine::types::zones::Zone;
use phase_ai::auto_play::run_ai_action;
use phase_ai::choose_action_with_issued_contract;
use phase_ai::combo::{combo_work_due, rehearse, CatalogCombo, Rehearsal};
use phase_ai::config::{create_config_for_players, AiDifficulty, Platform};
use phase_ai::features::DeckFeatures;
use phase_ai::session::AiSession;
use rand::rngs::SmallRng;
use rand::SeedableRng;

/// Actions the two seats may take in the one turn before the bench gives up.
const MAX_ACTIONS: usize = 400;

/// The seed every row plays with.
const SEED: u64 = 7;

/// The opponent's life: Commander's starting total, so no case is won by ordinary damage.
const OPPONENT_LIFE: i32 = 40;

fn integration_card_db() -> CardDatabase {
    CardDatabase::from_integration_fixture_cached().expect("integration fixture should load")
}

/// The integration fixture as a game's card database, as a host attaches it to the games it
/// builds (`GameState::card_db`).
fn card_db_handle() -> CardDbHandle {
    static DB: OnceLock<Arc<CardDatabase>> = OnceLock::new();
    CardDbHandle::new(Arc::clone(
        DB.get_or_init(|| Arc::new(integration_card_db())),
    ))
}

/// A board under construction: P0 to act in the first main phase, both libraries stocked.
struct Board<'a> {
    scenario: GameScenario,
    db: &'a CardDatabase,
    attachments: Vec<(ObjectId, ObjectId)>,
    /// Register each seat's deck list as a deck-loading host does ([`register_deck_lists`]).
    deck_lists: bool,
    /// Attach the card database, as a host does ([`card_db_handle`]).
    card_database: bool,
}

impl<'a> Board<'a> {
    fn new(db: &'a CardDatabase) -> Self {
        Self::for_players(db, 2)
    }

    /// A board for `players` seats, each at Commander's starting life.
    fn for_players(db: &'a CardDatabase, players: u8) -> Self {
        Self::with_p0_library(db, players, &["Wastes"; 30])
    }

    /// A board whose P0 library holds `p0_library`, top first, and every other seat's 30
    /// Wastes.
    fn with_p0_library(db: &'a CardDatabase, players: u8, p0_library: &[&str]) -> Self {
        let mut scenario = if players == 2 {
            GameScenario::new()
        } else {
            GameScenario::new_n_player(players, SEED)
        };
        scenario.at_phase(Phase::PreCombatMain);
        for seat in (0..players).map(PlayerId) {
            scenario.with_life(seat, OPPONENT_LIFE);
            if seat == P0 {
                scenario.with_library_top(seat, p0_library);
            } else {
                scenario.with_library_top(seat, &["Wastes"; 30]);
            }
        }
        Board {
            scenario,
            db,
            attachments: Vec::new(),
            deck_lists: false,
            card_database: false,
        }
    }

    /// A two-player board whose P0 library holds the real cards `p0_library`, top first
    /// (CR 401.2: the library is a single face-down pile; `library[0]` is its top).
    /// `with_p0_library` stages
    /// named placeholders, which a decision that reads a card's characteristics cannot use.
    fn with_real_p0_library(db: &'a CardDatabase, p0_library: &[&str]) -> Self {
        let mut board = Self::with_p0_library(db, 2, &[]);
        for card in p0_library {
            board.library(card);
        }
        board
    }

    fn battlefield(&mut self, name: &str) -> ObjectId {
        self.scenario
            .add_real_card(P0, name, Zone::Battlefield, self.db)
    }

    fn hand(&mut self, name: &str) -> ObjectId {
        self.scenario.add_real_card(P0, name, Zone::Hand, self.db)
    }

    fn library(&mut self, name: &str) -> ObjectId {
        self.scenario
            .add_real_card(P0, name, Zone::Library, self.db)
    }

    fn lands(&mut self, name: &str, count: usize) {
        for _ in 0..count {
            self.battlefield(name);
        }
    }

    fn attach(&mut self, attachment: ObjectId, host: ObjectId) {
        self.attachments.push((attachment, host));
    }

    fn build(self) -> GameState {
        self.runner().state().clone()
    }

    /// The built game, as a runner a test can drive by hand.
    /// The built game registers each seat's deck list, so the seat can infer what may still
    /// be in its library (CR 401.1).
    fn knows_its_deck(&mut self) {
        self.deck_lists = true;
    }

    /// The built game has the card database attached, so the seat can read every face of a
    /// card on its deck list.
    fn reads_the_card_database(&mut self) {
        self.card_database = true;
    }

    fn runner(self) -> GameRunner {
        let mut runner = self.scenario.build();
        let state = runner.state_mut();
        if self.deck_lists {
            register_deck_lists(state, self.db);
        }
        if self.card_database {
            state.card_db = Some(card_db_handle());
        }
        state.active_player = P0;
        state.priority_player = P0;
        // CR 201.4: the open card-name domain, seeded from the card database as every live
        // host seeds it (Yama's `play`, `server-core`, `engine-wasm`).
        state.all_card_names = self.db.card_names();
        for (attachment, host) in self.attachments {
            engine::game::effects::attach::attach_to(state, attachment, host);
        }
        runner
    }
}

/// CR 401.1: register every seat's deck list as a deck-loading host does
/// (`deck_loading::load_decks`), for a board built card by card: one entry per name of the
/// cards the seat owns, with the database's printed face. The AI infers what may still be in a
/// library from this list, so a board where a combo card is still to be found needs it.
fn register_deck_lists(state: &mut GameState, db: &CardDatabase) {
    let players: Vec<PlayerId> = state.players.iter().map(|player| player.id).collect();
    for player in players {
        let mut counts: std::collections::BTreeMap<String, u32> = Default::default();
        for object in state.objects.values() {
            if object.owner == player && !object.is_token && !object.is_copy {
                *counts.entry(object.name.clone()).or_default() += 1;
            }
        }
        let main: Vec<DeckEntry> = counts
            .into_iter()
            .map(|(name, count)| DeckEntry {
                card: db
                    .get_face_by_name(&name)
                    .cloned()
                    .unwrap_or_else(|| CardFace {
                        name,
                        ..CardFace::default()
                    }),
                count,
            })
            .collect();
        let main = Arc::new(main);
        state.deck_pools.retain(|pool| pool.player != player);
        state.deck_pools.push(PlayerDeckPool {
            player,
            registered_main: Arc::clone(&main),
            current_main: main,
            ..PlayerDeckPool::default()
        });
    }
}

/// Heliod, Sun-Crowned ("Whenever you gain life, put a +1/+1 counter on target creature or
/// enchantment you control." and "{1}{W}: Another target creature gains lifelink until end of
/// turn.") with Walking Ballista ("Remove a +1/+1 counter from this creature: It deals 1 damage
/// to any target."). The loop deals the damage itself.
fn heliod_ballista(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Heliod, Sun-Crowned");
    let ballista = board.battlefield("Walking Ballista");
    board
        .scenario
        .with_counter(ballista, CounterType::Plus1Plus1, 2);
    board.lands("Plains", 4);
    board.build()
}

/// Basalt Monolith ("{T}: Add {C}{C}{C}." and "{3}: Untap this artifact.") under Power Artifact
/// (its activated abilities cost {2} less) nets two colorless mana a cycle. Walking Ballista
/// ({X}{X}) in hand is the payoff that spends it.
fn basalt_power_artifact_ballista(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    let monolith = board.battlefield("Basalt Monolith");
    let artifact = board.battlefield("Power Artifact");
    board.attach(artifact, monolith);
    board.hand("Walking Ballista");
    board.lands("Island", 2);
    board.build()
}

/// Devoted Druid ("{T}: Add {G}." and "Put a -1/-1 counter on this creature: Untap this
/// creature.") beside Vizier of Remedies (one fewer -1/-1 counter is put on creatures you
/// control) untaps for free. Walking Ballista in hand is the payoff.
fn druid_vizier_ballista(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Devoted Druid");
    board.battlefield("Vizier of Remedies");
    board.hand("Walking Ballista");
    board.lands("Forest", 2);
    board.build()
}

/// Food Chain ("Exile a creature you control: Add X mana of any one color, where X is 1 plus the
/// exiled creature's mana value. Spend this mana only to cast creature spells.") with Eternal
/// Scourge ("You may cast this card from exile.") nets creature-only mana. Walking Ballista in
/// hand is a creature spell that spends it.
fn food_chain_scourge_ballista(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Food Chain");
    board.battlefield("Eternal Scourge");
    board.hand("Walking Ballista");
    board.lands("Forest", 2);
    board.build()
}

/// Kiki-Jiki, Mirror Breaker ("{T}: Create a token that's a copy of target nonlegendary creature
/// you control, except it has haste. Sacrifice it at the beginning of the next end step.") with
/// Felidar Guardian ("When this creature enters, you may exile another target permanent you
/// control, then return that card to the battlefield under its owner's control."). Every cycle
/// makes a hasty token; the win is the attack that follows.
fn kiki_felidar(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Kiki-Jiki, Mirror Breaker");
    board.battlefield("Felidar Guardian");
    board.lands("Mountain", 2);
    board.build()
}

/// Kiki-Jiki, Mirror Breaker with Zealous Conscripts ("Haste / When this creature enters, gain
/// control of target permanent until end of turn. Untap that permanent. It gains haste until end of
/// turn."). Each hasty 3/3 token untaps Kiki-Jiki.
fn kiki_conscripts(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Kiki-Jiki, Mirror Breaker");
    board.battlefield("Zealous Conscripts");
    board.lands("Mountain", 2);
    board.build()
}

/// Kiki-Jiki, Mirror Breaker with Restoration Angel in hand ("Flash / Flying / When this creature
/// enters, you may exile target non-Angel creature you control, then return that card to the
/// battlefield under your control."), and the mana to cast it. Each hasty 3/4 flying token blinks
/// Kiki-Jiki back untapped.
fn kiki_restoration_angel(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Kiki-Jiki, Mirror Breaker");
    board.hand("Restoration Angel");
    board.lands("Plains", 1);
    board.lands("Mountain", 3);
    board.build()
}

/// Kiki-Jiki, Mirror Breaker with Deceiver Exarch ("When this creature enters, choose one — •
/// Untap target permanent you control. • Tap target permanent an opponent controls."). Each hasty
/// 1/4 token untaps Kiki-Jiki.
fn kiki_exarch(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Kiki-Jiki, Mirror Breaker");
    board.battlefield("Deceiver Exarch");
    board.lands("Mountain", 2);
    board.build()
}

/// Pestermite ("Flash / Flying / When this creature enters, you may tap or untap target
/// permanent.") with Splinter Twin in hand ("Enchanted creature has "{T}: Create a token that's a
/// copy of this creature, except it has haste. Exile that token at the beginning of the next end
/// step.""), and the mana to cast it. Each hasty 2/1 flying token untaps the Pestermite.
fn twin_pestermite(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Pestermite");
    board.hand("Splinter Twin");
    board.lands("Mountain", 4);
    board.build()
}

/// Mikaeus, the Unhallowed (other non-Human creatures you control get +1/+1 and have undying)
/// with Triskelion (enters with three +1/+1 counters; "Remove a +1/+1 counter from this
/// creature: It deals 1 damage to any target."). Triskelion shoots the opponent, kills itself
/// and returns.
fn mikaeus_triskelion(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Mikaeus, the Unhallowed");
    board.battlefield("Triskelion");
    board.lands("Swamp", 2);
    board.build()
}

/// Phyrexian Altar ("Sacrifice a creature: Add one mana of any color.") sacrificing Gravecrawler
/// (cast from the graveyard while you control a Zombie) beside Walking Corpse, while Blood
/// Artist drains a player for each death.
fn altar_gravecrawler_blood_artist(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Phyrexian Altar");
    board.battlefield("Blood Artist");
    board.battlefield("Walking Corpse");
    board.battlefield("Gravecrawler");
    board.lands("Swamp", 2);
    board.build()
}

/// Basalt Monolith under Power Artifact makes colorless mana without bound, and Walking Ballista
/// is already on the battlefield with one +1/+1 counter: its "{4}: Put a +1/+1 counter on this
/// creature." spends the mana and "Remove a +1/+1 counter from this creature: It deals 1 damage
/// to any target." the counters. The catalog names the loop, not the payoff.
fn basalt_power_artifact_ballista_in_play(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    let monolith = board.battlefield("Basalt Monolith");
    let artifact = board.battlefield("Power Artifact");
    board.attach(artifact, monolith);
    let ballista = board.battlefield("Walking Ballista");
    board
        .scenario
        .with_counter(ballista, CounterType::Plus1Plus1, 1);
    board.lands("Island", 2);
    board.build()
}

/// Phyrexian Altar sacrificing Gravecrawler beside Walking Corpse, with Zulaport Cutthroat
/// ("Whenever this creature or another creature you control dies, each opponent loses 1 life and
/// you gain 1 life.") already on the battlefield. The catalog names the loop, not the payoff.
fn altar_gravecrawler_zulaport_in_play(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Phyrexian Altar");
    board.battlefield("Zulaport Cutthroat");
    board.battlefield("Walking Corpse");
    board.battlefield("Gravecrawler");
    board.lands("Swamp", 2);
    board.build()
}

/// Thassa's Oracle ("When this creature enters, look at the top X cards of your library, where
/// X is your devotion to blue. … If X is greater than or equal to the number of cards in your
/// library, you win the game.") with Demonic Consultation, which exiles the library. No loop.
fn oracle_consultation(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.hand("Thassa's Oracle");
    board.hand("Demonic Consultation");
    board.lands("Island", 2);
    board.lands("Swamp", 1);
    board.build()
}

/// Thirty different names, so a Tainted Pact exiles the whole library before it exiles two cards
/// with the same name.
const DISTINCT_LIBRARY: [&str; 30] = [
    "Library Card 01",
    "Library Card 02",
    "Library Card 03",
    "Library Card 04",
    "Library Card 05",
    "Library Card 06",
    "Library Card 07",
    "Library Card 08",
    "Library Card 09",
    "Library Card 10",
    "Library Card 11",
    "Library Card 12",
    "Library Card 13",
    "Library Card 14",
    "Library Card 15",
    "Library Card 16",
    "Library Card 17",
    "Library Card 18",
    "Library Card 19",
    "Library Card 20",
    "Library Card 21",
    "Library Card 22",
    "Library Card 23",
    "Library Card 24",
    "Library Card 25",
    "Library Card 26",
    "Library Card 27",
    "Library Card 28",
    "Library Card 29",
    "Library Card 30",
];

/// Thassa's Oracle with Tainted Pact ("Exile the top card of your library. You may put that
/// card into your hand unless it has the same name as another card exiled this way. Repeat this
/// process until you put a card into your hand or you exile two cards with the same name,
/// whichever comes first."), over a library of distinct names, the seat's deck list registered
/// (CR 401.1). The list shows no two cards of the library share a name, so the walk's answers
/// rest on no hidden order (CR 401.2): decline each card but the last, take that one. A third
/// Island leaves the Oracle its {U}{U} whichever land pays the Pact's generic mana.
fn oracle_tainted_pact(db: &CardDatabase) -> GameState {
    let mut board = Board::with_p0_library(db, 2, &DISTINCT_LIBRARY);
    board.hand("Thassa's Oracle");
    board.hand("Tainted Pact");
    board.lands("Island", 3);
    board.lands("Swamp", 2);
    board.knows_its_deck();
    board.reads_the_card_database();
    board.build()
}

/// Exquisite Blood ("Whenever an opponent loses life, you gain that much life.") with Sanguine
/// Bond ("Whenever you gain life, target opponent loses that much life."). The loop is
/// mandatory once any life changes; Grizzly Bears attacking an empty board starts it.
fn exquisite_blood_sanguine_bond(db: &CardDatabase) -> GameState {
    let mut board = Board::new(db);
    board.battlefield("Exquisite Blood");
    board.battlefield("Sanguine Bond");
    board.battlefield("Grizzly Bears");
    board.lands("Swamp", 2);
    board.build()
}

type BoardFn = fn(&CardDatabase) -> GameState;

/// A case: its label, its board, and the cards a combo catalog would name for it (the
/// pieces and, where the loop only makes a resource, the payoff).
struct Case {
    name: &'static str,
    board: BoardFn,
    pieces: &'static [&'static str],
}

const CASES: &[Case] = &[
    Case {
        name: "heliod + ballista",
        board: heliod_ballista,
        pieces: &["Heliod, Sun-Crowned", "Walking Ballista"],
    },
    Case {
        name: "basalt + power artifact, ballista in hand",
        board: basalt_power_artifact_ballista,
        pieces: &["Basalt Monolith", "Power Artifact", "Walking Ballista"],
    },
    Case {
        name: "druid + vizier, ballista in hand",
        board: druid_vizier_ballista,
        pieces: &["Devoted Druid", "Vizier of Remedies", "Walking Ballista"],
    },
    Case {
        name: "food chain + scourge, ballista in hand",
        board: food_chain_scourge_ballista,
        pieces: &["Food Chain", "Eternal Scourge", "Walking Ballista"],
    },
    Case {
        name: "kiki-jiki + felidar guardian",
        board: kiki_felidar,
        pieces: &["Kiki-Jiki, Mirror Breaker", "Felidar Guardian"],
    },
    Case {
        name: "kiki-jiki + zealous conscripts",
        board: kiki_conscripts,
        pieces: &["Kiki-Jiki, Mirror Breaker", "Zealous Conscripts"],
    },
    Case {
        name: "kiki-jiki + restoration angel in hand",
        board: kiki_restoration_angel,
        pieces: &["Kiki-Jiki, Mirror Breaker", "Restoration Angel"],
    },
    Case {
        name: "kiki-jiki + deceiver exarch",
        board: kiki_exarch,
        pieces: &["Kiki-Jiki, Mirror Breaker", "Deceiver Exarch"],
    },
    Case {
        name: "splinter twin in hand + pestermite",
        board: twin_pestermite,
        pieces: &["Splinter Twin", "Pestermite"],
    },
    Case {
        name: "mikaeus + triskelion",
        board: mikaeus_triskelion,
        pieces: &["Mikaeus, the Unhallowed", "Triskelion"],
    },
    Case {
        name: "altar + gravecrawler + blood artist",
        board: altar_gravecrawler_blood_artist,
        pieces: &["Phyrexian Altar", "Gravecrawler", "Blood Artist"],
    },
    Case {
        name: "basalt + power artifact, ballista in play (payoff not catalogued)",
        board: basalt_power_artifact_ballista_in_play,
        pieces: &["Basalt Monolith", "Power Artifact"],
    },
    Case {
        name: "altar + gravecrawler, zulaport in play (payoff not catalogued)",
        board: altar_gravecrawler_zulaport_in_play,
        pieces: &["Phyrexian Altar", "Gravecrawler", "Walking Corpse"],
    },
    Case {
        name: "thassa's oracle + consultation",
        board: oracle_consultation,
        pieces: &["Thassa's Oracle", "Demonic Consultation"],
    },
    Case {
        name: "thassa's oracle + tainted pact",
        board: oracle_tainted_pact,
        pieces: &["Thassa's Oracle", "Tainted Pact"],
    },
    Case {
        name: "exquisite blood + sanguine bond",
        board: exquisite_blood_sanguine_bond,
        pieces: &["Exquisite Blood", "Sanguine Bond", "Grizzly Bears"],
    },
];

const DIFFICULTIES: &[AiDifficulty] = &[
    AiDifficulty::Easy,
    AiDifficulty::Medium,
    AiDifficulty::Hard,
    AiDifficulty::CEDH,
];

/// What one turn of play came to.
struct Report {
    outcome: String,
    actions: usize,
    offers: usize,
    /// What each offer stated, in the order the engine made them.
    offered: Vec<String>,
    declared: usize,
    declined: usize,
    opponent_life: i32,
    /// Both seats' actions other than passes, in order, with runs of the same action counted.
    line: Vec<(String, usize)>,
    /// The names P0 chose at card-name prompts, in order.
    named: Vec<String>,
    /// Of those, the names a certified combo line handed out.
    line_named: Vec<String>,
    /// The cards left in P0's library when play stopped.
    p0_library: usize,
}

fn object_name(state: &GameState, id: ObjectId) -> String {
    state
        .objects
        .get(&id)
        .map(|object| object.name.clone())
        .unwrap_or_else(|| format!("{id:?}"))
}

/// A short label for an action, read against the state it was taken from.
fn label(state: &GameState, action: &GameAction) -> Option<String> {
    Some(match action {
        GameAction::PassPriority => return None,
        GameAction::ActivateAbility {
            source_id,
            ability_index,
            ..
        } => format!(
            "activate {}#{ability_index}",
            object_name(state, *source_id)
        ),
        GameAction::CastSpell { object_id, .. } => {
            format!("cast {}", object_name(state, *object_id))
        }
        GameAction::DeclareShortcut { count, .. } => format!("declare {count:?}"),
        GameAction::DeclineShortcut => "decline".to_string(),
        other => {
            let text = format!("{other:?}");
            text.chars().take(48).collect()
        }
    })
}

/// Let the AI seats play P0's turn. `catalogued` is the combo P0's session is told its deck
/// holds, by card name; empty leaves the session without a catalog.
fn play_turn(
    state: GameState,
    difficulty: AiDifficulty,
    loops: LoopDetectionMode,
    catalogued: &[&str],
) -> Report {
    play_turn_rehearsed(state, difficulty, loops, catalogued, None)
}

/// [`play_turn`], P0's session holding `rehearsed` for the catalogued combo, as a host that
/// keeps the results of [`rehearse`] for a deck gives it.
fn play_turn_rehearsed(
    mut state: GameState,
    difficulty: AiDifficulty,
    loops: LoopDetectionMode,
    catalogued: &[&str],
    rehearsed: Option<Rehearsal>,
) -> Report {
    state.loop_detection = loops;
    let turn = state.turn_number;
    let ai_players: HashSet<PlayerId> = state.players.iter().map(|seat| seat.id).collect();
    // Measurement mode: search is bounded by nodes and depth, never the clock, so a row is a
    // function of the build and the seed.
    let seats = u8::try_from(ai_players.len()).expect("a table of a few seats");
    let config =
        create_config_for_players(difficulty, Platform::Native, seats).into_measurement(SEED);
    let ai_configs: HashMap<PlayerId, _> = ai_players
        .iter()
        .map(|seat| (*seat, config.clone()))
        .collect();
    if difficulty == AiDifficulty::CEDH {
        // The combo policy reads the deck's declared bracket, not the difficulty. Declare
        // P0's deck cEDH for this row so the row measures that policy too.
        let entry = DeckEntry {
            card: CardFace::default(),
            count: 1,
        };
        // A deck list the board registered is kept; only its bracket is declared.
        for (player, bracket_tier) in [
            (P0, CommanderBracketTier::Cedh),
            (P1, CommanderBracketTier::Core),
        ] {
            match state
                .deck_pools
                .iter_mut()
                .find(|pool| pool.player == player)
            {
                Some(pool) => pool.bracket_tier = Some(bracket_tier),
                None => state.deck_pools.push(PlayerDeckPool {
                    player,
                    current_main: Arc::new(vec![entry.clone()]),
                    bracket_tier: Some(bracket_tier),
                    ..PlayerDeckPool::default()
                }),
            }
        }
    }
    let mut session = AiSession::from_game(&state);
    if !catalogued.is_empty() {
        session = session.with_combos(
            P0,
            vec![CatalogCombo {
                id: "bench".to_string(),
                cards: catalogued.iter().map(|card| card.to_string()).collect(),
            }],
        );
    }
    if let Some(rehearsed) = rehearsed {
        session = session.with_rehearsals(P0, [("bench".to_string(), rehearsed)]);
    }
    let session = Arc::new(session);
    let mut rng = SmallRng::seed_from_u64(SEED);

    let mut report = Report {
        outcome: String::new(),
        actions: 0,
        offers: 0,
        offered: Vec::new(),
        declared: 0,
        declined: 0,
        opponent_life: OPPONENT_LIFE,
        line: Vec::new(),
        named: Vec::new(),
        line_named: Vec::new(),
        p0_library: 0,
    };
    loop {
        if let WaitingFor::GameOver { winner } = &state.waiting_for {
            report.outcome = match winner {
                Some(player) if *player == P0 => "WON".to_string(),
                Some(_) => "lost".to_string(),
                None => "draw".to_string(),
            };
            break;
        }
        if state.turn_number > turn {
            report.outcome = "turn ended".to_string();
            break;
        }
        if report.actions >= MAX_ACTIONS {
            report.outcome = "action cap".to_string();
            break;
        }
        if let WaitingFor::LoopShortcut {
            predicted_winner,
            certificate,
            schema,
            ..
        } = &state.waiting_for
        {
            report.offers += 1;
            report.offered.push(format!(
                "winner {predicted_winner:?}, win {:?} at {:?}, suggests {:?}, bound {:?}, capacity {}, unbounded {:?}",
                certificate.win_kind,
                certificate.win_kind_at,
                schema.iteration_count,
                schema.repetition_bound,
                schema.deliverable_capacity,
                certificate.unbounded,
            ));
        }
        let before = state.clone();
        let line_steps = session.certified_steps_issued(P0);
        match run_ai_action(&mut state, &ai_players, &ai_configs, &mut rng, &session) {
            ControlFlow::Continue(result) => {
                report.actions += 1;
                match &result.action {
                    GameAction::DeclareShortcut { .. } => report.declared += 1,
                    GameAction::DeclineShortcut => report.declined += 1,
                    GameAction::ChooseOption { choice }
                        if matches!(
                            &before.waiting_for,
                            WaitingFor::NamedChoice {
                                player: P0,
                                choice_type: ChoiceType::CardName { .. },
                                ..
                            }
                        ) =>
                    {
                        report.named.push(choice.clone());
                        let from_line = session
                            .certified_steps_issued(P0)
                            .is_some_and(|issued| line_steps.is_none_or(|before| issued > before));
                        if from_line {
                            report.line_named.push(choice.clone());
                        }
                    }
                    _ => {}
                }
                if let Some(text) = label(&before, &result.action) {
                    match report.line.last_mut() {
                        Some((last, count)) if *last == text => *count += 1,
                        _ => report.line.push((text, 1)),
                    }
                }
            }
            ControlFlow::Break(stop) => {
                report.outcome = format!("stopped: {stop:?}").chars().take(80).collect();
                break;
            }
        }
    }
    report.p0_library = state.library_of(P0).len();
    report.opponent_life = state
        .players
        .iter()
        .find(|player| player.id == P1)
        .map_or(0, |player| player.life);
    report
}

/// The candidate cycles the engine's static ability graph names among P0's cards outside the
/// library: each cycle as its member cards and the axes it would drive up.
fn candidate_cycle_summary(state: &GameState) -> Vec<String> {
    use engine::analysis::ability_graph::{candidate_cycles_from_sources, AbilitySource};
    let objects: Vec<_> = state
        .objects
        .values()
        .filter(|object| object.controller == P0 && object.zone != Zone::Library)
        .collect();
    let sources: Vec<AbilitySource<'_>> = objects
        .iter()
        .map(|object| AbilitySource {
            mana_cost: &object.base_mana_cost,
            card_type: &object.base_card_types,
            abilities: &object.base_abilities,
            triggers: &object.base_trigger_definitions,
            replacements: &object.base_replacement_definitions,
            statics: &object.base_static_definitions,
        })
        .collect();
    candidate_cycles_from_sources(&sources)
        .iter()
        .map(|cycle| {
            let mut members: Vec<String> = cycle
                .members
                .iter()
                .map(|origin| format!("{}/{:?}", objects[origin.source].name, origin.slot))
                .collect();
            members.sort();
            members.dedup();
            format!("{} -> {:?}", members.join(" + "), cycle.unbounded)
        })
        .collect()
}

#[test]
#[ignore = "measurement, not a gate: prints one row per case and difficulty"]
fn assembled_combos_played_by_the_ai() {
    print_bench(false);
}

/// The same bench with each case's cards given to P0's session as a catalogued combo.
#[test]
#[ignore = "measurement, not a gate: prints one row per case and difficulty"]
fn assembled_combos_played_by_the_ai_with_a_catalog() {
    print_bench(true);
}

fn print_bench(with_catalog: bool) {
    // `RUST_LOG=phase_ai::combo=debug` prints each line search pass with the work it spent by
    // kind of decision.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    let db = integration_card_db();
    let mut won = 0usize;
    let mut total = 0usize;
    let only = std::env::var("COMBO_ONLY").ok();
    for case in CASES {
        if only.as_ref().is_some_and(|want| !case.name.contains(want)) {
            continue;
        }
        let (name, board) = (case.name, case.board);
        println!("\n== {name}");
        for cycle in candidate_cycle_summary(&board(&db)) {
            println!("  cycle: {cycle}");
        }
        for difficulty in DIFFICULTIES {
            let catalogued: &[&str] = if with_catalog { case.pieces } else { &[] };
            let report = play_turn(
                board(&db),
                *difficulty,
                LoopDetectionMode::Interactive,
                catalogued,
            );
            total += 1;
            if report.outcome == "WON" {
                won += 1;
            }
            let line: Vec<String> = report
                .line
                .iter()
                .take(14)
                .map(|(text, count)| {
                    if *count > 1 {
                        format!("{text} x{count}")
                    } else {
                        text.clone()
                    }
                })
                .collect();
            let more = if report.line.len() > 14 { ", …" } else { "" };
            println!(
                "{difficulty:?}: {} | opponent {} | {} actions | offers {} declared {} declined {}\n    {}{more}",
                report.outcome,
                report.opponent_life,
                report.actions,
                report.offers,
                report.declared,
                report.declined,
                line.join(", "),
            );
            for offer in &report.offered {
                println!("    offer: {offer}");
            }
        }
    }
    println!("\nwon {won} of {total}");
}

// ---------------------------------------------------------------------------------------------
// Gates: a seat told its deck holds a combo wins with it once the pieces are assembled.
// ---------------------------------------------------------------------------------------------

fn case(name: &str) -> &'static Case {
    CASES
        .iter()
        .find(|case| case.name == name)
        .expect("a bench case by that name")
}

/// A loop that deals the damage itself, at every searching and non-searching difficulty the
/// lab runs.
#[test]
fn a_seat_wins_with_a_catalogued_damage_loop() {
    let db = integration_card_db();
    let heliod = case("heliod + ballista");
    for difficulty in [AiDifficulty::Easy, AiDifficulty::Medium, AiDifficulty::Hard] {
        let report = play_turn(
            (heliod.board)(&db),
            difficulty,
            LoopDetectionMode::Interactive,
            heliod.pieces,
        );
        assert_eq!(report.outcome, "WON", "{difficulty:?}: {:?}", report.line);
    }
}

/// A loop that only makes mana, beside a payoff in hand: the seat makes the mana, casts the
/// payoff with it and wins. Three sources of the mana: an artifact that untaps itself, a
/// creature that untaps itself, and a creature exiled and cast again.
#[test]
fn a_seat_wins_with_a_catalogued_mana_loop_and_its_payoff() {
    let db = integration_card_db();
    for name in [
        "food chain + scourge, ballista in hand",
        "basalt + power artifact, ballista in hand",
        "druid + vizier, ballista in hand",
    ] {
        let case = case(name);
        let report = play_turn(
            (case.board)(&db),
            AiDifficulty::Medium,
            LoopDetectionMode::Interactive,
            case.pieces,
        );
        assert_eq!(report.outcome, "WON", "{name}: {:?}", report.line);
    }
}

/// A catalog entry names the cards that make the loop, not what spends it. With the mana
/// loop catalogued and the payoff not named, the seat still finds the payoff in its hand:
/// a creature whose counters are its damage, or a sorcery with X in its cost.
#[test]
fn a_seat_finds_a_payoff_the_catalog_does_not_name() {
    let db = integration_card_db();
    for payoff in ["Walking Ballista", "Fireball"] {
        let mut board = Board::new(&db);
        let monolith = board.battlefield("Basalt Monolith");
        let artifact = board.battlefield("Power Artifact");
        board.attach(artifact, monolith);
        board.hand(payoff);
        board.hand("Grizzly Bears");
        board.lands("Mountain", 2);
        let report = play_turn(
            board.build(),
            AiDifficulty::Medium,
            LoopDetectionMode::Interactive,
            &["Basalt Monolith", "Power Artifact"],
        );
        assert_eq!(report.outcome, "WON", "{payoff}: {:?}", report.line);
    }
}

/// CR 104.2a: with three opponents the game is won only when all three are out. The loop is
/// offered against one opponent at a time, and the line carries on to the next.
#[test]
fn a_seat_wins_a_four_player_game_with_a_catalogued_damage_loop() {
    let db = integration_card_db();
    let mut board = Board::for_players(&db, 4);
    board.battlefield("Heliod, Sun-Crowned");
    let ballista = board.battlefield("Walking Ballista");
    board
        .scenario
        .with_counter(ballista, CounterType::Plus1Plus1, 2);
    board.lands("Plains", 4);
    let report = play_turn(
        board.build(),
        AiDifficulty::Medium,
        LoopDetectionMode::Interactive,
        &["Heliod, Sun-Crowned", "Walking Ballista"],
    );
    assert_eq!(report.outcome, "WON", "{:?}", report.line);
}

/// CR 104.2a + CR 732.2a: a mana loop with three opponents. Basalt Monolith under Power
/// Artifact makes the mana and Exsanguinate ("Each opponent loses X life.") spends it on the
/// whole table. The take is sized by the opponents' life (240 laps), and the search checks
/// whether it eliminates anyone before declaring it; that check's accepted take is the one
/// declared, not played a second time, so the search still has the budget for the payoff.
#[test]
fn a_seat_wins_a_four_player_game_with_a_catalogued_mana_loop_and_its_payoff() {
    let db = integration_card_db();
    let mut board = Board::for_players(&db, 4);
    let monolith = board.battlefield("Basalt Monolith");
    let artifact = board.battlefield("Power Artifact");
    board.attach(artifact, monolith);
    board.hand("Exsanguinate");
    board.lands("Swamp", 2);
    let report = play_turn(
        board.build(),
        AiDifficulty::Medium,
        LoopDetectionMode::Interactive,
        &["Basalt Monolith", "Power Artifact"],
    );
    assert_eq!(report.outcome, "WON", "{:?}", report.line);
}

/// The catalog is what changes the play: the same board with no catalog is not won.
#[test]
fn a_seat_without_a_catalog_does_not_find_the_loop() {
    let db = integration_card_db();
    let heliod = case("heliod + ballista");
    let report = play_turn(
        (heliod.board)(&db),
        AiDifficulty::Medium,
        LoopDetectionMode::Interactive,
        &[],
    );
    assert_ne!(report.outcome, "WON", "{:?}", report.line);
}

/// CR 732.2a: the line ends in a shortcut only the interactive detector offers, so with the
/// detector off the seat does not start one.
#[test]
fn a_seat_does_not_search_with_loop_detection_off() {
    let db = integration_card_db();
    let heliod = case("heliod + ballista");
    let report = play_turn(
        (heliod.board)(&db),
        AiDifficulty::Medium,
        LoopDetectionMode::Off,
        heliod.pieces,
    );
    assert_ne!(report.outcome, "WON", "{:?}", report.line);
}

// ---------------------------------------------------------------------------------------------
// The deck plan: a seat rehearses its combos to learn which it can win with.
// ---------------------------------------------------------------------------------------------

/// A game with nothing drawn yet: the named cards and four of each named land are in P0's
/// library, P0 to act in its first main phase.
fn undrawn(db: &CardDatabase, cards: &[&str], lands: &[&str]) -> GameState {
    let mut board = Board::new(db);
    for card in cards {
        board.library(card);
    }
    for land in lands {
        for _ in 0..4 {
            board.library(land);
        }
    }
    // A rehearsal stages what may still be in the library from the deck list (CR 401.1).
    board.knows_its_deck();
    let mut state = board.build();
    state.loop_detection = LoopDetectionMode::Interactive;
    state
}

fn combo(id: &str, cards: &[&str]) -> CatalogCombo {
    CatalogCombo {
        id: id.to_string(),
        cards: cards.iter().map(|card| card.to_string()).collect(),
    }
}

/// With every card still in the library, a rehearsal puts a combo out on a copy of the game
/// and plays it. A loop that deals the damage itself is won as it stands. A mana loop is
/// won once the deck's X spell is tried with it, and that spell is named. A two-card win with
/// no loop is won too: Thassa's Oracle with Demonic Consultation, whose line names a card the
/// seat owns no copy of (CR 201.4, CR 400.3) and casts the Oracle on an empty library.
#[test]
fn a_rehearsal_shows_which_combos_a_seat_can_win_with() {
    let db = integration_card_db();
    let state = undrawn(
        &db,
        &[
            "Heliod, Sun-Crowned",
            "Walking Ballista",
            "Basalt Monolith",
            "Power Artifact",
            "Thassa's Oracle",
            "Demonic Consultation",
        ],
        &["Plains", "Island", "Swamp"],
    );

    assert_eq!(
        rehearse(
            &state,
            P0,
            &combo("damage", &["Heliod, Sun-Crowned", "Walking Ballista"])
        ),
        Some(Rehearsal::Wins {
            with: Vec::new(),
            cast: vec!["Walking Ballista".to_string()],
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        })
    );
    assert_eq!(
        rehearse(
            &state,
            P0,
            &combo("mana", &["Basalt Monolith", "Power Artifact"])
        ),
        Some(mana_combo_wins())
    );
    assert_eq!(
        rehearse(
            &state,
            P0,
            &combo("oracle", &["Thassa's Oracle", "Demonic Consultation"])
        ),
        Some(Rehearsal::Wins {
            with: Vec::new(),
            cast: vec![
                "Demonic Consultation".to_string(),
                "Thassa's Oracle".to_string()
            ],
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        })
    );
    // A card the seat does not own, and a position that is not the seat's to act in.
    assert_eq!(
        rehearse(&state, P0, &combo("absent", &["Food Chain"])),
        None
    );
    assert_eq!(
        rehearse(
            &state,
            P1,
            &combo("damage", &["Heliod, Sun-Crowned", "Walking Ballista"])
        ),
        None
    );
}

/// A seat rehearses one combo a turn at its first decision in its main phase, and keeps
/// what it showed. Until then the host is told there is combo work to do here; after it,
/// not again this turn, though a second combo is still to be rehearsed.
#[test]
fn a_seat_rehearses_a_combo_at_its_first_main_phase_decision() {
    let db = integration_card_db();
    let mut state = undrawn(
        &db,
        &["Heliod, Sun-Crowned", "Walking Ballista"],
        &["Plains", "Plains"],
    );
    let session = Arc::new(AiSession::from_game(&state).with_combos(
        P0,
        vec![
            combo("damage", &["Heliod, Sun-Crowned", "Walking Ballista"]),
            combo("second", &["Heliod, Sun-Crowned", "Plains"]),
        ],
    ));
    let config =
        create_config_for_players(AiDifficulty::Medium, Platform::Native, 2).into_measurement(SEED);
    assert!(session.rehearsals(P0).is_empty());
    assert!(combo_work_due(&state, &session, P0, &config));
    assert!(!combo_work_due(&state, &session, P1, &config));
    // A difficulty that never looks ahead never rehearses.
    let no_lookahead = create_config_for_players(AiDifficulty::VeryEasy, Platform::Native, 2);
    assert!(!no_lookahead.play_lookahead);
    assert!(!combo_work_due(&state, &session, P0, &no_lookahead));

    let ai_players: HashSet<PlayerId> = [P0].into_iter().collect();
    let ai_configs: HashMap<PlayerId, _> = [(P0, config.clone())].into_iter().collect();
    let mut rng = SmallRng::seed_from_u64(SEED);
    assert!(matches!(
        run_ai_action(&mut state, &ai_players, &ai_configs, &mut rng, &session),
        ControlFlow::Continue(_)
    ));

    assert_eq!(
        session.rehearsals(P0),
        vec![(
            "damage".to_string(),
            Rehearsal::Wins {
                with: Vec::new(),
                cast: vec!["Walking Ballista".to_string()],
                setup: Vec::new(),
                makes: Vec::new(),
                finish: Vec::new(),
            }
        )]
    );
    assert!(!combo_work_due(&state, &session, P0, &config));

    // A host that kept the result hands it to the next game, and nothing is rehearsed.
    let fresh = undrawn(
        &db,
        &["Heliod, Sun-Crowned", "Walking Ballista"],
        &["Plains", "Plains"],
    );
    let told = AiSession::from_game(&fresh)
        .with_combos(
            P0,
            vec![combo(
                "damage",
                &["Heliod, Sun-Crowned", "Walking Ballista"],
            )],
        )
        .with_rehearsals(
            P0,
            [(
                "damage".to_string(),
                Rehearsal::Wins {
                    with: Vec::new(),
                    cast: vec!["Walking Ballista".to_string()],
                    setup: Vec::new(),
                    makes: Vec::new(),
                    finish: Vec::new(),
                },
            )],
        );
    assert!(!combo_work_due(&fresh, &told, P0, &config));
}

/// What P0 casts in its main phase with Walking Ballista in hand, four lands and nothing else
/// to do, the combo's other two cards still in its library. Plays P0's decisions until it
/// passes with an empty stack.
fn cast_with_ballista_in_hand(
    db: &CardDatabase,
    knows: Option<Rehearsal>,
    pieces_in_hand: bool,
) -> Vec<String> {
    let mut board = Board::new(db);
    board.hand("Walking Ballista");
    for piece in ["Basalt Monolith", "Power Artifact"] {
        if pieces_in_hand {
            board.hand(piece);
        } else {
            board.library(piece);
        }
    }
    board.lands("Wastes", 4);
    board.knows_its_deck();
    let mut state = board.build();
    state.loop_detection = LoopDetectionMode::Interactive;
    let entry = combo("mana", &["Basalt Monolith", "Power Artifact"]);
    let mut session = AiSession::from_game(&state);
    if let Some(known) = knows {
        session = session
            .with_combos(P0, vec![entry.clone()])
            .with_rehearsals(P0, [(entry.id.clone(), known)]);
    }
    let session = Arc::new(session);
    let config =
        create_config_for_players(AiDifficulty::Medium, Platform::Native, 2).into_measurement(SEED);
    let ai_players: HashSet<PlayerId> = [P0].into_iter().collect();
    let ai_configs: HashMap<PlayerId, _> = [(P0, config)].into_iter().collect();
    let mut rng = SmallRng::seed_from_u64(SEED);
    let mut cast = Vec::new();
    for _ in 0..20 {
        let passing_on_empty = state.stack.is_empty()
            && matches!(state.waiting_for, WaitingFor::Priority { player } if player == P0);
        let before = state.clone();
        let ControlFlow::Continue(result) =
            run_ai_action(&mut state, &ai_players, &ai_configs, &mut rng, &session)
        else {
            break;
        };
        if let GameAction::CastSpell { object_id, .. } = &result.action {
            cast.push(object_name(&before, *object_id));
        }
        if passing_on_empty && matches!(result.action, GameAction::PassPriority) {
            break;
        }
    }
    cast
}

/// A seat putting a combo together keeps the spell that will spend what the combo makes: with
/// Basalt Monolith and Power Artifact still to find, it holds Walking Ballista instead of
/// casting it as a small creature, and it still holds it once every card is in hand but the
/// line can't be played yet. A seat that knows nothing of the combo, or whose rehearsal showed
/// no win, casts it.
#[test]
fn a_seat_holds_its_payoff_until_the_combo_is_in_place() {
    let db = integration_card_db();
    let wins = Rehearsal::Wins {
        with: vec!["Walking Ballista".to_string()],
        cast: vec!["Power Artifact".to_string()],
        setup: Vec::new(),
        makes: Vec::new(),
        finish: Vec::new(),
    };
    assert_eq!(
        cast_with_ballista_in_hand(&db, Some(wins.clone()), false),
        Vec::<String>::new()
    );
    assert_eq!(
        cast_with_ballista_in_hand(&db, None, false),
        vec!["Walking Ballista".to_string()]
    );
    assert_eq!(
        cast_with_ballista_in_hand(&db, Some(Rehearsal::NoWin), false),
        vec!["Walking Ballista".to_string()]
    );
    // Every card in hand, and no blue mana for Power Artifact: no line yet, and the payoff is
    // still held. Basalt Monolith, which the line does not cast, may be played.
    let held = cast_with_ballista_in_hand(&db, Some(wins), true);
    assert!(
        !held
            .iter()
            .any(|card| card == "Walking Ballista" || card == "Power Artifact"),
        "{held:?}"
    );
}

/// The first decision of P0's main phase on the Basalt Monolith board with Walking Ballista in
/// hand, made through the issued-contract chooser, with P0's rehearsal of the combo `knows`
/// and its turn controlled by `controller` (CR 723.1), if any.
fn first_decision_with_ballista_in_hand(
    db: &CardDatabase,
    knows: Rehearsal,
    controller: Option<PlayerId>,
) -> Option<GameAction> {
    let mut board = Board::new(db);
    board.hand("Walking Ballista");
    board.library("Basalt Monolith");
    board.library("Power Artifact");
    board.lands("Wastes", 4);
    board.knows_its_deck();
    let mut state = board.build();
    state.loop_detection = LoopDetectionMode::Interactive;
    if controller.is_some() {
        // CR 723.5: the controller holds P0's priority window, as the engine sets it up.
        state.turn_decision_controller = controller;
        state.priority_passes.clear();
        engine::game::public_state::sync_waiting_for(
            &mut state,
            &WaitingFor::Priority { player: P0 },
        );
    }
    let entry = combo("mana", &["Basalt Monolith", "Power Artifact"]);
    let session = Arc::new(
        AiSession::from_game(&state)
            .with_combos(P0, vec![entry.clone()])
            .with_rehearsals(P0, [(entry.id.clone(), knows)]),
    );
    let config =
        create_config_for_players(AiDifficulty::Medium, Platform::Native, 2).into_measurement(SEED);
    let mut rng = SmallRng::seed_from_u64(SEED);
    let contract = AiDecisionContract::issue(&state, P0);
    assert_eq!(
        contract.authorized_actor,
        controller.unwrap_or(P0),
        "fixture premise: the controller decides for P0"
    );
    choose_action_with_issued_contract(&state, &config, &mut rng, &session, &contract)
}

/// CR 723.5: a player controlling another's turn makes that player's decisions, and CR 723.4
/// lets it see what that player could see of the game. A rehearsal is neither: it is the
/// controlled seat's own analysis, kept by its session. So P1, controlling P0's turn, decides
/// the same whatever P0's rehearsal showed, while P0 deciding for itself holds the payoff its
/// winning line casts.
#[test]
fn a_controlled_turn_is_decided_without_the_controlled_seats_rehearsal() {
    let db = integration_card_db();
    let wins = Rehearsal::Wins {
        with: vec!["Walking Ballista".to_string()],
        cast: vec!["Power Artifact".to_string()],
        setup: Vec::new(),
        makes: Vec::new(),
        finish: Vec::new(),
    };
    let own_wins = first_decision_with_ballista_in_hand(&db, wins.clone(), None);
    let own_no_win = first_decision_with_ballista_in_hand(&db, Rehearsal::NoWin, None);
    assert_ne!(
        own_wins, own_no_win,
        "control: deciding for itself, the seat holds its payoff"
    );
    assert_eq!(
        first_decision_with_ballista_in_hand(&db, wins, Some(P1)),
        first_decision_with_ballista_in_hand(&db, Rehearsal::NoWin, Some(P1)),
        "P0's rehearsal changed what P1 decided for it"
    );
}

// ---------------------------------------------------------------------------------------------
// Giving cards up: a seat keeps the cards of the combo it is putting together.
// ---------------------------------------------------------------------------------------------

/// What P0's rehearsal of Basalt Monolith with Power Artifact showed in the give-up tests: a
/// win, with Walking Ballista spending the mana and Power Artifact cast by the line.
/// The rehearsed win of Basalt Monolith + Power Artifact: the loop makes colorless mana
/// without bound, and Walking Ballista, cast for X from it, puts +1/+1 counters on itself
/// without bound and shoots them.
fn mana_combo_wins() -> Rehearsal {
    Rehearsal::Wins {
        with: vec!["Walking Ballista".to_string()],
        cast: vec!["Power Artifact".to_string()],
        setup: Vec::new(),
        makes: vec![
            AxisKey::Mana,
            AxisKey::Counter(CounterClass::Plus1Plus1, ObjectClass::Creature),
        ],
        finish: Vec::new(),
    }
}

/// How P0 answers the decision at `state`, through the issued-contract chooser. With
/// `pursues`, P0's session holds the Basalt Monolith + Power Artifact combo and its winning
/// rehearsal; without it, the session has no catalog at all, as for every seat a host gives
/// no combos.
fn p0_answer(state: &GameState, pursues: bool) -> GameAction {
    let mut session = AiSession::from_game(state);
    if pursues {
        let entry = mana_combo();
        session = session
            .with_combos(P0, vec![entry.clone()])
            .with_rehearsals(P0, [(entry.id.clone(), mana_combo_wins())]);
    }
    p0_answer_with(state, &Arc::new(session))
}

/// The catalog entry of the give-up tests: Basalt Monolith with Power Artifact.
fn mana_combo() -> CatalogCombo {
    combo("mana", &["Basalt Monolith", "Power Artifact"])
}

/// How P0 answers the decision at `state` with `session`, through the issued-contract chooser.
fn p0_answer_with(state: &GameState, session: &Arc<AiSession>) -> GameAction {
    let config =
        create_config_for_players(AiDifficulty::Medium, Platform::Native, 2).into_measurement(SEED);
    let mut rng = SmallRng::seed_from_u64(SEED);
    let contract = AiDecisionContract::issue(state, P0);
    assert_eq!(contract.authorized_actor, P0, "fixture premise: P0 decides");
    choose_action_with_issued_contract(state, &config, &mut rng, session, &contract)
        .expect("P0 owes an answer")
}

/// P0's session after the production rehearsal of the Basalt Monolith + Power Artifact combo:
/// a session that holds the combo and no rehearsal result, asked for P0's first decision of its
/// main phase in the game `state` stands in (CR 117.1a: its own main phase, the stack empty,
/// P0 to act; CR 732.2a: loop detection interactive). The decision is made on a copy, so
/// `state` is untouched; the session keeps what the rehearsal showed.
fn rehearsed_session(state: &GameState) -> Arc<AiSession> {
    let mut main = state.clone();
    main.combat = None;
    main.active_player = P0;
    main.priority_player = P0;
    main.phase = Phase::PreCombatMain;
    main.waiting_for = WaitingFor::Priority { player: P0 };
    main.loop_detection = LoopDetectionMode::Interactive;
    let session = Arc::new(AiSession::from_game(&main).with_combos(P0, vec![mana_combo()]));
    assert!(session.rehearsals(P0).is_empty());
    let config =
        create_config_for_players(AiDifficulty::Medium, Platform::Native, 2).into_measurement(SEED);
    let ai_players: HashSet<PlayerId> = [P0].into_iter().collect();
    let ai_configs: HashMap<PlayerId, _> = [(P0, config)].into_iter().collect();
    let mut rng = SmallRng::seed_from_u64(SEED);
    drop(run_ai_action(
        &mut main,
        &ai_players,
        &ai_configs,
        &mut rng,
        &session,
    ));
    session
}

/// The names of the cards a `SelectCards` answer chose.
fn selected_names(state: &GameState, action: &GameAction) -> Vec<String> {
    let GameAction::SelectCards { cards } = action else {
        panic!("expected a selection, got {action:?}");
    };
    cards.iter().map(|&id| object_name(state, id)).collect()
}

/// P0's answer at `state` with the combo rehearsed and without a catalog, by card name.
fn selected_with_and_without(state: &GameState) -> (Vec<String>, Vec<String>) {
    (
        selected_names(state, &p0_answer(state, true)),
        selected_names(state, &p0_answer(state, false)),
    )
}

/// Pass priority until `ready` holds for the pending decision, at most eight times.
fn pass_until(runner: &mut GameRunner, ready: impl Fn(&WaitingFor) -> bool) {
    for _ in 0..8 {
        if ready(&runner.state().waiting_for) {
            return;
        }
        runner
            .act(GameAction::PassPriority)
            .expect("passing priority is legal while the prompt is not up");
    }
    panic!("the prompt never came up: {:?}", runner.state().waiting_for);
}

/// CR 514.1 + CR 701.9a: P0 ends its turn with eight cards, Power Artifact and seven Walking
/// Corpses, while Basalt Monolith and Walking Ballista are still in its library. Ranked by the
/// card scalar alone, Power Artifact ({U}{U}, no body) is the least valuable card in hand and is
/// discarded; a seat putting the combo together discards a Walking Corpse instead.
#[test]
fn a_seat_keeps_a_combo_piece_through_its_cleanup_discard() {
    let db = integration_card_db();
    let mut board = Board::new(&db);
    board.hand("Power Artifact");
    for _ in 0..7 {
        board.hand("Walking Corpse");
    }
    board.library("Basalt Monolith");
    board.library("Walking Ballista");
    board.scenario.at_phase(Phase::End);
    board.knows_its_deck();
    let mut runner = board.runner();
    pass_until(
        &mut runner,
        |waiting| matches!(waiting, WaitingFor::DiscardToHandSize { player, .. } if *player == P0),
    );
    let (pursuing, control) = selected_with_and_without(runner.state());
    assert_eq!(pursuing, vec!["Walking Corpse".to_string()]);
    assert_eq!(control, vec!["Power Artifact".to_string()]);
}

/// Impulse ("Look at the top four cards of your library. Put one of them into your hand and
/// the rest on the bottom of your library in any order.") shows Power Artifact beside a Walking
/// Corpse. The card scalar takes the Corpse; a seat putting the combo together takes the piece
/// it looked at. CR 701.20e: looking at a card shows it to that player only, and CR 401.2 keeps
/// every other card of the library, and the order, hidden from it.
#[test]
fn a_seat_takes_a_combo_piece_from_a_dig() {
    let db = integration_card_db();
    let mut board = Board::with_real_p0_library(
        &db,
        &[
            "Power Artifact",
            "Walking Corpse",
            "Wastes",
            "Wastes",
            "Basalt Monolith",
            "Walking Ballista",
            "Wastes",
            "Wastes",
        ],
    );
    let impulse = board.hand("Impulse");
    board.lands("Island", 2);
    board.knows_its_deck();
    let mut runner = board.runner();
    drop(runner.cast(impulse).commit());
    pass_until(
        &mut runner,
        |waiting| matches!(waiting, WaitingFor::DigChoice { player, .. } if *player == P0),
    );
    let (pursuing, control) = selected_with_and_without(runner.state());
    assert_eq!(pursuing, vec!["Power Artifact".to_string()]);
    assert_eq!(control, vec!["Walking Corpse".to_string()]);
}

/// CR 701.25a: Consider ("Surveil 1. Draw a card.") looks at Basalt Monolith. Keeping the
/// better half of one card keeps none, so the card scalar mills it; a seat putting the combo
/// together keeps the piece on top.
#[test]
fn a_seat_keeps_a_combo_piece_on_top_when_it_surveils() {
    let db = integration_card_db();
    let mut board = Board::with_real_p0_library(
        &db,
        &[
            "Basalt Monolith",
            "Power Artifact",
            "Walking Ballista",
            "Wastes",
            "Wastes",
        ],
    );
    let consider = board.hand("Consider");
    board.lands("Island", 1);
    board.knows_its_deck();
    let mut runner = board.runner();
    drop(runner.cast(consider).commit());
    pass_until(
        &mut runner,
        |waiting| matches!(waiting, WaitingFor::SurveilChoice { player, .. } if *player == P0),
    );
    let (pursuing, control) = selected_with_and_without(runner.state());
    assert_eq!(pursuing, vec!["Basalt Monolith".to_string()]);
    assert_eq!(control, Vec::<String>::new());
}

/// CR 701.25a: Consider looks at Demonic Tutor ("Search your library for a card, put that card
/// into your hand") while both halves of the combo are missing. The card scalar mills it; a seat
/// putting the combo together keeps it on top.
#[test]
fn a_seat_keeps_a_tutor_for_a_missing_piece_on_top_when_it_surveils() {
    let db = integration_card_db();
    let mut board = Board::with_real_p0_library(
        &db,
        &[
            "Demonic Tutor",
            "Basalt Monolith",
            "Power Artifact",
            "Walking Ballista",
            "Wastes",
        ],
    );
    let consider = board.hand("Consider");
    board.lands("Island", 1);
    board.knows_its_deck();
    let mut runner = board.runner();
    drop(runner.cast(consider).commit());
    pass_until(
        &mut runner,
        |waiting| matches!(waiting, WaitingFor::SurveilChoice { player, .. } if *player == P0),
    );
    let (pursuing, control) = selected_with_and_without(runner.state());
    assert_eq!(pursuing, vec!["Demonic Tutor".to_string()]);
    assert_eq!(control, Vec::<String>::new());
}

/// P0's board for the sacrifice tests: Walking Ballista with one +1/+1 counter (the combo's
/// payoff, already cast) beside a Hill Giant, Basalt Monolith and Power Artifact still in the
/// library.
fn ballista_and_giant(board: &mut Board<'_>) -> (ObjectId, ObjectId) {
    let ballista = board.battlefield("Walking Ballista");
    board
        .scenario
        .with_counter(ballista, CounterType::Plus1Plus1, 1);
    let giant = board.battlefield("Hill Giant");
    board.library("Basalt Monolith");
    board.library("Power Artifact");
    (ballista, giant)
}

/// CR 701.21a: Diabolic Edict ("Target player sacrifices a creature of their choice.") makes P0
/// choose between Walking Ballista, a 1/1 here, and a Hill Giant. The cheapest sacrifice is the
/// Ballista; a seat putting the combo together gives up the Giant and keeps its payoff.
#[test]
fn a_seat_keeps_a_combo_permanent_through_a_forced_sacrifice() {
    let db = integration_card_db();
    let mut board = Board::new(&db);
    ballista_and_giant(&mut board);
    let edict = board
        .scenario
        .add_real_card(P1, "Diabolic Edict", Zone::Hand, &db);
    for _ in 0..2 {
        board
            .scenario
            .add_real_card(P1, "Swamp", Zone::Battlefield, &db);
    }
    board.knows_its_deck();
    let mut runner = board.runner();
    // P1 casts it in P0's main phase, holding priority after P0 passes.
    runner
        .act(GameAction::PassPriority)
        .expect("P0 passes priority");
    drop(runner.cast(edict).target_player(P0).commit());
    pass_until(
        &mut runner,
        |waiting| matches!(waiting, WaitingFor::EffectZoneChoice { player, .. } if *player == P0),
    );
    let (pursuing, control) = selected_with_and_without(runner.state());
    assert_eq!(pursuing, vec!["Hill Giant".to_string()]);
    assert_eq!(control, vec!["Walking Ballista".to_string()]);
}

/// CR 118.1 + CR 701.21a: P0 activates Spawning Pit ("Sacrifice a creature: Put a charge
/// counter on this artifact."). The cost could take Walking Ballista or the Hill Giant; the
/// cheapest is the Ballista, and a seat putting the combo together pays it with the Giant.
#[test]
fn a_seat_keeps_a_combo_permanent_out_of_a_sacrifice_cost() {
    let db = integration_card_db();
    let mut board = Board::new(&db);
    ballista_and_giant(&mut board);
    let pit = board.battlefield("Spawning Pit");
    board.knows_its_deck();
    let mut runner = board.runner();
    runner
        .act(GameAction::ActivateAbility {
            source_id: pit,
            ability_index: 0,
            payment_mode: CastPaymentMode::Auto,
        })
        .expect("Spawning Pit's sacrifice ability is activatable");
    assert!(
        matches!(runner.state().waiting_for, WaitingFor::PayCost { player, .. } if player == P0),
        "{:?}",
        runner.state().waiting_for
    );
    let (pursuing, control) = selected_with_and_without(runner.state());
    assert_eq!(pursuing, vec!["Hill Giant".to_string()]);
    assert_eq!(control, vec!["Walking Ballista".to_string()]);
}

/// CR 701.25a: Concoct (the second half of Connive // Concoct: "Surveil 3, then return a creature card from your graveyard to the
/// battlefield.") looks at Basalt Monolith, Power Artifact and a Walking Corpse. The engine
/// issues no keep, one card or all three (it does not enumerate pairs), so a seat putting the
/// combo together keeps both pieces by keeping all three: one of the issued answers, never a
/// pair it built itself.
#[test]
fn a_seat_keeps_its_combo_pieces_from_a_surveil_among_the_issued_answers() {
    let db = integration_card_db();
    let mut board = Board::with_real_p0_library(
        &db,
        &[
            "Basalt Monolith",
            "Power Artifact",
            "Walking Corpse",
            "Walking Ballista",
            "Wastes",
        ],
    );
    let concoct = board.hand("Concoct");
    // Its return needs a creature card in the graveyard to target.
    board
        .scenario
        .add_real_card(P0, "Hill Giant", Zone::Graveyard, &db);
    board.lands("Island", 2);
    board.lands("Swamp", 3);
    board.knows_its_deck();
    let mut runner = board.runner();
    drop(runner.cast(concoct).modal_back_face(false).commit());
    pass_until(
        &mut runner,
        |waiting| matches!(waiting, WaitingFor::SurveilChoice { player, .. } if *player == P0),
    );
    let mut pursuing = selected_names(runner.state(), &p0_answer(runner.state(), true));
    pursuing.sort();
    assert_eq!(
        pursuing,
        vec![
            "Basalt Monolith".to_string(),
            "Power Artifact".to_string(),
            "Walking Corpse".to_string()
        ]
    );
}

/// CR 401.1 + CR 401.2 + CR 406.3: P0 knows what its deck held when the game began, not which
/// of its hidden cards is which. It ends its turn with Power Artifact and seven Walking
/// Corpses; of its Basalt Monolith and a Swamp, one is in its library and the other was exiled
/// face down by another player's effect, which P0 cannot look at. Whichever it is, the seat sees
/// the same game: in its main phase it rehearses the combo, with no result handed in, and
/// learns the same thing (that it wins), and at cleanup it discards the same card, a Walking
/// Corpse, keeping the piece of a combo it may still find.
#[test]
fn a_seats_rehearsal_and_discard_do_not_depend_on_which_hidden_card_is_which() {
    let db = integration_card_db();
    let discard = |basalt_exiled: bool| {
        let mut board = Board::new(&db);
        board.hand("Power Artifact");
        for _ in 0..7 {
            board.hand("Walking Corpse");
        }
        board.library("Walking Ballista");
        // Power Artifact costs {U}{U}.
        board.library("Island");
        board.library("Island");
        let (exiled, kept) = if basalt_exiled {
            ("Basalt Monolith", "Swamp")
        } else {
            ("Swamp", "Basalt Monolith")
        };
        board.library(kept);
        let face_down = board.scenario.add_real_card(P0, exiled, Zone::Exile, &db);
        board.scenario.at_phase(Phase::End);
        board.knows_its_deck();
        let mut runner = board.runner();
        runner
            .state_mut()
            .objects
            .get_mut(&face_down)
            .unwrap()
            .face_down = true;
        assert!(
            !engine::ai_support::visible_identity_test(runner.state(), P0)(face_down),
            "fixture premise: P0 cannot see the face-down card"
        );
        let session = rehearsed_session(runner.state());
        pass_until(
            &mut runner,
            |waiting| matches!(waiting, WaitingFor::DiscardToHandSize { player, .. } if *player == P0),
        );
        (
            session.rehearsals(P0),
            selected_names(runner.state(), &p0_answer_with(runner.state(), &session)),
        )
    };
    let (rehearsed, discarded) = discard(true);
    assert_eq!((rehearsed.clone(), discarded.clone()), discard(false));
    assert_eq!(rehearsed, vec![("mana".to_string(), mana_combo_wins())]);
    assert_eq!(discarded, vec!["Walking Corpse".to_string()]);
}

/// Etrata, Deadly Fugitive ("Whenever an Assassin you control deals combat damage to an
/// opponent, cloak the top card of that player's library.") hits P0, and its trigger cloaks
/// P0's top card under P1 (CR 701.58a): a nameless face-down 2/2. P0 knows which cards its
/// deck held when the game began (CR 401.1), but not their order in its library (CR 401.2), and
/// it may not look at a face-down permanent another player controls (CR 708.5). So whether the
/// cloaked card was P0's only Basalt Monolith or a Swamp, P0 sees the same game. In its main
/// phase it rehearses the combo, with no result handed in, and learns the same thing (that it
/// wins); at its cleanup it holds Power Artifact and seven Walking Corpses and discards the
/// same card, a Walking Corpse, keeping the piece of a combo it may still find.
#[test]
fn a_seats_rehearsal_and_discard_do_not_depend_on_which_card_was_cloaked() {
    let db = integration_card_db();
    let discard = |cloak_basalt: bool| {
        let (top, next) = if cloak_basalt {
            ("Basalt Monolith", "Swamp")
        } else {
            ("Swamp", "Basalt Monolith")
        };
        let mut board = Board::with_real_p0_library(
            &db,
            &[
                top,
                next,
                "Walking Ballista",
                "Island",
                "Island",
                "Wastes",
                "Wastes",
            ],
        );
        board.hand("Power Artifact");
        for _ in 0..7 {
            board.hand("Walking Corpse");
        }
        board.knows_its_deck();
        let mut runner = cloak_p0s_top_card(board);
        let session = rehearsed_session(runner.state());
        // P0's own end step, its hand over the limit.
        {
            let state = runner.state_mut();
            state.combat = None;
            state.active_player = P0;
            state.priority_player = P0;
            state.phase = Phase::End;
            state.waiting_for = WaitingFor::Priority { player: P0 };
        }
        pass_until(
            &mut runner,
            |waiting| matches!(waiting, WaitingFor::DiscardToHandSize { player, .. } if *player == P0),
        );
        (
            session.rehearsals(P0),
            selected_names(runner.state(), &p0_answer_with(runner.state(), &session)),
        )
    };
    let (rehearsed, discarded) = discard(true);
    assert_eq!((rehearsed.clone(), discarded.clone()), discard(false));
    assert_eq!(rehearsed, vec![("mana".to_string(), mana_combo_wins())]);
    assert_eq!(discarded, vec!["Walking Corpse".to_string()]);
}

/// CR 701.58a: P1's Etrata, Deadly Fugitive ("Whenever an Assassin you control deals combat
/// damage to an opponent, cloak the top card of that player's library.") attacks P0 unblocked
/// and its trigger cloaks P0's top card under P1: a nameless face-down 2/2 that P0 may not look
/// at (CR 708.5). Returns the game just after the cloak.
fn cloak_p0s_top_card(mut board: Board<'_>) -> GameRunner {
    let etrata =
        board
            .scenario
            .add_real_card(P1, "Etrata, Deadly Fugitive", Zone::Battlefield, board.db);
    let mut runner = board.runner();
    {
        let state = runner.state_mut();
        state.active_player = P1;
        state.priority_player = P1;
        state.waiting_for = WaitingFor::Priority { player: P1 };
    }
    runner.advance_to_combat();
    runner
        .declare_attackers(&[(etrata, engine::game::combat::AttackTarget::Player(P0))])
        .expect("Etrata attacks P0");
    let cloaked = |state: &GameState| {
        state.battlefield.iter().copied().find(|id| {
            state
                .objects
                .get(id)
                .is_some_and(|object| object.owner == P0 && object.face_down)
        })
    };
    for _ in 0..12 {
        if cloaked(runner.state()).is_some() {
            break;
        }
        let action = match runner.state().waiting_for {
            WaitingFor::DeclareBlockers { .. } => GameAction::DeclareBlockers {
                assignments: Vec::new(),
            },
            _ => GameAction::PassPriority,
        };
        runner.act(action).expect("combat proceeds");
    }
    let card = cloaked(runner.state()).expect("Etrata's trigger cloaked P0's top card");
    assert!(
        runner.state().objects[&card].controller == P1
            && !engine::ai_support::visible_identity_test(runner.state(), P0)(card),
        "fixture premise: P1 controls the cloaked card and P0 cannot see it"
    );
    runner
}

/// CR 401.3 + CR 708.5: Etrata cloaked P0's only Basalt Monolith from the top of its library,
/// and Courser of Kruphix ("Play with the top card of your library revealed.") shows P0 the one
/// card left there, an Island. P0 cannot see the cloaked card, but every card of its library is
/// one it sees, so the Basalt is not in its library: the rehearsal of Basalt Monolith with Power
/// Artifact, with no result handed in, sets out no Basalt it cannot have and shows no win.
#[test]
fn a_rehearsal_stages_no_card_the_library_has_no_room_for() {
    let db = integration_card_db();
    let mut board = Board::with_real_p0_library(&db, &["Basalt Monolith", "Island"]);
    board.battlefield("Courser of Kruphix");
    board.hand("Power Artifact");
    board.hand("Walking Ballista");
    board.lands("Island", 2);
    board.knows_its_deck();
    let mut runner = cloak_p0s_top_card(board);
    engine::game::derived::sync_continuous_reveals(runner.state_mut());
    let state = runner.state();
    let library = state.library_of(P0);
    assert!(
        library.len() == 1
            && state.objects[&library[0]].name == "Island"
            && engine::ai_support::visible_identity_test(state, P0)(library[0]),
        "fixture premise: P0 sees its one library card, an Island"
    );
    let session = rehearsed_session(state);
    assert_eq!(
        session.rehearsals(P0),
        vec![("mana".to_string(), Rehearsal::NoWin)]
    );
}

/// CR 705.1: no player knows how a coin flip will land before it is flipped. Krark, the
/// Thumbless ("Whenever you cast an instant or sorcery spell, flip a coin. If you lose the flip,
/// return that spell to its owner's hand. If you win the flip, copy that spell, ...") is in
/// play, Lightning Bolt in hand, one Mountain in the library, the opponent at 5 life: the Bolt
/// and its copy kill only if the flip is won. Whatever the game's generator would flip next, the
/// rehearsal shows the same thing, and a win that rested on a flip is no win.
#[test]
fn a_rehearsal_does_not_depend_on_the_games_next_random_result() {
    let db = integration_card_db();
    let outcomes: Vec<Option<Rehearsal>> = (0..8u64)
        .map(|seed| {
            let mut board = Board::with_real_p0_library(&db, &["Mountain"]);
            board.battlefield("Krark, the Thumbless");
            board.hand("Lightning Bolt");
            board.knows_its_deck();
            let mut state = board.build();
            state.loop_detection = LoopDetectionMode::Interactive;
            state.players[1].life = 5;
            state.rng = engine::types::game_state::GameRng::seed_from_u64(seed);
            state.rng_seed = seed;
            rehearse(
                &state,
                P0,
                &combo("krark", &["Krark, the Thumbless", "Lightning Bolt"]),
            )
        })
        .collect();
    assert!(
        outcomes.iter().all(|outcome| *outcome == outcomes[0]),
        "{outcomes:?}"
    );
    assert_eq!(outcomes[0], Some(Rehearsal::NoWin));
}

/// CR 103.5: after one mulligan in a two-player game, P0 keeps seven cards and puts one on the
/// bottom: Power Artifact, Demonic Tutor ("Search your library for a card, put that card into
/// your hand, then shuffle."), Walking Corpse, Gifted Aetherborn, Barony Vampire and two lands.
/// The card scalar bottoms Power Artifact or Demonic Tutor, the two cheapest; a seat putting the
/// combo together keeps both (the tutor can find Basalt Monolith) and bottoms the Corpse.
#[test]
fn a_seat_keeps_its_combo_cards_when_it_bottoms_after_a_mulligan() {
    let db = integration_card_db();
    let mut board = Board::new(&db);
    for card in [
        "Power Artifact",
        "Demonic Tutor",
        "Walking Corpse",
        "Gifted Aetherborn",
        "Barony Vampire",
        "Swamp",
        "Island",
    ] {
        board.hand(card);
    }
    board.library("Basalt Monolith");
    board.library("Walking Ballista");
    board.knows_its_deck();
    let mut state = board.build();
    state.waiting_for = WaitingFor::MulliganDecision {
        pending: vec![MulliganDecisionEntry {
            free_reveals_taken: 0,
            player: P0,
            mulligan_count: 1,
            phase: MulliganDecisionPhase::BottomCards {
                count: 1,
                then: PendingMulliganAction::Keep,
            },
        }],
        free_first_mulligan: false,
        declared: Vec::new(),
    };
    let (pursuing, control) = selected_with_and_without(&state);
    assert_eq!(pursuing, vec!["Walking Corpse".to_string()]);
    assert_eq!(control.len(), 1);
    assert!(
        ["Power Artifact", "Demonic Tutor"].contains(&control[0].as_str()),
        "{control:?}"
    );
}

/// CR 103.5 + TL:R 906.6: the opening-hand bottoming that comes before any mulligan decision
/// (a Tiny Leaders seat with a multi-card commander puts cards on the bottom first). P0 holds
/// the hand of the bottoming test above and owes one card: a seat putting the combo together
/// keeps Power Artifact and Demonic Tutor and bottoms the Corpse; the scalar bottoms one of the
/// two.
#[test]
fn a_seat_keeps_its_combo_cards_when_it_bottoms_its_opening_hand() {
    let db = integration_card_db();
    let mut board = Board::new(&db);
    for card in [
        "Power Artifact",
        "Demonic Tutor",
        "Walking Corpse",
        "Gifted Aetherborn",
        "Barony Vampire",
        "Swamp",
        "Island",
    ] {
        board.hand(card);
    }
    board.library("Basalt Monolith");
    board.library("Walking Ballista");
    board.knows_its_deck();
    let mut state = board.build();
    state.waiting_for = WaitingFor::OpeningHandBottomCards {
        pending: vec![MulliganBottomEntry {
            player: P0,
            count: 1,
        }],
        reason: OpeningHandBottomReason::TinyLeadersMultiCommander,
    };
    let (pursuing, control) = selected_with_and_without(&state);
    assert_eq!(pursuing, vec!["Walking Corpse".to_string()]);
    assert_eq!(control.len(), 1);
    assert!(
        ["Power Artifact", "Demonic Tutor"].contains(&control[0].as_str()),
        "{control:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// The keep decision (CR 103.5): a hand is scored by what it offers toward a rehearsed combo.
// ---------------------------------------------------------------------------------------------

/// A board of `players` seats with P0 to declare whether it keeps (CR 103.5) the real cards
/// `hand`, `library` in its library and its deck list registered. In a multiplayer game the
/// first mulligan is free (CR 103.5c).
fn opening_hand(players: u8, hand: &[&str], library: &[&str]) -> GameState {
    let db = integration_card_db();
    let mut board = Board::with_p0_library(&db, players, &[]);
    for card in hand {
        board.hand(card);
    }
    for card in library {
        board.library(card);
    }
    board.knows_its_deck();
    let mut state = board.build();
    state.waiting_for = WaitingFor::MulliganDecision {
        pending: vec![MulliganDecisionEntry {
            free_reveals_taken: 0,
            player: P0,
            mulligan_count: 0,
            phase: MulliganDecisionPhase::Declare,
        }],
        free_first_mulligan: players > 2,
        declared: Vec::new(),
    };
    state
}

/// P0's session for the keep tests: the Basalt Monolith + Power Artifact combo, rehearsed to
/// its win with `rehearsed` and unrehearsed without (the seat cannot tell yet whether it can
/// play it), with `features` as P0's deck features.
fn keep_session(state: &GameState, rehearsed: bool, features: DeckFeatures) -> Arc<AiSession> {
    let entry = mana_combo();
    let mut session = AiSession::from_game(state).with_combos(P0, vec![entry.clone()]);
    if rehearsed {
        session = session.with_rehearsals(P0, [(entry.id.clone(), mana_combo_wins())]);
    }
    session.features.insert(P0, features);
    Arc::new(session)
}

/// Whether P0 keeps at `state` (CR 103.5), through the issued-contract chooser with
/// `session`, at a table of `players`.
fn p0_keeps(state: &GameState, session: &Arc<AiSession>, players: u8) -> bool {
    let config = create_config_for_players(AiDifficulty::Medium, Platform::Native, players)
        .into_measurement(SEED);
    let mut rng = SmallRng::seed_from_u64(SEED);
    let contract = AiDecisionContract::issue(state, P0);
    assert_eq!(contract.authorized_actor, P0, "fixture premise: P0 decides");
    match choose_action_with_issued_contract(state, &config, &mut rng, session, &contract) {
        Some(GameAction::MulliganDecision {
            choice: MulliganChoice::Keep,
        }) => true,
        Some(GameAction::MulliganDecision {
            choice: MulliganChoice::Mulligan,
        }) => false,
        other => panic!("expected a keep or a mulligan, got {other:?}"),
    }
}

fn features_at(tier: CommanderBracketTier) -> DeckFeatures {
    DeckFeatures {
        effective_bracket_tier: effective_tier(Some(tier), None),
        ..DeckFeatures::default()
    }
}

/// A deck committed to landfall, aristocrats and go-wide tokens marks a hand with none of their
/// cards down far enough that the hand is mulliganed on the summed score. Holding Basalt
/// Monolith and Demonic Tutor, the hand is one card short of the rehearsed combo and is kept;
/// with the combo unrehearsed it is mulliganed as before.
#[test]
fn a_seat_keeps_a_hand_one_card_short_of_its_rehearsed_combo() {
    let state = opening_hand(
        2,
        &[
            "Basalt Monolith",
            "Demonic Tutor",
            "Walking Corpse",
            "Gifted Aetherborn",
            "Swamp",
            "Swamp",
            "Swamp",
        ],
        &["Power Artifact", "Walking Ballista", "Swamp"],
    );
    let mut features = features_at(CommanderBracketTier::Core);
    features.landfall.commitment = 0.9;
    features.aristocrats.commitment = 0.9;
    features.tokens_wide.commitment = 0.9;
    assert!(p0_keeps(
        &state,
        &keep_session(&state, true, features.clone()),
        2
    ));
    assert!(!p0_keeps(&state, &keep_session(&state, false, features), 2));
}

/// The combo's cards and a tutor in a one-land hand: mulliganed whether or not the seat knows
/// its combo wins. The land check's veto stands.
#[test]
fn a_seat_mulligans_a_one_land_hand_that_holds_its_combo() {
    let state = opening_hand(
        2,
        &[
            "Basalt Monolith",
            "Power Artifact",
            "Walking Ballista",
            "Demonic Tutor",
            "Walking Corpse",
            "Gifted Aetherborn",
            "Swamp",
        ],
        &["Swamp", "Island"],
    );
    let features = features_at(CommanderBracketTier::Core);
    assert!(!p0_keeps(
        &state,
        &keep_session(&state, true, features.clone()),
        2
    ));
    assert!(!p0_keeps(&state, &keep_session(&state, false, features), 2));
}

/// cEDH, four players, P0's first mulligan free (CR 103.5c): a sound hand with no card of the
/// rehearsed combo and only Mystical Tutor ("Search your library for an instant or sorcery
/// card, ..."), which cannot find one, is mulliganed. The same hand is kept at a Core table,
/// and at cEDH without the rehearsal. With Demonic Tutor ("Search your library for a card,
/// ...") in its place the hand has access and is kept.
#[test]
fn a_cedh_seat_takes_a_free_mulligan_for_a_hand_without_combo_access() {
    let hand = |tutor: &'static str| {
        opening_hand(
            4,
            &[
                tutor,
                "Counterspell",
                "Brainstorm",
                "Grizzly Bears",
                "Island",
                "Island",
                "Forest",
            ],
            &[
                "Basalt Monolith",
                "Power Artifact",
                "Walking Ballista",
                "Swamp",
            ],
        )
    };
    let cedh = features_at(CommanderBracketTier::Cedh);
    let core = features_at(CommanderBracketTier::Core);
    let blind = hand("Mystical Tutor");
    assert!(!p0_keeps(
        &blind,
        &keep_session(&blind, true, cedh.clone()),
        4
    ));
    assert!(p0_keeps(&blind, &keep_session(&blind, true, core), 4));
    assert!(p0_keeps(
        &blind,
        &keep_session(&blind, false, cedh.clone()),
        4
    ));
    let tutored = hand("Demonic Tutor");
    assert!(p0_keeps(&tutored, &keep_session(&tutored, true, cedh), 4));
}

// ---------------------------------------------------------------------------------------------
// When to go off: a found line is played now, or held back a turn while an answer is likely.
// ---------------------------------------------------------------------------------------------

/// What P1 shows across the table when P0 finds its line.
#[derive(Clone, Copy)]
struct Across {
    /// P1's untapped Islands: the mana it could answer with.
    open: usize,
    /// P1's tapped Islands.
    tapped: usize,
    /// P1's hand, hidden from P0 (CR 402.3).
    hand: &'static [&'static str],
    /// P1's graveyard, public (CR 404.2).
    graveyard: &'static [&'static str],
    /// Cards in P1's library beside its 30 Wastes, hidden from P0 (CR 401.2).
    library: &'static [&'static str],
    /// P1's creatures.
    creatures: &'static [&'static str],
}

/// An opponent who has shown three Counterspells ("Counter target spell.") and holds three
/// cards with two Islands open.
const LIKELY_ANSWER: Across = Across {
    open: 2,
    tapped: 0,
    hand: &["Island", "Island", "Island"],
    graveyard: &["Counterspell", "Counterspell", "Counterspell"],
    library: &[],
    creatures: &[],
};

/// The same opponent tapped out: it can cast nothing now.
const TAPPED_OUT: Across = Across {
    open: 0,
    tapped: 2,
    ..LIKELY_ANSWER
};

/// P0's first main-phase decision with Basalt Monolith on the battlefield, Power Artifact and
/// Walking Ballista in hand, `lands` on the battlefield and `extra` cards in hand at `life`,
/// across from `across`, made with `session` (a fresh one holding the rehearsed combo when
/// `None`). Returns the answer, labelled ([`label`]; `None` for a pass), and the session.
fn timing_answer(
    db: &CardDatabase,
    across: Across,
    lands: &[&str],
    extra: &[&str],
    life: i32,
    turn: u32,
    session: Option<Arc<AiSession>>,
) -> (Option<String>, Arc<AiSession>) {
    let mut board = Board::new(db);
    board.battlefield("Basalt Monolith");
    board.hand("Power Artifact");
    board.hand("Walking Ballista");
    for card in extra {
        board.hand(card);
    }
    for land in lands {
        board.lands(land, 1);
    }
    board.scenario.with_life(P0, life);
    for card in across.hand {
        board.scenario.add_real_card(P1, card, Zone::Hand, db);
    }
    for card in across.graveyard {
        board.scenario.add_real_card(P1, card, Zone::Graveyard, db);
    }
    for card in across.creatures {
        board
            .scenario
            .add_real_card(P1, card, Zone::Battlefield, db);
    }
    let mut tapped = Vec::new();
    for index in 0..across.open + across.tapped {
        let island = board
            .scenario
            .add_real_card(P1, "Island", Zone::Battlefield, db);
        if index >= across.open {
            tapped.push(island);
        }
    }
    for card in across.library {
        board.scenario.add_real_card(P1, card, Zone::Library, db);
    }
    board.knows_its_deck();
    let mut state = board.build();
    state.loop_detection = LoopDetectionMode::Interactive;
    state.turn_number = turn;
    for island in tapped {
        state.objects.get_mut(&island).expect("P1's Island").tapped = true;
    }
    let session = session.unwrap_or_else(|| {
        let entry = mana_combo();
        Arc::new(
            AiSession::from_game(&state)
                .with_combos(P0, vec![entry.clone()])
                .with_rehearsals(P0, [(entry.id.clone(), mana_combo_wins())]),
        )
    });
    let answer = p0_answer_with(&state, &session);
    (label(&state, &answer), session)
}

/// P0's two Islands: the mana for Power Artifact.
const TWO_ISLANDS: &[&str] = &["Island", "Island"];

/// The answer that starts the Basalt Monolith line: its abilities cost {2} less under Power
/// Artifact, and the line starts by tapping it for mana.
const GOES_OFF: Option<&str> = Some("activate Basalt Monolith#1");

/// Across from an opponent who can cast nothing now, the seat plays the line it finds, as it
/// did before it weighed answers: waiting must never cost it a win no visible answer can stop.
/// What the opponent holds is hidden (CR 402.3), so three Counterspells in its hand change
/// nothing.
#[test]
fn a_seat_goes_off_across_from_a_tapped_out_opponent() {
    let db = integration_card_db();
    let answer = |across| timing_answer(&db, across, TWO_ISLANDS, &[], OPPONENT_LIFE, 5, None).0;
    assert_eq!(answer(TAPPED_OUT).as_deref(), GOES_OFF);
    let holding = Across {
        hand: &["Counterspell", "Counterspell", "Counterspell"],
        ..TAPPED_OUT
    };
    assert_eq!(answer(holding).as_deref(), GOES_OFF);
}

/// Across from an opponent with two Islands open who has shown three Counterspells, the seat
/// holds its line back and passes, the payoff and Power Artifact kept in hand. It holds back
/// once a game: on its next turn, the same board, it goes off.
#[test]
fn a_seat_holds_its_line_one_turn_while_an_answer_is_likely() {
    let db = integration_card_db();
    let (answer, session) =
        timing_answer(&db, LIKELY_ANSWER, TWO_ISLANDS, &[], OPPONENT_LIFE, 5, None);
    assert_eq!(answer, None);
    let (answer, _) = timing_answer(
        &db,
        LIKELY_ANSWER,
        TWO_ISLANDS,
        &[],
        OPPONENT_LIFE,
        7,
        Some(session),
    );
    assert_eq!(answer.as_deref(), GOES_OFF);
}

/// A line held back is searched again in the same phase: what decided to hold it, the
/// opponent's open mana, is not part of the position the seat remembers searching. Once the
/// opponent has tapped out, on the same turn, the seat goes off.
#[test]
fn a_held_line_goes_off_once_the_opponent_taps_out_that_phase() {
    let db = integration_card_db();
    let (answer, session) =
        timing_answer(&db, LIKELY_ANSWER, TWO_ISLANDS, &[], OPPONENT_LIFE, 5, None);
    assert_eq!(answer, None);
    let (answer, _) = timing_answer(
        &db,
        TAPPED_OUT,
        TWO_ISLANDS,
        &[],
        OPPONENT_LIFE,
        5,
        Some(session),
    );
    assert_eq!(answer.as_deref(), GOES_OFF);
}

/// CR 508.1a: with Hill Giant across the table and 3 life, waiting a turn may lose the game,
/// so the seat goes off into the likely answer. At 40 life the same board waits.
#[test]
fn a_seat_under_lethal_pressure_does_not_hold_its_line() {
    let db = integration_card_db();
    let giant = Across {
        creatures: &["Hill Giant"],
        ..LIKELY_ANSWER
    };
    let answer = |life| timing_answer(&db, giant, TWO_ISLANDS, &[], life, 5, None).0;
    assert_eq!(answer(3).as_deref(), GOES_OFF);
    assert_eq!(answer(OPPONENT_LIFE), None);
}

/// A seat that holds its own Counterspell with the mana to cast it after each of the line's
/// spells goes off: it can fight over the line. The same hand with Hill Giant in its place,
/// which Islands cannot cast, waits.
#[test]
fn a_seat_with_protection_for_its_line_goes_off() {
    let db = integration_card_db();
    let answer = |extra| {
        timing_answer(
            &db,
            LIKELY_ANSWER,
            &["Island"; 4],
            extra,
            OPPONENT_LIFE,
            5,
            None,
        )
        .0
    };
    assert_eq!(answer(&["Counterspell"]).as_deref(), GOES_OFF);
    assert_eq!(answer(&["Hill Giant"]), None);
}

/// Cover must answer what the line fears. Across from an opponent who has shown Counterspells,
/// the line's spells risk being countered, and Heroic Intervention ("Permanents you control gain
/// hexproof and indestructible until end of turn."), with the Forests to cast it, protects
/// permanents, never a spell on the stack: the seat waits.
#[test]
fn protection_for_permanents_does_not_cover_a_counterspell() {
    let db = integration_card_db();
    let lands = ["Island", "Island", "Forest", "Forest"];
    let answer = timing_answer(
        &db,
        LIKELY_ANSWER,
        &lands,
        &["Heroic Intervention"],
        OPPONENT_LIFE,
        5,
        None,
    )
    .0;
    assert_eq!(answer, None);
}

/// Essence Scatter ("Counter target creature spell.") cannot counter the opponent's Counterspell
/// (CR 115.1a: a spell targets only what its "target [something]" names), so four Islands and Essence
/// Scatter are no cover: the seat still waits.
#[test]
fn a_creature_counter_does_not_cover_a_counterspell() {
    let db = integration_card_db();
    let answer = timing_answer(
        &db,
        LIKELY_ANSWER,
        &["Island"; 4],
        &["Essence Scatter"],
        OPPONENT_LIFE,
        5,
        None,
    )
    .0;
    assert_eq!(answer, None);
}

/// Whether the seat waits reads only what it may know of the opponent: its open mana, hand
/// size and the cards it has shown. Across from an opponent who has shown nothing, the seat goes
/// off; three Counterspells in its hand (CR 402.3) in place of Islands, or ten more cards in its
/// library (CR 401.2), all Counterspells, are hidden, and decide alike. Read, either would hold the line.
#[test]
fn whether_a_seat_holds_its_line_does_not_depend_on_hidden_cards() {
    let db = integration_card_db();
    let answer = |across| timing_answer(&db, across, TWO_ISLANDS, &[], OPPONENT_LIFE, 5, None).0;
    let unshown = Across {
        graveyard: &[],
        ..LIKELY_ANSWER
    };
    assert_eq!(answer(unshown).as_deref(), GOES_OFF);
    let in_hand = Across {
        hand: &["Counterspell", "Counterspell", "Counterspell"],
        ..unshown
    };
    assert_eq!(answer(in_hand).as_deref(), GOES_OFF);
    let in_library = Across {
        library: &["Counterspell"; 10],
        ..unshown
    };
    assert_eq!(answer(in_library).as_deref(), GOES_OFF);
}

// ---------------------------------------------------------------------------------------------
// Tainted Pact over a singleton library: a walk whose answers no hidden order changes.
// ---------------------------------------------------------------------------------------------

/// The catalog entry of the Tainted Pact tests.
fn pact_combo() -> CatalogCombo {
    combo("pact", &["Thassa's Oracle", "Tainted Pact"])
}

/// A game with nothing drawn yet: Thassa's Oracle, Tainted Pact and one each of five lands in
/// P0's library over thirty distinct names, and `extra` cards with them, the deck list
/// registered and the card database attached. P0 to act in its first main phase.
fn undrawn_pact(db: &CardDatabase, extra: &[&str]) -> GameState {
    let mut board = Board::with_p0_library(db, 2, &DISTINCT_LIBRARY);
    for card in [
        "Thassa's Oracle",
        "Tainted Pact",
        "Island",
        "Snow-Covered Island",
        "Swamp",
        "Snow-Covered Swamp",
        "Sunken Hollow",
    ]
    .iter()
    .chain(extra)
    {
        board.library(card);
    }
    board.knows_its_deck();
    board.reads_the_card_database();
    let mut state = board.build();
    state.loop_detection = LoopDetectionMode::Interactive;
    state
}

/// CR 401.1 + CR 608.2c: a rehearsal of Thassa's Oracle with Tainted Pact over a deck list with
/// no two cards of a name wins: the Pact exiles the library, keeps its last card, and the Oracle
/// sees an empty library. A second Brainstorm on the list may be exiled twice, so the walk's end
/// rests on hidden order (CR 401.2), and the same rehearsal finds no win.
#[test]
fn a_rehearsal_wins_with_tainted_pact_over_a_singleton_deck() {
    let db = integration_card_db();
    let Some(Rehearsal::Wins { with, cast, .. }) =
        rehearse(&undrawn_pact(&db, &["Brainstorm"]), P0, &pact_combo())
    else {
        panic!("the singleton rehearsal wins");
    };
    assert!(with.is_empty());
    let mut cast = cast;
    cast.sort();
    assert_eq!(cast, ["Tainted Pact", "Thassa's Oracle"]);
    assert_eq!(
        rehearse(
            &undrawn_pact(&db, &["Brainstorm", "Brainstorm"]),
            P0,
            &pact_combo()
        ),
        Some(Rehearsal::NoWin)
    );
}

/// P0's first main-phase decision with Thassa's Oracle and Tainted Pact in hand, three Islands
/// and two Swamps, over thirty distinct names with its deck list registered, across from
/// `across`; the session holds the rehearsed combo. Returns the answer, labelled ([`label`]).
fn pact_timing_answer(db: &CardDatabase, across: Across) -> Option<String> {
    let mut board = Board::with_p0_library(db, 2, &DISTINCT_LIBRARY);
    board.hand("Thassa's Oracle");
    board.hand("Tainted Pact");
    board.lands("Island", 3);
    board.lands("Swamp", 2);
    for card in across.hand {
        board.scenario.add_real_card(P1, card, Zone::Hand, db);
    }
    for card in across.graveyard {
        board.scenario.add_real_card(P1, card, Zone::Graveyard, db);
    }
    let mut tapped = Vec::new();
    for index in 0..across.open + across.tapped {
        let island = board
            .scenario
            .add_real_card(P1, "Island", Zone::Battlefield, db);
        if index >= across.open {
            tapped.push(island);
        }
    }
    board.knows_its_deck();
    board.reads_the_card_database();
    let mut state = board.build();
    state.loop_detection = LoopDetectionMode::Interactive;
    state.turn_number = 5;
    for island in tapped {
        state.objects.get_mut(&island).expect("P1's Island").tapped = true;
    }
    let entry = pact_combo();
    let rehearsed = Rehearsal::Wins {
        with: Vec::new(),
        cast: entry.cards.clone(),
        setup: Vec::new(),
        makes: Vec::new(),
        finish: Vec::new(),
    };
    let session = Arc::new(
        AiSession::from_game(&state)
            .with_combos(P0, vec![entry.clone()])
            .with_rehearsals(P0, [(entry.id.clone(), rehearsed)]),
    );
    label(&state, &p0_answer_with(&state, &session))
}

/// The certified Tainted Pact line goes through the go-off gate like any other: across from an
/// opponent with two Islands open who has shown three Counterspells, both of the line's spells
/// can be countered (CR 701.6a) and the seat holds it back; across from the same opponent
/// tapped out, it goes off.
#[test]
fn a_seat_holds_or_plays_its_tainted_pact_line_by_the_answers_it_can_see() {
    let db = integration_card_db();
    assert_eq!(pact_timing_answer(&db, LIKELY_ANSWER), None);
    let goes_off = pact_timing_answer(&db, TAPPED_OUT).expect("the seat plays its line");
    assert!(goes_off.starts_with("cast "), "{goes_off}");
}

// ---------------------------------------------------------------------------------------------
// The decision contract: what a certified line may submit beyond the candidate sample.
// ---------------------------------------------------------------------------------------------

/// Basalt Monolith's two activations on the Basalt Monolith board: the mana ability and the
/// untap.
fn basalt_abilities(state: &GameState) -> (GameAction, GameAction) {
    let monolith = state
        .objects
        .iter()
        .find(|(_, object)| object.name == "Basalt Monolith")
        .map(|(id, _)| *id)
        .expect("Basalt Monolith is on the board");
    let activate = |ability_index| GameAction::ActivateAbility {
        source_id: monolith,
        ability_index,
        payment_mode: CastPaymentMode::Auto,
    };
    let mana = engine::game::mana_sources::activatable_mana_actions_for_player(state, P0)
        .into_iter()
        .find(|action| {
            matches!(action, GameAction::ActivateAbility { source_id, .. } if *source_id == monolith)
        })
        .expect("the untapped Monolith's mana ability is activatable");
    let untap = [0, 1]
        .into_iter()
        .map(activate)
        .find(|action| *action != mana)
        .expect("the other ability");
    (mana, untap)
}

/// CR 605.3a: a permanent's mana ability is in the seat's priority domain though the
/// candidate sample leaves it out, and only for the seat that holds priority.
#[test]
fn the_decision_contract_admits_a_permanents_mana_ability_at_priority() {
    let db = integration_card_db();
    let state = basalt_power_artifact_ballista(&db);
    let (mana, _) = basalt_abilities(&state);
    let contract = AiDecisionContract::issue(&state, P0);
    assert!(
        !contract
            .candidates
            .iter()
            .any(|candidate| candidate.action == mana),
        "the sample leaves the mana ability out"
    );
    assert!(contract.contains_action(&state, &mana));

    // An activation the mana enumerator does not list is still refused.
    let GameAction::ActivateAbility { source_id, .. } = mana else {
        unreachable!("a mana ability activation");
    };
    let unlisted = GameAction::ActivateAbility {
        source_id,
        ability_index: 99,
        payment_mode: CastPaymentMode::Auto,
    };
    assert!(!contract.contains_action(&state, &unlisted));
    // The seat without priority gets nothing from this.
    assert!(!AiDecisionContract::issue(&state, P1).contains_action(&state, &mana));
}

/// CR 732.2a: at an offer for an unbounded loop the sample publishes no count for the seat to
/// take, and the contract admits each count from one to the offer's capacity with the
/// engine's own declaration, and none outside it.
#[test]
fn the_decision_contract_admits_a_count_within_an_unbounded_offers_capacity() {
    let db = integration_card_db();
    let mut state = basalt_power_artifact_ballista(&db);
    state.loop_detection = LoopDetectionMode::Interactive;
    let (mana, untap) = basalt_abilities(&state);
    let apply = |state: &mut GameState, action: GameAction| {
        engine::game::engine::apply_as_current_for_simulation(state, action)
            .expect("the reducer takes the action");
    };
    // Tap for mana and untap, lap after lap, declining any offer only to repeat a step,
    // until the engine offers the loop itself.
    let turn = state.turn_number;
    let mut laps = [mana, untap].into_iter().cycle();
    let (capacity, suggestion) = loop {
        match &state.waiting_for {
            WaitingFor::LoopShortcut {
                certificate,
                schema,
                declaration,
                ..
            } if certificate.win_kind == Some(WinKind::Advantage) => {
                break (
                    schema.deliverable_capacity,
                    schema.suggestion(declaration.as_ref()).cloned(),
                );
            }
            WaitingFor::LoopShortcut { .. } => apply(&mut state, GameAction::DeclineShortcut),
            WaitingFor::Priority { player } if *player == P0 && state.stack.is_empty() => {
                let next = laps.next().expect("a cycle does not end");
                apply(&mut state, next);
            }
            WaitingFor::Priority { .. } => apply(&mut state, GameAction::PassPriority),
            other => panic!("an unexpected prompt on the way to the offer: {other:?}"),
        }
        assert_eq!(
            state.turn_number, turn,
            "the engine offered no loop for Basalt Monolith under Power Artifact"
        );
    };

    let declare = |count| GameAction::DeclareShortcut {
        count: IterationCount::Fixed(count),
        template: suggestion.clone(),
    };
    let contract = AiDecisionContract::issue(&state, P0);
    assert!(
        !contract
            .candidates
            .iter()
            .any(|candidate| matches!(candidate.action, GameAction::DeclareShortcut { .. })),
        "the sample offers this seat only the decline"
    );
    assert!(capacity > 5);
    for count in [1, 5, capacity] {
        assert!(contract.contains_action(&state, &declare(count)), "{count}");
    }
    for count in [0, capacity + 1] {
        assert!(
            !contract.contains_action(&state, &declare(count)),
            "{count}"
        );
    }
    // Only the proposer may declare.
    assert!(!AiDecisionContract::issue(&state, P1).contains_action(&state, &declare(5)));
}

// ---------------------------------------------------------------------------------------------
// Search prototype: told only which cards make the combo, can a plain search find a line the
// engine certifies as a win? It plays P0's choices on copies of the game, restricted at
// priority to the named cards, answers for the opponent, and takes a loop shortcut the engine
// offers. Nothing here knows what any card does.
// ---------------------------------------------------------------------------------------------

/// Reducer applies one search may spend.
const SEARCH_APPLIES: usize = 4000;

/// Wall-clock time one search may spend at one depth.
const SEARCH_TIME: std::time::Duration = std::time::Duration::from_secs(25);

/// Unbounded resources one line may take before it must win with what it has.
const STAGES: usize = 2;

/// Answers tried at one of P0's prompts.
const PROMPT_BRANCHES: usize = 5;

/// Repetitions taken from an offer that names no winner (unbounded mana, tokens, triggers).
const ADVANTAGE_REPETITIONS: u32 = 60;

struct Search<'a> {
    pieces: &'a [&'a str],
    applies: usize,
    /// Choice states already searched, with the most depth each was searched to.
    seen: HashMap<u64, usize>,
    offers: Vec<String>,
    trace: bool,
    /// The depth a search restarts with once it holds an unbounded resource.
    stage: usize,
    /// Whether the settle just run took an unbounded resource.
    resource_taken: bool,
    /// When this search gives up, whatever it has left to try.
    deadline: std::time::Instant,
    /// Whether the apply or time budget ended the search before it ran out of lines.
    cut: bool,
}

enum Settled {
    Won,
    Dead,
    /// P0 has a choice to make.
    Choice(Box<GameState>),
}

impl Search<'_> {
    fn apply(&mut self, state: &mut GameState, action: GameAction) -> bool {
        self.applies += 1;
        match engine::game::engine::apply_as_current_for_simulation(state, action) {
            Ok(_) => true,
            Err(error) => {
                if self.trace {
                    println!("      apply refused: {error:?}");
                }
                false
            }
        }
    }

    fn note_offer(&mut self, text: String) {
        if !self.offers.contains(&text) {
            self.offers.push(text);
        }
    }

    /// Plays everything that is not P0's own choice: the opponent passes and accepts, P0's
    /// stack resolves, and a shortcut offer is taken when it wins or makes a resource.
    fn settle(&mut self, mut state: GameState, line: &mut Vec<String>) -> Settled {
        loop {
            if self.applies >= SEARCH_APPLIES || std::time::Instant::now() >= self.deadline {
                self.cut = true;
                return Settled::Dead;
            }
            let action = match &state.waiting_for {
                WaitingFor::GameOver { winner } => {
                    return if *winner == Some(P0) {
                        Settled::Won
                    } else {
                        Settled::Dead
                    };
                }
                WaitingFor::LoopShortcut {
                    proposer,
                    predicted_winner,
                    certificate,
                    schema,
                    declaration,
                    ..
                } if *proposer == P0 => {
                    self.note_offer(format!(
                        "winner {predicted_winner:?}, win {:?}, suggests {:?}, capacity {}, unbounded {:?}",
                        certificate.win_kind,
                        schema.iteration_count,
                        schema.deliverable_capacity,
                        certificate.unbounded,
                    ));
                    // An unbounded resource is taken for a fixed number of repetitions, and
                    // anything else (a win included) for the count the engine suggests, with
                    // the engine's own suggested declaration.
                    let resource = certificate.win_kind == Some(WinKind::Advantage);
                    let count = if resource {
                        IterationCount::Fixed(
                            ADVANTAGE_REPETITIONS.min(schema.deliverable_capacity),
                        )
                    } else {
                        schema.iteration_count.clone()
                    };
                    let declare = GameAction::DeclareShortcut {
                        count,
                        template: schema.suggestion(declaration.as_ref()).cloned(),
                    };
                    let text = label(&state, &declare).unwrap_or_default();
                    // CR 732.2b: a declaration the engine takes opens the other players'
                    // window or ends the game. One it refuses hands priority back and still
                    // returns `Ok`, so the result is read, not assumed.
                    let mut taken = state.clone();
                    let accepted = self.apply(&mut taken, declare)
                        && matches!(
                            taken.waiting_for,
                            WaitingFor::RespondToShortcut { .. } | WaitingFor::GameOver { .. }
                        );
                    if accepted {
                        line.push(text);
                        self.resource_taken |= resource;
                        state = taken;
                        continue;
                    }
                    line.push(format!("{text} refused, decline"));
                    GameAction::DeclineShortcut
                }
                WaitingFor::Priority { player } if *player == P0 => {
                    if state.stack.is_empty() {
                        return Settled::Choice(Box::new(state));
                    }
                    GameAction::PassPriority
                }
                WaitingFor::Priority { .. } => GameAction::PassPriority,
                other => {
                    let actors = other.acting_players();
                    if actors.contains(&P0) {
                        return Settled::Choice(Box::new(state));
                    }
                    let Some(actor) = actors.first().copied() else {
                        return Settled::Dead;
                    };
                    let candidates = AiDecisionContract::issue(&state, actor).candidates;
                    let accept = candidates.iter().find(|candidate| {
                        matches!(
                            candidate.action,
                            GameAction::RespondToShortcut {
                                response: ShortcutResponse::Accept
                            }
                        )
                    });
                    match accept.or(candidates.first()) {
                        Some(candidate) => candidate.action.clone(),
                        None => return Settled::Dead,
                    }
                }
            };
            if self.trace {
                let text: String = format!("{action:?}").chars().take(70).collect();
                let wait: String = format!("{:?}", state.waiting_for)
                    .chars()
                    .take(70)
                    .collect();
                println!("      settle: {text} at {wait}");
            }
            if !self.apply(&mut state, action) {
                return Settled::Dead;
            }
        }
    }

    fn is_piece(&self, state: &GameState, id: ObjectId) -> bool {
        state
            .objects
            .get(&id)
            .is_some_and(|object| self.pieces.contains(&object.name.as_str()))
    }

    /// P0's options at `state`, most promising first: at priority, casts and activations of
    /// the named cards; at a prompt, the opponent's face, then a named card, then the rest.
    fn options(&self, state: &GameState, holds_resource: bool) -> Vec<GameAction> {
        let at_priority = matches!(state.waiting_for, WaitingFor::Priority { .. });
        let mut actions: Vec<GameAction> = AiDecisionContract::issue(state, P0)
            .candidates
            .into_iter()
            .map(|candidate| candidate.action)
            .collect();
        if at_priority {
            // CR 605.3a: a mana ability may be activated whenever its controller has priority.
            // The AI's own candidates leave these out; a mana loop is made of them.
            for action in engine::game::mana_sources::activatable_mana_actions_for_player(state, P0)
            {
                if matches!(action, GameAction::ActivateAbility { .. })
                    && !actions.contains(&action)
                {
                    actions.push(action);
                }
            }
        }
        let mut ranked: Vec<((u8, u32), GameAction)> = actions
            .into_iter()
            .filter_map(|action| {
                let rank = match &action {
                    GameAction::PassPriority => return None,
                    GameAction::ActivateAbility { source_id, .. } if at_priority => {
                        if !self.is_piece(state, *source_id) {
                            return None;
                        }
                        1
                    }
                    GameAction::CastSpell { object_id, .. } if at_priority => {
                        if !self.is_piece(state, *object_id) {
                            return None;
                        }
                        // With a resource in hand the payoff comes first; before that, the
                        // loop does.
                        if holds_resource {
                            0
                        } else {
                            2
                        }
                    }
                    _ if at_priority => return None,
                    GameAction::ChooseTarget {
                        target: Some(engine::types::ability::TargetRef::Player(player)),
                    } => {
                        if *player == P1 {
                            0
                        } else {
                            3
                        }
                    }
                    GameAction::ChooseTarget {
                        target: Some(engine::types::ability::TargetRef::Object(id)),
                    } => {
                        if self.is_piece(state, *id) {
                            1
                        } else {
                            3
                        }
                    }
                    GameAction::SelectCards { cards }
                        if cards.iter().any(|id| self.is_piece(state, *id)) =>
                    {
                        1
                    }
                    GameAction::DecideOptionalEffect { accept: true } => 0,
                    GameAction::ChooseX { value } => {
                        return Some(((0, u32::MAX - *value), action));
                    }
                    _ => 2,
                };
                Some(((rank, 0), action))
            })
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        if !at_priority {
            ranked.truncate(PROMPT_BRANCHES);
        }
        ranked.into_iter().map(|(_, action)| action).collect()
    }

    fn dfs(
        &mut self,
        state: GameState,
        depth: usize,
        stages_left: usize,
        line: &mut Vec<String>,
    ) -> bool {
        let mark = line.len();
        self.resource_taken = false;
        let settled = self.settle(state, line);
        // Finding the loop and spending what it makes are two searches: the second starts
        // from the board the first one reached, with its own depth.
        let (depth, stages_left) = if self.resource_taken && stages_left > 0 {
            (self.stage, stages_left - 1)
        } else {
            (depth, stages_left)
        };
        let state = match settled {
            Settled::Won => return true,
            Settled::Dead => {
                if self.trace {
                    println!(
                        "      dead end after: {}",
                        line.last().cloned().unwrap_or_default()
                    );
                }
                line.truncate(mark);
                return false;
            }
            Settled::Choice(state) => *state,
        };
        // The serialized state: a prototype's key, slow, and blind to the loop detector's own
        // history, which is not serialized. Two boards that differ only in that history are
        // treated as one. Prompts are not keyed; each is reached from one keyed priority state.
        let hash = matches!(state.waiting_for, WaitingFor::Priority { .. }).then(|| {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            serde_json::to_vec(&state)
                .expect("a game state serializes")
                .hash(&mut hasher);
            hasher.finish()
        });
        if depth == 0
            || hash.is_some_and(|hash| {
                self.seen
                    .get(&hash)
                    .is_some_and(|searched| *searched >= depth)
            })
        {
            line.truncate(mark);
            return false;
        }
        if let Some(hash) = hash {
            self.seen.insert(hash, depth);
        }
        let options = self.options(&state, stages_left < STAGES);
        if self.trace {
            let wait: String = format!("{:?}", state.waiting_for)
                .chars()
                .take(60)
                .collect();
            println!(
                "{}[{depth}] {wait} | after: {} | options: {}",
                "  ".repeat(line.len().min(20)),
                line.last().cloned().unwrap_or_default(),
                options
                    .iter()
                    .map(|action| label(&state, action).unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join(" / "),
            );
        }
        for action in options {
            if self.applies >= SEARCH_APPLIES || std::time::Instant::now() >= self.deadline {
                self.cut = true;
                break;
            }
            let step = line.len();
            line.push(label(&state, &action).unwrap_or_default());
            let mut next = state.clone();
            if self.apply(&mut next, action) && self.dfs(next, depth - 1, stages_left, line) {
                return true;
            }
            line.truncate(step);
        }
        line.truncate(mark);
        false
    }
}

#[test]
#[ignore = "measurement, not a gate: prints one row per case"]
fn assembled_combos_found_by_a_plain_search() {
    let db = integration_card_db();
    let mut found = 0usize;
    let only = std::env::var("COMBO_ONLY").ok();
    for case in CASES {
        if only.as_ref().is_some_and(|want| !case.name.contains(want)) {
            continue;
        }
        let mut state = (case.board)(&db);
        state.loop_detection = LoopDetectionMode::Interactive;
        let mut outcome = None;
        let mut applies = 0;
        let mut cut = false;
        let mut offers = Vec::new();
        for depth in [8, 14, 20] {
            let mut search = Search {
                pieces: case.pieces,
                applies: 0,
                seen: HashMap::new(),
                offers: Vec::new(),
                stage: depth,
                resource_taken: false,
                deadline: std::time::Instant::now() + SEARCH_TIME,
                cut: false,
                trace: std::env::var("COMBO_TRACE").is_ok_and(|want| case.name.contains(&want)),
            };
            let mut line = Vec::new();
            let won = search.dfs(state.clone(), depth, STAGES, &mut line);
            applies += search.applies;
            cut |= search.cut;
            for offer in search.offers {
                if !offers.contains(&offer) {
                    offers.push(offer);
                }
            }
            if won {
                outcome = Some((depth, line));
                break;
            }
        }
        println!("\n== {}", case.name);
        match &outcome {
            Some((depth, line)) => {
                found += 1;
                println!(
                    "FOUND at depth {depth}, {applies} applies\n    {}",
                    line.join(", ")
                );
            }
            None => {
                let why = if cut {
                    "the budget ran out"
                } else {
                    "every line to this depth was tried"
                };
                println!("not found, {applies} applies ({why})");
                for candidate in AiDecisionContract::issue(&state, P0).candidates {
                    let text: String = format!("{:?}", candidate.action)
                        .chars()
                        .take(150)
                        .collect();
                    println!(
                        "    root: {} | {text}",
                        label(&state, &candidate.action).unwrap_or_default()
                    );
                }
            }
        }
        for offer in &offers {
            println!("    offer: {offer}");
        }
    }
    println!("\nfound {found} of {}", CASES.len());
}

// ---------------------------------------------------------------------------------------------
// Whole games: does knowing the deck's combo change how the seat does?
// ---------------------------------------------------------------------------------------------

/// The combo seat's list, blue-black: Basalt Monolith and Power Artifact (the catalogued combo,
/// one copy each), Walking Ballista (the payoff the catalog does not name, one copy), eight
/// tutors (six that find any card), seven card-draw spells, eighteen fair creatures and 24 lands.
fn knowledge_combo_deck() -> Vec<String> {
    let mut deck: Vec<String> = Vec::new();
    let mut add = |name: &str, copies: usize| {
        deck.extend(std::iter::repeat_n(name.to_string(), copies));
    };
    add("Basalt Monolith", 1);
    add("Power Artifact", 1);
    add("Walking Ballista", 1);
    add("Demonic Tutor", 4);
    add("Beseech the Mirror", 2);
    add("Fabricate", 2);
    add("Sign in Blood", 3);
    add("Divination", 2);
    add("Preordain", 2);
    add("Walking Corpse", 4);
    add("Gifted Aetherborn", 4);
    add("Barony Vampire", 4);
    add("Dross Crocodile", 3);
    add("Bane Alley Blackguard", 3);
    add("Island", 12);
    add("Swamp", 12);
    deck
}

/// A fair red-green creature deck. Lightning Bolt is its only instant, and it cannot touch the
/// combo's artifacts.
fn knowledge_fair_deck() -> Vec<String> {
    let mut deck: Vec<String> = Vec::new();
    let mut add = |name: &str, copies: usize| {
        deck.extend(std::iter::repeat_n(name.to_string(), copies));
    };
    add("Llanowar Elves", 4);
    add("Grizzly Bears", 4);
    add("Balduvian Bears", 4);
    add("Centaur Courser", 4);
    add("Alpine Grizzly", 4);
    add("Hill Giant", 4);
    add("Elvish Warrior", 4);
    add("Lightning Bolt", 4);
    add("Shivan Dragon", 2);
    add("Fire Elemental", 2);
    add("Mountain", 12);
    add("Forest", 12);
    deck
}

/// A blue-red deck that can answer the combo: Counterspell ("Counter target spell."), Negate
/// ("Counter target noncreature spell.") and Essence Scatter ("Counter target creature spell.")
/// for the line's spells (CR 701.6a), Shatter ("Destroy target artifact.") and Abrade ("Choose
/// one — Abrade deals 3 damage to target creature. / Destroy target artifact.") for its
/// artifacts, Lightning Bolt, and creatures.
fn knowledge_interactive_deck() -> Vec<String> {
    let mut deck: Vec<String> = Vec::new();
    let mut add = |name: &str, copies: usize| {
        deck.extend(std::iter::repeat_n(name.to_string(), copies));
    };
    add("Counterspell", 4);
    add("Negate", 3);
    add("Essence Scatter", 3);
    add("Abrade", 3);
    add("Shatter", 2);
    add("Lightning Bolt", 4);
    add("Wind Drake", 4);
    add("Man-o'-War", 3);
    add("Air Elemental", 3);
    add("Hill Giant", 4);
    add("Fire Elemental", 3);
    add("Island", 12);
    add("Mountain", 12);
    deck
}

const KNOWLEDGE_PIECES: [&str; 3] = ["Basalt Monolith", "Power Artifact", "Walking Ballista"];

/// The combo the catalog names for the combo seat's list.
fn knowledge_combo() -> CatalogCombo {
    combo(
        "basalt-power-artifact",
        &["Basalt Monolith", "Power Artifact"],
    )
}

/// The seat across from the combo seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opponent {
    /// [`knowledge_fair_deck`]: nothing in it answers the line.
    Fair,
    /// [`knowledge_interactive_deck`]: counterspells and artifact removal.
    Interactive,
}

impl Opponent {
    fn deck(self) -> Vec<String> {
        match self {
            Opponent::Fair => knowledge_fair_deck(),
            Opponent::Interactive => knowledge_interactive_deck(),
        }
    }
}

/// What the combo seat was told before the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Knowledge {
    /// Nothing: the AI as it was before catalogued combos.
    None,
    /// The catalogued combo, and that rehearsing it showed no win: it plays the combo when it
    /// happens to hold it, and does not look for it. This is the AI before rehearsals.
    ComboNotLookedFor,
    /// The catalogued combo, rehearsed in the game's first turns.
    Rehearsed,
    /// The catalogued combo and what rehearsing it once before any game showed
    /// ([`rehearse_before_game`]), handed to every game as a host hands it: the seat pursues
    /// the combo from its opening hand.
    KnownBeforeGame,
}

#[derive(Debug, Default)]
struct WholeGame {
    winner: Option<PlayerId>,
    turn: u32,
    /// The combo seat declared a loop shortcut.
    looped: bool,
    /// The combo seat took one of the pieces with a library search.
    tutored_pieces: usize,
    /// The combo seat held all three pieces at once, somewhere it could use them.
    assembled: bool,
    /// Times a piece or the payoff went from the combo seat's hand, library or battlefield to
    /// its graveyard or exile by the seat's own choice: during a decision of its own other than
    /// passing priority (a discard to hand size, a sacrifice, a cost, a dig or surveil), or from
    /// combat damage (CR 510.2) in a combat it sent the piece into as an attacker or a blocker.
    /// An opponent's spell or ability that removes it is not the seat's choice.
    pieces_given_up: usize,
    /// The combo seat lost while it held all three pieces somewhere it could use them.
    lost_while_assembled: bool,
    /// Times an opponent cast a spell or activated an ability while the combo seat held a
    /// certified line, and the line did not win: the seat dropped it
    /// (`AiSession::certified_lines_dropped`), or the game ended with the seat not winning.
    went_off_into_answer: usize,
    rehearsals: Vec<(String, Rehearsal)>,
}

/// A two-player game at 20 life between the combo seat (P0) and `opponent`'s list (P1), loop
/// detection on (CR 732.2a), started with `first` to play and its opening hands drawn.
fn knowledge_game(
    db: &CardDatabase,
    seed: u64,
    opponent: Vec<String>,
    first: PlayerId,
) -> GameState {
    use engine::game::deck_loading::{
        load_and_hydrate_decks, resolve_deck_list, DeckList, PlayerDeckList,
    };

    let payload = resolve_deck_list(
        db,
        &engine::database::ComboTable::default(),
        &DeckList {
            player: PlayerDeckList {
                main_deck: knowledge_combo_deck(),
                ..Default::default()
            },
            opponent: PlayerDeckList {
                main_deck: opponent,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let mut state = GameState::new_two_player(seed);
    load_and_hydrate_decks(&mut state, &payload, Some(db));
    state.loop_detection = LoopDetectionMode::Interactive;
    engine::game::engine::start_game_with_starting_player(&mut state, first);
    state
}

/// CR 117.1a: `player`'s own main phase, the stack empty, `player` to act: where a rehearsal
/// starts.
fn at_open_main(state: &GameState, player: PlayerId) -> bool {
    state.active_player == player
        && state.stack.is_empty()
        && matches!(state.phase, Phase::PreCombatMain | Phase::PostCombatMain)
        && matches!(state.waiting_for, WaitingFor::Priority { player: to_act } if to_act == player)
}

/// What a host learns about the combo seat's list before its first game, as Yama's
/// `Engine::learn_combos` does: a practice game of the list against itself, the combo seat
/// first, played by the AI to the seat's first open main phase, where the combo is rehearsed.
fn rehearse_before_game(db: &CardDatabase) -> Vec<(String, Rehearsal)> {
    const PRACTICE_SEED: u64 = 1;
    const PRACTICE_ACTIONS: usize = 200;

    let mut state = knowledge_game(db, PRACTICE_SEED, knowledge_combo_deck(), P0);
    let session = Arc::new(AiSession::from_game(&state));
    let config = create_config_for_players(AiDifficulty::Medium, Platform::Native, 2)
        .into_measurement(PRACTICE_SEED);
    let ai_players: HashSet<PlayerId> = [P0, P1].into_iter().collect();
    let ai_configs: HashMap<PlayerId, _> =
        [(P0, config.clone()), (P1, config)].into_iter().collect();
    let mut rng = SmallRng::seed_from_u64(PRACTICE_SEED);
    for _ in 0..PRACTICE_ACTIONS {
        if at_open_main(&state, P0) {
            break;
        }
        if run_ai_action(&mut state, &ai_players, &ai_configs, &mut rng, &session).is_break() {
            break;
        }
    }
    assert!(
        at_open_main(&state, P0),
        "the practice game did not reach the combo seat's first main phase"
    );
    let combo = knowledge_combo();
    let rehearsal = rehearse(&state, P0, &combo);
    // The arm measures a seat that knows its combo wins. Anything else would leave the seat
    // to rehearse in the game, the `Rehearsed` arm under another name.
    assert!(
        matches!(rehearsal, Some(Rehearsal::Wins { .. })),
        "the rehearsal before the first game showed no win: {rehearsal:?}"
    );
    rehearsal
        .map(|rehearsal| (combo.id.clone(), rehearsal))
        .into_iter()
        .collect()
}

/// The combo seat's copy of `name`, if it has one.
fn piece_object<'a>(state: &'a GameState, name: &str) -> Option<&'a GameObject> {
    state
        .objects
        .values()
        .find(|object| object.name == name && object.owner == P0)
}

/// Where the combo seat's copy of `name` is, if it has one.
fn piece_zone(state: &GameState, name: &str) -> Option<Zone> {
    piece_object(state, name).map(|object| object.zone)
}

/// The combo seat's copy of `name`, by id, if it has one.
fn piece_id(state: &GameState, name: &str) -> Option<ObjectId> {
    piece_object(state, name).map(|object| object.id)
}

/// One whole game between the combo seat and `opponent`, Medium AI on both. Odd seeds let the
/// opponent go first. `known` is what [`rehearse_before_game`] showed, for
/// [`Knowledge::KnownBeforeGame`]. `trace` prints the combo seat's decisions about its pieces.
fn whole_game(
    db: &CardDatabase,
    seed: u64,
    knowledge: Knowledge,
    opponent: Opponent,
    known: &[(String, Rehearsal)],
    trace: bool,
) -> WholeGame {
    const TURN_CAP: u32 = 30;
    const ACTION_CAP: usize = 6000;

    let first = if seed.is_multiple_of(2) { P0 } else { P1 };
    let mut state = knowledge_game(db, seed, opponent.deck(), first);

    let combo = knowledge_combo();
    let session = AiSession::from_game(&state);
    let session = match knowledge {
        Knowledge::None => session,
        Knowledge::ComboNotLookedFor => session
            .with_combos(P0, vec![combo.clone()])
            .with_rehearsals(P0, [(combo.id.clone(), Rehearsal::NoWin)]),
        Knowledge::Rehearsed => session.with_combos(P0, vec![combo.clone()]),
        Knowledge::KnownBeforeGame => session
            .with_combos(P0, vec![combo.clone()])
            .with_rehearsals(P0, known.iter().cloned()),
    };
    let session = Arc::new(session);
    let config =
        create_config_for_players(AiDifficulty::Medium, Platform::Native, 2).into_measurement(seed);
    let ai_players: HashSet<PlayerId> = [P0, P1].into_iter().collect();
    let ai_configs: HashMap<PlayerId, _> =
        [(P0, config.clone()), (P1, config)].into_iter().collect();
    let mut rng = SmallRng::seed_from_u64(seed);

    let piece = |state: &GameState, id: &ObjectId| {
        state
            .objects
            .get(id)
            .is_some_and(|object| KNOWLEDGE_PIECES.iter().any(|name| object.name == *name))
    };
    let held = |state: &GameState| {
        KNOWLEDGE_PIECES.iter().all(|name| {
            state.objects.values().any(|object| {
                object.name == *name
                    && object.owner == P0
                    && matches!(object.zone, Zone::Hand | Zone::Battlefield)
            })
        })
    };
    let gone = |zone: Option<Zone>| matches!(zone, Some(Zone::Graveyard | Zone::Exile));

    let mut game = WholeGame::default();
    let mut actions = 0;
    // The pieces the combo seat sent into this combat, as attackers or blockers.
    let mut in_combat: HashSet<&str> = HashSet::new();
    // Whether the combo seat holds a certified line, how many it has dropped, and whether an
    // opponent acted while it held the one it holds.
    let mut line = false;
    let mut dropped = 0;
    let mut answered = false;
    loop {
        if let WaitingFor::GameOver { winner } = &state.waiting_for {
            game.winner = *winner;
            // An answer that ended the game: the line was never dropped.
            if line && answered && *winner != Some(P0) {
                game.went_off_into_answer += 1;
            }
            break;
        }
        if state.turn_number > TURN_CAP || actions >= ACTION_CAP {
            break;
        }
        game.assembled |= held(&state);
        let Some((owner, _)) = phase_ai::auto_play::eligible_ai_decision(&state, &ai_players)
        else {
            break;
        };
        let searching = matches!(state.waiting_for, WaitingFor::SearchChoice { .. });
        let before = state.clone();
        match run_ai_action(&mut state, &ai_players, &ai_configs, &mut rng, &session) {
            ControlFlow::Continue(result) => {
                actions += 1;
                if trace && owner == P0 {
                    let touches_piece = match &result.action {
                        GameAction::CastSpell { object_id, .. } => piece(&before, object_id),
                        GameAction::ActivateAbility { source_id, .. } => piece(&before, source_id),
                        GameAction::SelectCards { cards } => {
                            cards.iter().any(|id| piece(&before, id))
                        }
                        GameAction::ChooseX { .. } | GameAction::DeclareShortcut { .. } => true,
                        _ => false,
                    };
                    let tutor = matches!(&result.action, GameAction::CastSpell { object_id, .. }
                        if before.objects.get(object_id).is_some_and(|o| ["Demonic Tutor", "Beseech the Mirror", "Fabricate"].contains(&o.name.as_str())));
                    if touches_piece || tutor || searching {
                        let zones: Vec<String> = KNOWLEDGE_PIECES
                            .iter()
                            .map(|name| {
                                let zone = piece_zone(&before, name)
                                    .map_or("-".to_string(), |zone| format!("{zone:?}"));
                                format!("{}={zone}", &name[..4])
                            })
                            .collect();
                        eprintln!(
                            "  t{} {:?} {:?} [{}] {}",
                            before.turn_number,
                            knowledge,
                            opponent,
                            zones.join(" "),
                            label(&before, &result.action).unwrap_or_else(|| format!(
                                "{:?}",
                                result.action
                            )
                            .chars()
                            .take(120)
                            .collect())
                        );
                    }
                }
                if owner == P0 {
                    match &result.action {
                        GameAction::DeclareShortcut { .. } => game.looped = true,
                        GameAction::SelectCards { cards } if searching => {
                            game.tutored_pieces +=
                                cards.iter().filter(|id| piece(&before, id)).count();
                        }
                        GameAction::DeclareAttackers { attacks, .. } => {
                            in_combat.extend(KNOWLEDGE_PIECES.iter().copied().filter(|name| {
                                attacks.iter().any(|(id, _)| {
                                    before.objects.get(id).is_some_and(|o| o.name == *name)
                                })
                            }))
                        }
                        GameAction::DeclareBlockers { assignments } => {
                            in_combat.extend(KNOWLEDGE_PIECES.iter().copied().filter(|name| {
                                assignments.iter().any(|(id, _)| {
                                    before.objects.get(id).is_some_and(|o| o.name == *name)
                                })
                            }))
                        }
                        _ => {}
                    }
                }
                // A piece the combo seat gave up: one it chose to lose in a decision of its
                // own, or one it sent into this combat that combat damage killed (CR 510.2).
                let chose = owner == P0 && !matches!(result.action, GameAction::PassPriority);
                for name in KNOWLEDGE_PIECES {
                    let (was, now) = (piece_zone(&before, name), piece_zone(&state, name));
                    let kept = matches!(was, Some(Zone::Hand | Zone::Library | Zone::Battlefield));
                    let fought = in_combat.contains(name)
                        && was == Some(Zone::Battlefield)
                        && piece_id(&before, name).is_some_and(|id| {
                            result.events.iter().any(|event| {
                                matches!(event, GameEvent::DamageDealt {
                                    target: TargetRef::Object(target),
                                    is_combat: true,
                                    ..
                                } if *target == id)
                            })
                        });
                    if kept && gone(now) && (chose || fought) {
                        game.pieces_given_up += 1;
                        if trace {
                            eprintln!(
                                "  t{} {knowledge:?} {opponent:?} gave up {name}: {:?} -> {:?}",
                                before.turn_number, was, now
                            );
                        }
                    }
                }
                if !state.phase.is_combat() {
                    in_combat.clear();
                }
                if owner == P1
                    && line
                    && matches!(
                        result.action,
                        GameAction::CastSpell { .. } | GameAction::ActivateAbility { .. }
                    )
                {
                    answered = true;
                }
                let dropped_now = session.certified_lines_dropped(P0);
                if dropped_now > dropped {
                    game.went_off_into_answer += usize::from(answered);
                    answered = false;
                    dropped = dropped_now;
                }
                line = session.certified_steps_issued(P0).is_some();
            }
            ControlFlow::Break(_) => break,
        }
    }
    game.turn = state.turn_number;
    game.lost_while_assembled = game.winner == Some(P1) && held(&state);
    game.rehearsals = session.rehearsals(P0);
    game
}

/// Whole games, the same seeds for each kind of knowledge and each opponent. Prints, per
/// opponent and arm, the combo seat's wins, how fast, how often it assembled the combo, went
/// off, tutored a piece, gave a piece up, lost with the combo assembled and dropped a line to an
/// answer, then the paired difference between arms on the same seeds.
///
/// Set `KNOWLEDGE_GAMES` for more games per arm and opponent (default 20; the PRs measure 40),
/// `KNOWLEDGE_THREADS` for more threads (default 4), `KNOWLEDGE_OPPONENT` to `fair` or
/// `interactive` for one opponent (default both), and `KNOWLEDGE_TRACE` to a seed to play only
/// that seed and trace it.
#[test]
#[ignore = "measurement, not a gate: plays whole games and prints a table"]
fn deck_knowledge_in_whole_games() {
    let games: u64 = std::env::var("KNOWLEDGE_GAMES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(20);
    let threads: usize = std::env::var("KNOWLEDGE_THREADS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    let opponents: Vec<Opponent> = match std::env::var("KNOWLEDGE_OPPONENT").as_deref() {
        Ok("fair") => vec![Opponent::Fair],
        Ok("interactive") => vec![Opponent::Interactive],
        Ok("both") | Err(_) => vec![Opponent::Fair, Opponent::Interactive],
        Ok(other) => panic!("KNOWLEDGE_OPPONENT is fair, interactive or both, not {other}"),
    };
    let traced: Option<u64> = match std::env::var("KNOWLEDGE_TRACE") {
        Ok(value) => Some(
            value
                .parse()
                .unwrap_or_else(|_| panic!("KNOWLEDGE_TRACE is a seed, not {value:?}")),
        ),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(value)) => {
            panic!("KNOWLEDGE_TRACE is a seed, not {value:?}")
        }
    };
    let seeds: Vec<u64> = match traced {
        Some(seed) => vec![seed],
        None => (1000..1000 + games).collect(),
    };
    let db = integration_card_db();
    let known = rehearse_before_game(&db);
    println!("what a rehearsal before the first game showed: {known:?}");
    let arms = [
        Knowledge::None,
        Knowledge::ComboNotLookedFor,
        Knowledge::Rehearsed,
        Knowledge::KnownBeforeGame,
    ];
    let jobs: Vec<(Opponent, Knowledge, u64)> = opponents
        .iter()
        .flat_map(|opponent| arms.iter().map(move |arm| (*opponent, *arm)))
        .flat_map(|(opponent, arm)| seeds.iter().map(move |seed| (opponent, arm, *seed)))
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(Vec::<(Opponent, Knowledge, u64, WholeGame, f64)>::new());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((opponent, arm, seed)) = jobs.get(index).copied() else {
                    break;
                };
                let started = std::time::Instant::now();
                let game = whole_game(&db, seed, arm, opponent, &known, traced == Some(seed));
                let seconds = started.elapsed().as_secs_f64();
                eprintln!(
                    "{opponent:?} {arm:?} seed {seed}: winner {:?} turn {} looped {} assembled {} tutored {} given up {} lost assembled {} answered {} ({seconds:.1}s)",
                    game.winner,
                    game.turn,
                    game.looped,
                    game.assembled,
                    game.tutored_pieces,
                    game.pieces_given_up,
                    game.lost_while_assembled,
                    game.went_off_into_answer,
                );
                results
                    .lock()
                    .unwrap()
                    .push((opponent, arm, seed, game, seconds));
            });
        }
    });
    let results = results.into_inner().unwrap();
    for opponent in &opponents {
        println!(
            "\nagainst {opponent:?}\n{:<20} {:>6} {:>6} {:>10} {:>10} {:>8} {:>9} {:>9} {:>9} {:>9} {:>9} {:>8}",
            "knowledge",
            "games",
            "wins",
            "win turn",
            "assembled",
            "looped",
            "tutored",
            "given up",
            "lost asm",
            "answered",
            "undecided",
            "sec/game"
        );
        for arm in arms {
            let rows: Vec<&WholeGame> = results
                .iter()
                .filter(|row| row.0 == *opponent && row.1 == arm)
                .map(|row| &row.3)
                .collect();
            let seconds: f64 = results
                .iter()
                .filter(|row| row.0 == *opponent && row.1 == arm)
                .map(|row| row.4)
                .sum();
            let wins: Vec<u32> = rows
                .iter()
                .filter(|game| game.winner == Some(P0))
                .map(|game| game.turn)
                .collect();
            let mean_turn = if wins.is_empty() {
                f64::NAN
            } else {
                f64::from(wins.iter().sum::<u32>()) / wins.len() as f64
            };
            println!(
                "{:<20} {:>6} {:>6} {:>10.1} {:>10} {:>8} {:>9} {:>9} {:>9} {:>9} {:>9} {:>8.1}",
                format!("{arm:?}"),
                rows.len(),
                wins.len(),
                mean_turn,
                rows.iter().filter(|game| game.assembled).count(),
                rows.iter().filter(|game| game.looped).count(),
                rows.iter().map(|game| game.tutored_pieces).sum::<usize>(),
                rows.iter().map(|game| game.pieces_given_up).sum::<usize>(),
                rows.iter().filter(|game| game.lost_while_assembled).count(),
                rows.iter()
                    .map(|game| game.went_off_into_answer)
                    .sum::<usize>(),
                rows.iter().filter(|game| game.winner.is_none()).count(),
                seconds / rows.len().max(1) as f64,
            );
        }
        // The paired view: the same seeds with one arm and the next.
        let by_seed = |arm: Knowledge| -> HashMap<u64, bool> {
            results
                .iter()
                .filter(|row| row.0 == *opponent && row.1 == arm)
                .map(|row| (row.2, row.3.winner == Some(P0)))
                .collect()
        };
        for (before, after) in [
            (Knowledge::ComboNotLookedFor, Knowledge::Rehearsed),
            (Knowledge::Rehearsed, Knowledge::KnownBeforeGame),
        ] {
            let (before_wins, after_wins) = (by_seed(before), by_seed(after));
            let gained = after_wins
                .iter()
                .filter(|(seed, won)| **won && !before_wins[*seed])
                .count();
            let lost = after_wins
                .iter()
                .filter(|(seed, won)| !**won && before_wins[*seed])
                .count();
            println!(
                "same seeds, {after:?} against {before:?}: {gained} games turned into wins, {lost} wins turned into losses"
            );
        }
        if let Some(row) = results
            .iter()
            .find(|row| row.0 == *opponent && row.1 == Knowledge::Rehearsed)
        {
            println!(
                "what a rehearsal in the game showed (seed {}): {:?}",
                row.2, row.3.rehearsals
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Opening hands (CR 103.5): what the keep decision and its bottoming do with combo access.
// ---------------------------------------------------------------------------------------------

/// The tutors of the mulligan bench's lists and what each can find of the combo's three cards:
/// Fabricate ("Search your library for an artifact card, ...") finds the two artifacts; the
/// rest find any card. Measurement bookkeeping, not a decision input.
const MULLIGAN_TUTORS: [(&str, &[&str]); 6] = [
    ("Demonic Tutor", &KNOWLEDGE_PIECES),
    ("Vampiric Tutor", &KNOWLEDGE_PIECES),
    ("Grim Tutor", &KNOWLEDGE_PIECES),
    ("Imperial Seal", &KNOWLEDGE_PIECES),
    ("Beseech the Mirror", &KNOWLEDGE_PIECES),
    ("Fabricate", &["Basalt Monolith", "Walking Ballista"]),
];

/// A Commander-shaped list for the four-player arm of the mulligan bench: 99 cards, singleton
/// but for basic lands, holding the combo's three cards and six tutors.
fn commander_combo_list() -> Vec<String> {
    let mut deck: Vec<String> = KNOWLEDGE_PIECES
        .iter()
        .map(|card| card.to_string())
        .collect();
    deck.extend(MULLIGAN_TUTORS.iter().map(|(tutor, _)| tutor.to_string()));
    for card in [
        "Counterspell",
        "Negate",
        "Essence Scatter",
        "Mana Leak",
        "Cancel",
        "Swan Song",
        "Doom Blade",
        "Go for the Throat",
        "Murder",
        "Hero's Downfall",
        "Dismember",
        "Fatal Push",
        "Snuff Out",
        "Heartless Act",
        "Bloodchief's Thirst",
        "Disfigure",
        "Divination",
        "Opt",
        "Ponder",
        "Preordain",
        "Brainstorm",
        "Consider",
        "Sign in Blood",
        "Fact or Fiction",
        "Deep Analysis",
        "Think Twice",
        "Impulse",
        "Careful Study",
        "Mulldrifter",
        "Wind Drake",
        "Air Elemental",
        "Man-o'-War",
        "Phantom Monster",
        "Walking Corpse",
        "Gifted Aetherborn",
        "Barony Vampire",
        "Vampire Nighthawk",
        "Gravedigger",
        "Grave Titan",
        "Frost Titan",
        "Typhoid Rats",
        "Vampire Lacerator",
        "Nightmare",
        "Sengir Vampire",
        "Dark Confidant",
        "Plaguecrafter",
        "Mind Stone",
        "Arcane Signet",
        "Sol Ring",
        "Dimir Signet",
        "Fellwar Stone",
        "Rhystic Study",
        "Phyrexian Arena",
        "Unsummon",
    ] {
        deck.push(card.to_string());
    }
    deck.extend(std::iter::repeat_n("Island".to_string(), 18));
    deck.extend(std::iter::repeat_n("Swamp".to_string(), 18));
    assert_eq!(deck.len(), 99, "a Commander list's 99");
    deck
}

/// One of the mulligan bench's tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum MulliganTable {
    /// The whole-game bench's 60-card list against the fair deck, two players.
    Bench,
    /// [`commander_combo_list`] against three fair decks, four players (CR 103.5c: the first
    /// mulligan is free).
    Commander,
}

/// What the combo seat did with one opening hand.
#[derive(Debug, Default, Clone, Copy)]
struct OpeningHand {
    /// Mulligans taken before the keep.
    mulligans: u8,
    /// The kept hand is at most one card short of the combo, a tutor standing in for a card it
    /// can find.
    near: bool,
    /// The kept hand holds a card of the combo or a tutor that can find one.
    access: bool,
    /// Cards of the combo put on the bottom.
    pieces_bottomed: usize,
    /// Tutors put on the bottom.
    tutors_bottomed: usize,
}

/// How many of the combo's cards the seat's `hand` (by name) is still short, a tutor standing
/// in for one card it can find, each tutor once; and whether it has any access at all.
fn bench_hand_access(hand: &[String]) -> (usize, bool) {
    let mut missing: Vec<&str> = KNOWLEDGE_PIECES
        .iter()
        .copied()
        .filter(|piece| !hand.iter().any(|card| card == piece))
        .collect();
    let pieces = KNOWLEDGE_PIECES.len() - missing.len();
    let mut tutors: Vec<&[&str]> = hand
        .iter()
        .filter_map(|card| {
            MULLIGAN_TUTORS
                .iter()
                .find(|(tutor, _)| tutor == card)
                .map(|(_, finds)| *finds)
        })
        .collect();
    // The narrowest tutor takes its card first: enough for these lists' tutors.
    tutors.sort_by_key(|finds| finds.len());
    let mut tutored = 0;
    for finds in tutors {
        if let Some(index) = missing.iter().position(|card| finds.contains(card)) {
            missing.remove(index);
            tutored += 1;
        }
    }
    (missing.len(), pieces + tutored > 0)
}

/// Deals the combo seat's opening hand at `table` for `seed` and plays every seat's mulligan
/// decisions (CR 103.5) through the AI; the combo seat holds the combo catalogued, rehearsed
/// before the game to `known` when given.
fn opening_hand_at(
    db: &CardDatabase,
    table: MulliganTable,
    seed: u64,
    known: Option<&[(String, Rehearsal)]>,
) -> OpeningHand {
    use engine::game::deck_loading::{
        load_and_hydrate_decks, resolve_deck_list, DeckList, PlayerDeckList,
    };
    let (players, combo_list) = match table {
        MulliganTable::Bench => (2u8, knowledge_combo_deck()),
        MulliganTable::Commander => (4u8, commander_combo_list()),
    };
    let deck = |main_deck: Vec<String>| PlayerDeckList {
        main_deck,
        ..Default::default()
    };
    let payload = resolve_deck_list(
        db,
        &engine::database::ComboTable::default(),
        &DeckList {
            player: deck(combo_list),
            opponent: deck(knowledge_fair_deck()),
            ai_decks: (2..players).map(|_| deck(knowledge_fair_deck())).collect(),
            ..Default::default()
        },
    );
    let mut state = if players == 2 {
        GameState::new_two_player(seed)
    } else {
        GameState::new(
            engine::types::format::FormatConfig::standard(),
            players,
            seed,
        )
    };
    load_and_hydrate_decks(&mut state, &payload, Some(db));
    let first = PlayerId((seed % u64::from(players)) as u8);
    engine::game::engine::start_game_with_starting_player(&mut state, first);

    let combo = knowledge_combo();
    let mut session = AiSession::from_game(&state).with_combos(P0, vec![combo]);
    if let Some(known) = known {
        session = session.with_rehearsals(P0, known.iter().cloned());
    }
    let session = Arc::new(session);
    let config = create_config_for_players(AiDifficulty::Medium, Platform::Native, players)
        .into_measurement(seed);
    let seats: Vec<PlayerId> = (0..players).map(PlayerId).collect();
    let ai_players: HashSet<PlayerId> = seats.iter().copied().collect();
    let ai_configs: HashMap<PlayerId, _> =
        seats.iter().map(|seat| (*seat, config.clone())).collect();
    let mut rng = SmallRng::seed_from_u64(seed);
    let tutor = |name: &str| MULLIGAN_TUTORS.iter().any(|(tutor, _)| *tutor == name);

    let mut hand = OpeningHand::default();
    for _ in 0..200 {
        if !matches!(
            state.waiting_for,
            WaitingFor::MulliganDecision { .. } | WaitingFor::OpeningHandBottomCards { .. }
        ) {
            break;
        }
        let Some((owner, _)) = phase_ai::auto_play::eligible_ai_decision(&state, &ai_players)
        else {
            break;
        };
        let before = state.clone();
        let ControlFlow::Continue(result) =
            run_ai_action(&mut state, &ai_players, &ai_configs, &mut rng, &session)
        else {
            break;
        };
        if owner != P0 {
            continue;
        }
        match &result.action {
            GameAction::MulliganDecision {
                choice: MulliganChoice::Mulligan,
            } => hand.mulligans += 1,
            GameAction::SelectCards { cards } => {
                for card in cards {
                    let name = object_name(&before, *card);
                    hand.pieces_bottomed += usize::from(KNOWLEDGE_PIECES.contains(&name.as_str()));
                    hand.tutors_bottomed += usize::from(tutor(&name));
                }
            }
            _ => {}
        }
    }
    let kept: Vec<String> = state.players[0]
        .hand
        .iter()
        .map(|card| object_name(&state, *card))
        .collect();
    let (short, access) = bench_hand_access(&kept);
    hand.near = short <= 1;
    hand.access = access;
    hand
}

/// Seeded opening hands through the real mulligan decision, for the whole-game bench's list
/// (two players) and a Commander-shaped list (four players), each with the combo catalogued
/// and unrehearsed (the seat cannot tell yet whether it can play it: the AI before this
/// change) and rehearsed before the game as a host does. Prints, per table and arm, the keep
/// rate at each mulligan depth, the share of kept hands one card from the combo or nearer and
/// with any access, and the pieces and tutors bottomed per 100 hands; then the paired view.
///
/// `MULLIGAN_HANDS` sets the hands per table and arm (default 2000), `MULLIGAN_THREADS` the
/// threads (default 4).
#[test]
#[ignore = "measurement, not a gate: deals opening hands and prints a table"]
fn combo_mulligan_hands() {
    let hands: u64 = std::env::var("MULLIGAN_HANDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2000);
    let threads: usize = std::env::var("MULLIGAN_THREADS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    let db = integration_card_db();
    let known = rehearse_before_game(&db);
    let tables = [MulliganTable::Bench, MulliganTable::Commander];
    let arms = [false, true];
    let jobs: Vec<(MulliganTable, bool, u64)> = tables
        .iter()
        .flat_map(|table| arms.iter().map(move |arm| (*table, *arm)))
        .flat_map(|(table, arm)| (0..hands).map(move |seed| (table, arm, seed)))
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(HashMap::<(MulliganTable, bool, u64), OpeningHand>::new());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((table, arm, seed)) = jobs.get(index).copied() else {
                    break;
                };
                let hand = opening_hand_at(&db, table, seed, arm.then_some(known.as_slice()));
                results.lock().unwrap().insert((table, arm, seed), hand);
            });
        }
    });
    let results = results.into_inner().unwrap();
    for table in tables {
        println!(
            "\n{table:?}\n{:<12} {:>6} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>10} {:>10}",
            "arm",
            "hands",
            "keep@0",
            "keep@1",
            "keep@2",
            "keep@3+",
            "near",
            "access",
            "pieces/100",
            "tutors/100"
        );
        for arm in arms {
            let rows: Vec<&OpeningHand> = (0..hands)
                .map(|seed| &results[&(table, arm, seed)])
                .collect();
            let keep_at = |depth: u8| {
                let reached = rows.iter().filter(|hand| hand.mulligans >= depth).count();
                let kept = rows.iter().filter(|hand| hand.mulligans == depth).count();
                format!("{:.1}%", 100.0 * kept as f64 / reached.max(1) as f64)
            };
            let deeper = rows.iter().filter(|hand| hand.mulligans >= 3).count();
            let share = |pick: fn(&OpeningHand) -> bool| {
                format!(
                    "{:.1}%",
                    100.0 * rows.iter().filter(|hand| pick(hand)).count() as f64
                        / rows.len() as f64
                )
            };
            let per_100 = |pick: fn(&OpeningHand) -> usize| {
                100.0 * rows.iter().map(|hand| pick(hand)).sum::<usize>() as f64 / rows.len() as f64
            };
            println!(
                "{:<12} {:>6} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>10.1} {:>10.1}",
                if arm { "rehearsed" } else { "unrehearsed" },
                rows.len(),
                keep_at(0),
                keep_at(1),
                keep_at(2),
                deeper,
                share(|hand| hand.near),
                share(|hand| hand.access),
                per_100(|hand| hand.pieces_bottomed),
                per_100(|hand| hand.tutors_bottomed),
            );
        }
        let paired = |pick: fn(&OpeningHand) -> bool| {
            let (mut gained, mut lost) = (0, 0);
            for seed in 0..hands {
                let (before, after) = (
                    pick(&results[&(table, false, seed)]),
                    pick(&results[&(table, true, seed)]),
                );
                gained += usize::from(after && !before);
                lost += usize::from(before && !after);
            }
            (gained, lost)
        };
        let (near_gained, near_lost) = paired(|hand| hand.near);
        let (access_gained, access_lost) = paired(|hand| hand.access);
        println!(
            "same seeds, rehearsed against unrehearsed: near {near_gained} gained / {near_lost} lost; access {access_gained} gained / {access_lost} lost"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Card-name prompts (CR 201.4): a name with a reason.
// ---------------------------------------------------------------------------------------------

/// Thassa's Oracle with Demonic Consultation, the combo catalogued: the line names a card the
/// seat owns no copy of, so Consultation exiles the whole library (CR 400.3: no such card can
/// be in it), and the Oracle's enter trigger wins with X at least the library's size.
#[test]
fn a_seat_wins_with_thassas_oracle_and_demonic_consultation() {
    let db = integration_card_db();
    let oracle = case("thassa's oracle + consultation");
    let state = (oracle.board)(&db);
    let report = play_turn(
        state.clone(),
        AiDifficulty::Medium,
        LoopDetectionMode::Interactive,
        oracle.pieces,
    );
    assert_eq!(report.outcome, "WON", "{:?}", report.line);
    // The certified line gives the name, not ordinary play.
    let [named] = report.line_named.as_slice() else {
        panic!(
            "one card-name prompt, answered by the line: {:?}",
            report.named
        );
    };
    assert!(
        !state
            .objects
            .values()
            .any(|object| object.owner == P0 && object.name.eq_ignore_ascii_case(named)),
        "the line names a card P0 owns no copy of, got {named}"
    );
    assert_eq!(report.p0_library, 0, "Consultation exiled the library");
}

/// Thassa's Oracle with Demonic Consultation where the seat's own library holds the first
/// names of the card reference: the absent name sorts after at least five names the seat owns,
/// at the bottom of its library, so the engine's sample in its sorted order would put those
/// first, and naming one of them would leave cards in the library. The line still wins: it
/// tries the absent name first by rule, not by where it sorts.
#[test]
fn the_oracle_line_names_the_absent_card_whatever_sorts_first() {
    let db = integration_card_db();
    let reference = db.card_names();
    let owned_first: Vec<&str> = reference.iter().take(6).map(String::as_str).collect();
    // Below the six cards Consultation exiles first, with three Wastes under them: naming
    // any owned card finds it and leaves more cards than the Oracle's devotion of two.
    let library: Vec<&str> = std::iter::repeat_n("Wastes", 21)
        .chain(owned_first.iter().copied())
        .chain(std::iter::repeat_n("Wastes", 3))
        .collect();
    let mut board = Board::with_p0_library(&db, 2, &library);
    board.hand("Thassa's Oracle");
    board.hand("Demonic Consultation");
    board.lands("Island", 2);
    board.lands("Swamp", 1);
    let state = board.build();
    let absent = engine::ai_support::absent_card_name(&state, P0).expect("an absent name");
    let sorting_before = owned_first
        .iter()
        .filter(|name| **name < absent.as_str())
        .count();
    // Reach guard: the absent name is not the first a sorted sample would try.
    assert!(
        sorting_before >= 5,
        "{absent} sorts after only {sorting_before} owned names"
    );

    let report = play_turn(
        state,
        AiDifficulty::Medium,
        LoopDetectionMode::Interactive,
        &["Thassa's Oracle", "Demonic Consultation"],
    );
    assert_eq!(report.outcome, "WON", "{:?}", report.line);
    // The certified line gives the name, not ordinary play.
    assert_eq!(report.line_named, [absent]);
    assert_eq!(report.named, report.line_named);
}

/// CR 401.2 + CR 701.20a: P0 controls an opponent's Thassa's Oracle whose enter trigger has
/// already resolved, so the combo is live, and P0's own Oracle is the bottom card of its
/// library. Naming Thassa's Oracle with Demonic Consultation would win only because that copy
/// lies below the six cards Consultation exiles first; P0 cannot know that. So a certified line
/// never names it there: at a reveal of the seat's library until the name, only a name with no
/// copy in that library is order-independent.
#[test]
fn a_certified_line_never_names_a_card_its_revealed_library_holds() {
    let db = integration_card_db();
    let mut board = Board::with_p0_library(&db, 2, &["Wastes"; 19]);
    let borrowed = board
        .scenario
        .add_real_card(P1, "Thassa's Oracle", Zone::Battlefield, &db);
    board.hand("Demonic Consultation");
    board.library("Thassa's Oracle");
    board.lands("Island", 2);
    board.lands("Swamp", 1);
    let mut state = board.build();
    if let Some(object) = state.objects.get_mut(&borrowed) {
        object.controller = P0;
    }
    // Reach guard: the combo's pieces are P0's to use, and the library's Oracle is its bottom card.
    let library = state.library_of(P0);
    assert_eq!(
        object_name(&state, *library.last().unwrap()),
        "Thassa's Oracle"
    );
    assert_eq!(state.objects[&borrowed].controller, P0);

    let report = play_turn(
        state,
        AiDifficulty::Medium,
        LoopDetectionMode::Interactive,
        &["Thassa's Oracle", "Demonic Consultation"],
    );
    assert!(
        !report
            .line_named
            .iter()
            .any(|name| name.eq_ignore_ascii_case("Thassa's Oracle")),
        "the certified line named a card whose copy's place decides the win: {:?}",
        report.line
    );
}

/// A loop whose lap is several choices long, and only one ordering of them closes it: Phyrexian
/// Altar sacrifices Gravecrawler (not Blood Artist, which no permission casts back) for Black
/// (what Gravecrawler's recast costs; CR 106.4 empties unspent mana with the step), Blood Artist
/// drains the opponent, and Gravecrawler is cast back from the graveyard before the Altar is
/// activated again. The line takes the engine's lethal shortcut.
#[test]
fn a_seat_wins_with_a_catalogued_sacrifice_loop() {
    let db = integration_card_db();
    let altar = case("altar + gravecrawler + blood artist");
    let report = play_turn(
        (altar.board)(&db),
        AiDifficulty::Medium,
        LoopDetectionMode::Interactive,
        altar.pieces,
    );
    assert_eq!(report.outcome, "WON", "{:?}", report.line);
    assert_eq!(report.declared, 1, "the line declared the lethal shortcut");
    assert!(
        report
            .offered
            .iter()
            .any(|offer| offer.contains("LethalDamage")),
        "the engine offered the loop as lethal: {:?}",
        report.offered
    );
}

// ---------------------------------------------------------------------------------------------
// Token loops that win by attacking.
// ---------------------------------------------------------------------------------------------

/// The repetitions each shortcut P0 declared, in order.
fn declared_counts(report: &Report) -> Vec<u32> {
    report
        .line
        .iter()
        .filter_map(|(text, _)| {
            text.strip_prefix("declare Fixed(")?
                .strip_suffix(')')?
                .parse()
                .ok()
        })
        .collect()
}

/// Whether P0 declared attackers in the turn played.
fn attacked(report: &Report) -> bool {
    report
        .line
        .iter()
        .any(|(text, _)| text.starts_with("DeclareAttackers"))
}

/// CR 508.1 + CR 509.1 + CR 510.1: a loop whose every repetition makes a hasty token (CR 707.9a:
/// "except it has haste" is part of the copy) wins by attacking. Kiki-Jiki with Deceiver Exarch,
/// the opponent at 40 with an empty board: the search finds no line of its own, then takes the
/// token loop sized for the attack, passes to combat and attacks for the win.
#[test]
fn a_seat_wins_with_a_catalogued_token_loop_by_attacking() {
    let db = integration_card_db();
    let kiki = case("kiki-jiki + deceiver exarch");
    for difficulty in [AiDifficulty::Medium, AiDifficulty::Hard] {
        let report = play_turn(
            (kiki.board)(&db),
            difficulty,
            LoopDetectionMode::Interactive,
            kiki.pieces,
        );
        assert_eq!(report.outcome, "WON", "{difficulty:?}: {:?}", report.line);
        assert!(
            attacked(&report),
            "the win was an attack: {:?}",
            report.line
        );
        assert_eq!(
            declared_counts(&report).len(),
            1,
            "one take: {:?}",
            report.line
        );
    }
}

/// CR 509.1a: an untapped creature of the opponent's may block one attacker, and the line must
/// win through every block. Kiki-Jiki with Deceiver Exarch against an opponent with an untapped
/// Grizzly Bears: the seat still wins, and takes more tokens than against an empty board.
#[test]
fn a_token_loop_counts_the_defenders_blocker() {
    let db = integration_card_db();
    let mut counts = Vec::new();
    for blocker in [false, true] {
        let mut board = Board::new(&db);
        board.battlefield("Kiki-Jiki, Mirror Breaker");
        board.battlefield("Deceiver Exarch");
        board.lands("Mountain", 2);
        if blocker {
            board
                .scenario
                .add_real_card(P1, "Grizzly Bears", Zone::Battlefield, &db);
        }
        let report = play_turn(
            board.build(),
            AiDifficulty::Medium,
            LoopDetectionMode::Interactive,
            &["Kiki-Jiki, Mirror Breaker", "Deceiver Exarch"],
        );
        assert_eq!(
            report.outcome, "WON",
            "blocker {blocker}: {:?}",
            report.line
        );
        assert!(
            attacked(&report),
            "the win was an attack: {:?}",
            report.line
        );
        counts.push(declared_counts(&report));
    }
    assert!(
        counts[1].first() > counts[0].first(),
        "the take covers the blocker: {counts:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Payoffs that are not X spells: a permanent set out on the battlefield ahead of the loop.
// ---------------------------------------------------------------------------------------------

/// Phyrexian Altar ("Sacrifice a creature: Add one mana of any color.") sacrificing Gravecrawler
/// ("You may cast this card from your graveyard as long as you control a Zombie.") beside
/// Walking Corpse, a Zombie: the creature dies and comes back each time around, for nothing.
const ALTAR_LOOP: [&str; 3] = ["Phyrexian Altar", "Gravecrawler", "Walking Corpse"];

/// Kiki-Jiki, Mirror Breaker copies Felidar Guardian, whose copy blinks Kiki-Jiki: a hasty
/// token each time around.
const KIKI_LOOP: [&str; 2] = ["Kiki-Jiki, Mirror Breaker", "Felidar Guardian"];

/// A game of `players` seats with nothing drawn yet: `cards` and four of each of `lands` in
/// P0's library, its deck list registered (CR 401.1), P0 to act in its first main phase.
fn undrawn_among(db: &CardDatabase, players: u8, cards: &[&str], lands: &[&str]) -> GameState {
    let mut board = Board::with_p0_library(db, players, &[]);
    for card in cards {
        board.library(card);
    }
    for land in lands {
        for _ in 0..4 {
            board.library(land);
        }
    }
    board.knows_its_deck();
    let mut state = board.build();
    state.loop_detection = LoopDetectionMode::Interactive;
    state
}

/// `cards` and then `more`.
fn and(cards: &[&'static str], more: &[&'static str]) -> Vec<&'static str> {
    cards.iter().chain(more).copied().collect()
}

/// CR 700.4 + CR 603.2: the Altar loop kills a creature each time around, and its certificate
/// names nothing it makes without bound: nothing in play cares. With Zulaport Cutthroat
/// ("Whenever this creature or another creature you control dies, each opponent loses 1 life
/// and you gain 1 life.") still in the library, the rehearsal sets it out on the battlefield
/// ahead of the loop and wins; it is the combo's setup, not something cast after it. Without
/// it in the deck there is no win and nothing made.
#[test]
fn a_rehearsal_sets_out_a_drain_on_deaths_ahead_of_the_loop() {
    let db = integration_card_db();
    let altar = combo("altar", &ALTAR_LOOP);
    let with_zulaport = undrawn_among(
        &db,
        2,
        &and(&ALTAR_LOOP, &["Zulaport Cutthroat"]),
        &["Swamp"],
    );
    assert_eq!(
        rehearse(&with_zulaport, P0, &altar),
        Some(Rehearsal::Wins {
            with: Vec::new(),
            cast: vec!["Gravecrawler".to_string()],
            setup: vec!["Zulaport Cutthroat".to_string()],
            makes: Vec::new(),
            finish: Vec::new(),
        })
    );
    let without = undrawn_among(&db, 2, &ALTAR_LOOP, &["Swamp"]);
    assert_eq!(rehearse(&without, P0, &altar), Some(Rehearsal::NoWin));
}

/// CR 111.1 + CR 603.6a: in a four-player game (no attack is tried there) the Kiki-Jiki loop
/// makes tokens without bound and nothing spends them, so it is recorded as making tokens. With
/// Impact Tremors ("Whenever a creature you control enters, this enchantment deals 1 damage to
/// each opponent.") in the library, every token entering is damage to each opponent: the
/// rehearsal sets it out ahead of the loop and wins.
#[test]
fn a_rehearsal_sets_out_damage_on_entries_ahead_of_a_token_loop() {
    let db = integration_card_db();
    let kiki = combo("kiki", &KIKI_LOOP);
    let lands = ["Mountain", "Plains"];
    let alone = undrawn_among(&db, 4, &KIKI_LOOP, &lands);
    assert_eq!(
        rehearse(&alone, P0, &kiki),
        Some(Rehearsal::Makes {
            makes: vec![AxisKey::Tokens]
        })
    );
    let with_tremors = undrawn_among(&db, 4, &and(&KIKI_LOOP, &["Impact Tremors"]), &lands);
    assert_eq!(
        rehearse(&with_tremors, P0, &kiki),
        Some(Rehearsal::Wins {
            with: Vec::new(),
            cast: Vec::new(),
            setup: vec!["Impact Tremors".to_string()],
            makes: Vec::new(),
            finish: Vec::new(),
        })
    );
}

/// CR 401.2 + CR 406.3: P0's deck list holds the Altar loop, Zulaport Cutthroat and Swamps.
/// One Swamp and the Zulaport are where P0 cannot see them: one in its library, the other
/// exiled face down by another player's effect. Whichever is which, P0 sees the same game and
/// its rehearsal (with no result handed in) sets out the same payoff and learns the same win.
#[test]
fn a_rehearsals_payoff_does_not_depend_on_which_hidden_card_is_which() {
    let db = integration_card_db();
    let rehearsed = |zulaport_exiled: bool| {
        let mut board = Board::with_p0_library(&db, 2, &[]);
        for card in ALTAR_LOOP {
            board.library(card);
        }
        for _ in 0..4 {
            board.library("Swamp");
        }
        let (exiled, kept) = if zulaport_exiled {
            ("Zulaport Cutthroat", "Swamp")
        } else {
            ("Swamp", "Zulaport Cutthroat")
        };
        board.library(kept);
        let face_down = board.scenario.add_real_card(P0, exiled, Zone::Exile, &db);
        board.knows_its_deck();
        let mut state = board.build();
        state.objects.get_mut(&face_down).unwrap().face_down = true;
        state.loop_detection = LoopDetectionMode::Interactive;
        assert!(
            !engine::ai_support::visible_identity_test(&state, P0)(face_down),
            "fixture premise: P0 cannot see the face-down card"
        );
        rehearse(&state, P0, &combo("altar", &ALTAR_LOOP))
    };
    let exiled = rehearsed(true);
    assert_eq!(exiled, rehearsed(false));
    assert!(
        matches!(&exiled, Some(Rehearsal::Wins { setup, .. }) if setup == &["Zulaport Cutthroat"]),
        "{exiled:?}"
    );
}

/// Every search main's rehearsal runs comes before any payoff is set out. A combo of the
/// Altar loop with Thassa's Oracle and Demonic Consultation, Zulaport Cutthroat in the
/// library: set out with its permanents in play, the loop repeats and nothing wins (the
/// Oracle was put in play, so its "enters" never happened), and Zulaport set out beside it
/// would win. With every card in hand, which main tries next, the Oracle line wins by
/// itself. So the rehearsal wins as main does, with no payoff it needs.
#[test]
fn a_rehearsal_tries_every_card_in_hand_before_a_payoff() {
    let db = integration_card_db();
    let oracle = ["Thassa's Oracle", "Demonic Consultation"];
    let cards = and(&and(&ALTAR_LOOP, &oracle), &["Zulaport Cutthroat"]);
    let state = undrawn_among(&db, 2, &cards, &["Swamp", "Island"]);
    let outcome = rehearse(&state, P0, &combo("both", &and(&ALTAR_LOOP, &oracle)));
    assert!(
        matches!(
            &outcome,
            Some(Rehearsal::Wins { setup, cast, .. })
                if setup.is_empty() && cast.iter().any(|card| card == "Thassa's Oracle")
        ),
        "{outcome:?}"
    );
}

/// Goal 3, a piece lost costs something: made to discard two of four cards (Mind Rot, "Target
/// player discards two cards."), a seat pursuing Basalt Monolith + Power Artifact with both in
/// hand keeps Power Artifact, the only copy in its deck. It may let Basalt Monolith go: its
/// library still holds another. Without the progress term a piece is worth no more than any
/// card in hand, and the same seat with no catalog throws Power Artifact away.
#[test]
fn a_seat_keeps_its_combo_piece_when_made_to_discard() {
    let db = integration_card_db();
    let mut board = Board::with_real_p0_library(
        &db,
        &[
            "Wastes",
            "Wastes",
            "Walking Ballista",
            "Wastes",
            "Wastes",
            "Basalt Monolith",
        ],
    );
    board.hand("Power Artifact");
    board.hand("Basalt Monolith");
    board.hand("Walking Corpse");
    board.hand("Gifted Aetherborn");
    let rot = board
        .scenario
        .add_real_card(P1, "Mind Rot", Zone::Hand, &db);
    for _ in 0..3 {
        board
            .scenario
            .add_real_card(P1, "Swamp", Zone::Battlefield, &db);
    }
    board.knows_its_deck();
    let mut runner = board.runner();
    {
        let state = runner.state_mut();
        state.active_player = P1;
        state.priority_player = P1;
        state.waiting_for = WaitingFor::Priority { player: P1 };
    }
    drop(runner.cast(rot).target_player(P0).commit());
    pass_until(&mut runner, |waiting| {
        waiting.acting_player() == Some(P0) && !matches!(waiting, WaitingFor::Priority { .. })
    });
    let state = runner.state();
    assert!(
        matches!(
            state.waiting_for,
            WaitingFor::DiscardChoice { count: 2, .. }
        ),
        "{:?}",
        state.waiting_for
    );
    let kept = |answer: &GameAction| {
        !selected_names(state, answer)
            .iter()
            .any(|name| name == "Power Artifact")
    };
    let pursuing = p0_answer(state, true);
    assert!(kept(&pursuing), "{:?}", selected_names(state, &pursuing));
    let none = p0_answer(state, false);
    assert!(!kept(&none), "{:?}", selected_names(state, &none));
}

/// The Breach combo's cards with Lion's Eye Diamond ("Discard your hand, Sacrifice this
/// artifact: Add three mana of any one color. Activate only as an instant.") or Lotus Petal
/// ("{T}, Sacrifice this artifact: Add one mana of any color.").
fn breach_pieces(mana: &str) -> [&str; 3] {
    ["Underworld Breach", mana, "Brain Freeze"]
}

/// Underworld Breach ("Each nonland card in your graveyard has escape. The escape cost is equal
/// to the card's mana cost plus exile three other cards from your graveyard. At the beginning of
/// the end step, sacrifice this enchantment.") and Brain Freeze ("Target player mills three
/// cards. Storm") in hand, `mana` on the battlefield beside three Islands and two Mountains,
/// P0's library forty real cards with Thassa's Oracle twentieth, every other seat's 30 Wastes;
/// the deck lists registered, the card database attached and loop detection interactive.
fn breach_board(db: &CardDatabase, players: u8, mana: &str) -> GameState {
    let mut board = Board::with_p0_library(db, players, &[]);
    for index in 0..40 {
        board.library(if index == 19 {
            "Thassa's Oracle"
        } else {
            "Wastes"
        });
    }
    board.hand("Underworld Breach");
    board.hand("Brain Freeze");
    board.battlefield(mana);
    board.lands("Island", 3);
    board.lands("Mountain", 2);
    board.knows_its_deck();
    board.reads_the_card_database();
    let mut state = board.build();
    state.loop_detection = LoopDetectionMode::Interactive;
    state
}

/// The same deck with nothing drawn: every card in P0's library.
fn undrawn_breach(db: &CardDatabase, mana: &str) -> GameState {
    let mut board = Board::with_p0_library(db, 2, &[]);
    for card in breach_pieces(mana) {
        board.library(card);
    }
    for card in ["Island", "Island", "Island", "Mountain", "Mountain"] {
        board.library(card);
    }
    for index in 0..40 {
        board.library(if index == 19 {
            "Thassa's Oracle"
        } else {
            "Wastes"
        });
    }
    board.knows_its_deck();
    board.reads_the_card_database();
    let mut state = board.build();
    state.loop_detection = LoopDetectionMode::Interactive;
    state
}

/// CR 702.138a + CR 702.40a + CR 104.2b: the Breach combo is rehearsed to a win with either
/// mana artifact: the Breach is cast in the line (it is sacrificed at the beginning of the end
/// step, CR 513.1, so it never stays from an earlier turn), the copies mill the seat's own
/// library, and Thassa's Oracle, milled from where the seat could not see it, is cast from the
/// graveyard by escape: the combo's finish.
#[test]
fn a_rehearsal_wins_with_underworld_breach_through_the_oracle() {
    let db = integration_card_db();
    for mana in ["Lion's Eye Diamond", "Lotus Petal"] {
        let rehearsed = rehearse(
            &undrawn_breach(&db, mana),
            P0,
            &combo("breach", &breach_pieces(mana)),
        );
        let Some(Rehearsal::Wins { cast, finish, .. }) = &rehearsed else {
            panic!("{mana}: no win: {rehearsed:?}");
        };
        assert!(
            cast.iter().any(|card| card == "Underworld Breach"),
            "{mana}: the Breach is cast: {cast:?}"
        );
        assert_eq!(finish, &["Thassa's Oracle".to_string()], "{mana}");
    }
}

/// The Breach combo assembled with Lion's Eye Diamond, its rehearsal kept by the host: the seat
/// plays the certified line through the reducer, mills its own library, casts the Oracle from
/// the graveyard and wins. Without the rehearsal the seat has no finish it may cast from among
/// the cards it milled unseen (CR 401.2), and no line.
#[test]
fn a_seat_wins_with_its_rehearsed_breach_line() {
    let db = integration_card_db();
    let pieces = breach_pieces("Lion's Eye Diamond");
    let board = breach_board(&db, 2, pieces[1]);
    let rehearsed = rehearse(&board, P0, &combo("bench", &pieces));
    assert!(
        matches!(&rehearsed, Some(Rehearsal::Wins { finish, .. }) if !finish.is_empty()),
        "{rehearsed:?}"
    );
    let report = play_turn_rehearsed(
        board.clone(),
        AiDifficulty::Medium,
        LoopDetectionMode::Interactive,
        &pieces,
        rehearsed,
    );
    assert_eq!(report.outcome, "WON", "{:?}", report.line);
    assert_eq!(report.p0_library, 0);
    let unrehearsed = play_turn(
        board,
        AiDifficulty::Medium,
        LoopDetectionMode::Interactive,
        &pieces,
    );
    assert_ne!(unrehearsed.outcome, "WON", "{:?}", unrehearsed.line);
}

#[test]
#[ignore = "measurement, not a gate: prints one row per board and difficulty"]
fn breach_lines_played_by_the_ai() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    let db = integration_card_db();
    for (name, mana) in [
        ("breach_led_brain_freeze_oracle", "Lion's Eye Diamond"),
        ("breach_petal_brain_freeze_oracle", "Lotus Petal"),
    ] {
        let pieces = breach_pieces(mana);
        for players in [2, 4] {
            let board = breach_board(&db, players, mana);
            let started = std::time::Instant::now();
            let rehearsed = rehearse(&board, P0, &combo("bench", &pieces));
            println!(
                "\n== {name}, {players} players: rehearsal {:?} in {:?}",
                rehearsed,
                started.elapsed()
            );
            for difficulty in DIFFICULTIES {
                let started = std::time::Instant::now();
                let report = play_turn_rehearsed(
                    board.clone(),
                    *difficulty,
                    LoopDetectionMode::Interactive,
                    &pieces,
                    rehearsed.clone(),
                );
                println!(
                    "{difficulty:?}: {} | {} actions | P0 library {} | {:?}",
                    report.outcome,
                    report.actions,
                    report.p0_library,
                    started.elapsed()
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Before the first turn: the seat rehearses its combos at its first keep decision.
// ---------------------------------------------------------------------------------------------

/// The four combos of the pregame deck: Thassa's Oracle with Demonic Consultation and with
/// Tainted Pact, and Underworld Breach with Brain Freeze and either Lotus Petal or Lion's Eye
/// Diamond, finished by the Oracle cast from the graveyard.
fn pregame_combos() -> Vec<CatalogCombo> {
    vec![
        combo("consultation", &["Thassa's Oracle", "Demonic Consultation"]),
        pact_combo(),
        combo("breach-petal", &breach_pieces("Lotus Petal")),
        combo("breach-led", &breach_pieces("Lion's Eye Diamond")),
    ]
}

/// A singleton deck holding the four [`pregame_combos`], P0 to decide whether it keeps the
/// opening `hand` (CR 103.5): the rest of the deck in its library over thirty distinct names,
/// nothing on any battlefield, the deck list registered and the card database attached.
fn pregame_deck(db: &CardDatabase, hand: &[&str], waiting_for: WaitingFor) -> GameState {
    let deck = [
        "Thassa's Oracle",
        "Demonic Consultation",
        "Tainted Pact",
        "Underworld Breach",
        "Brain Freeze",
        "Lotus Petal",
        "Lion's Eye Diamond",
        "Island",
        "Snow-Covered Island",
        "Spirebluff Canal",
        "Swamp",
        "Snow-Covered Swamp",
        "Sunken Hollow",
        "Mountain",
        "Snow-Covered Mountain",
    ];
    let mut board = Board::with_p0_library(db, 2, &DISTINCT_LIBRARY);
    for card in hand {
        board.hand(card);
    }
    for card in deck.iter().filter(|card| !hand.contains(card)) {
        board.library(card);
    }
    board.knows_its_deck();
    board.reads_the_card_database();
    let mut state = board.build();
    state.turn_number = 0;
    state.waiting_for = waiting_for;
    state
}

fn p0_declares() -> WaitingFor {
    p0_declares_after(0)
}

/// P0 to decide whether it keeps, having taken `mulligans` mulligans (CR 103.5).
fn p0_declares_after(mulligans: u8) -> WaitingFor {
    WaitingFor::MulliganDecision {
        pending: vec![MulliganDecisionEntry {
            free_reveals_taken: 0,
            player: P0,
            mulligan_count: mulligans,
            phase: MulliganDecisionPhase::Declare,
        }],
        free_first_mulligan: false,
        declared: Vec::new(),
    }
}

fn p0_bottoms(count: u8) -> WaitingFor {
    WaitingFor::OpeningHandBottomCards {
        pending: vec![MulliganBottomEntry { player: P0, count }],
        reason: OpeningHandBottomReason::TinyLeadersMultiCommander,
    }
}

/// P0's session for the pregame tests: `combos` in its catalog, none rehearsed.
fn unrehearsed_session(state: &GameState, combos: Vec<CatalogCombo>) -> Arc<AiSession> {
    let mut session = AiSession::from_game(state);
    if !combos.is_empty() {
        session = session.with_combos(P0, combos);
    }
    Arc::new(session)
}

/// CR 103.5: at its first keep decision, with nothing on any battlefield, the seat rehearses
/// all four of its combos (Thassa's Oracle with Demonic Consultation and with Tainted Pact,
/// Underworld Breach with Brain Freeze and Lotus Petal or Lion's Eye Diamond) and wins with
/// each, before the first turn. The keep decision reads them at once: a hand that holds the
/// Oracle and the Consultation, in a deck whose other plans mark a hand without their cards
/// down, is kept; without the catalog it is mulliganed.
#[test]
fn a_seat_rehearses_its_combos_at_its_first_keep_decision() {
    let db = integration_card_db();
    let hand = [
        "Thassa's Oracle",
        "Demonic Consultation",
        "Island",
        "Swamp",
        "Mountain",
        "Grizzly Bears",
        "Shivan Dragon",
    ];
    let state = pregame_deck(&db, &hand, p0_declares());
    assert!(
        state.battlefield.is_empty(),
        "fixture premise: no permanent"
    );
    let mut features = features_at(CommanderBracketTier::Core);
    features.landfall.commitment = 0.9;
    features.aristocrats.commitment = 0.9;
    features.tokens_wide.commitment = 0.9;
    let with_features = |combos: Vec<CatalogCombo>| {
        let mut session = AiSession::from_game(&state);
        if !combos.is_empty() {
            session = session.with_combos(P0, combos);
        }
        session.features.insert(P0, features.clone());
        Arc::new(session)
    };

    let session = with_features(pregame_combos());
    assert!(p0_keeps(&state, &session, 2));
    let rehearsed: HashMap<String, Rehearsal> = session.rehearsals(P0).into_iter().collect();
    assert_eq!(rehearsed.len(), 4, "{rehearsed:?}");
    for combo in pregame_combos() {
        assert!(
            matches!(rehearsed.get(&combo.id), Some(Rehearsal::Wins { .. })),
            "{}: {:?}",
            combo.id,
            rehearsed.get(&combo.id)
        );
    }
    assert!(!p0_keeps(&state, &with_features(Vec::new()), 2));
}

/// CR 103.5 + TL:R 906.6: the seat's first decision is the cards it bottoms from its opening
/// hand. It rehearses its combos there too, and keeps the Oracle and the Consultation, bottoming
/// Grizzly Bears and Shivan Dragon; without the catalog it bottoms the Oracle with the Dragon.
#[test]
fn a_seat_rehearses_its_combos_before_it_bottoms_its_opening_hand() {
    let db = integration_card_db();
    let hand = [
        "Thassa's Oracle",
        "Demonic Consultation",
        "Island",
        "Swamp",
        "Mountain",
        "Grizzly Bears",
        "Shivan Dragon",
    ];
    let state = pregame_deck(&db, &hand, p0_bottoms(2));
    let session = unrehearsed_session(&state, pregame_combos());
    let mut pursuing = selected_names(&state, &p0_answer_with(&state, &session));
    pursuing.sort();
    assert_eq!(pursuing, ["Grizzly Bears", "Shivan Dragon"]);
    assert_eq!(session.rehearsals(P0).len(), 4);
    let mut plain = selected_names(
        &state,
        &p0_answer_with(&state, &unrehearsed_session(&state, Vec::new())),
    );
    plain.sort();
    assert_eq!(plain, ["Shivan Dragon", "Thassa's Oracle"]);
}

/// P0's answer to bottoming `count` cards of the opening `hand` (CR 103.5), with no catalog,
/// by card name.
fn bottomed_without_a_catalog(db: &CardDatabase, hand: &[&str], count: u8) -> Vec<String> {
    bottomed_with_features(db, hand, count, DeckFeatures::default())
}

/// P0's answer to bottoming `count` cards of the opening `hand` (CR 103.5), with no catalog and
/// the deck's `features`, by card name.
fn bottomed_with_features(
    db: &CardDatabase,
    hand: &[&str],
    count: u8,
    features: DeckFeatures,
) -> Vec<String> {
    let mut board = Board::with_p0_library(db, 2, &["Wastes"; 30]);
    for card in hand {
        board.hand(card);
    }
    board.knows_its_deck();
    let mut state = board.build();
    state.waiting_for = p0_bottoms(count);
    let mut session = AiSession::from_game(&state);
    session.features.insert(P0, features);
    let mut names = selected_names(&state, &p0_answer_with(&state, &Arc::new(session)));
    names.sort();
    names
}

/// CR 103.5: an opening hand keeps its fast mana and its cheap tutors over the spells that cost
/// more: Mox Opal (with Chrome Mox and Sol Ring, three artifacts for its metalcraft), Chrome Mox
/// (with a colored card to exile) and Sol Ring each make mana for a card or two, Vampiric Tutor
/// and Demonic Consultation find a card, and the four bottomed are the hand's four- to six-mana
/// spells.
#[test]
fn an_opening_hand_keeps_its_fast_mana_and_cheap_tutors() {
    let db = integration_card_db();
    let bottomed = bottomed_without_a_catalog(
        &db,
        &[
            "Mox Opal",
            "Chrome Mox",
            "Sol Ring",
            "Vampiric Tutor",
            "Demonic Consultation",
            "Island",
            "Swamp",
            "Wrath of God",
            "Damnation",
            "Time Warp",
            "Shivan Dragon",
        ],
        4,
    );
    assert_eq!(
        bottomed,
        ["Damnation", "Shivan Dragon", "Time Warp", "Wrath of God"]
    );
}

/// CR 103.5: fast mana is kept only up to what the hand needs. Two Forests and four one-mana
/// mana creatures are more mana than a six-card hand spends, so one of the creatures is bottomed,
/// not the hand's one spell: a three-mana payoff of the deck's plan (Tireless Tracker, a
/// landfall payoff), or an ordinary spell (Grizzly Bears).
#[test]
fn an_opening_hand_bottoms_the_fast_mana_it_does_not_need() {
    let db = integration_card_db();
    let dorks = [
        "Llanowar Elves",
        "Elvish Mystic",
        "Fyndhorn Elves",
        "Birds of Paradise",
    ];
    let landfall = DeckFeatures {
        landfall: phase_ai::features::LandfallFeature {
            payoff_names: vec!["Tireless Tracker".to_string()],
            commitment: 1.0,
            ..Default::default()
        },
        ..DeckFeatures::default()
    };
    for (spell, features) in [
        ("Tireless Tracker", landfall),
        ("Grizzly Bears", DeckFeatures::default()),
    ] {
        let mut hand = vec!["Forest", "Forest", spell];
        hand.extend(dorks);
        let bottomed = bottomed_with_features(&db, &hand, 1, features);
        assert!(
            matches!(bottomed.as_slice(), [card] if dorks.contains(&card.as_str())),
            "{spell}: {bottomed:?}"
        );
    }
}

/// CR 103.5: two payoffs of the deck's plan (Tireless Tracker and Lotus Cobra, landfall
/// payoffs) are kept over fast mana the hand needs: with two Forests, two one-mana mana creatures
/// are within what a five-card hand spends, and still one of them is bottomed, not a payoff.
#[test]
fn a_plan_payoff_is_kept_over_the_fast_mana_the_hand_needs() {
    let db = integration_card_db();
    let dorks = ["Llanowar Elves", "Elvish Mystic"];
    let landfall = DeckFeatures {
        landfall: phase_ai::features::LandfallFeature {
            payoff_names: vec!["Tireless Tracker".to_string(), "Lotus Cobra".to_string()],
            commitment: 1.0,
            ..Default::default()
        },
        ..DeckFeatures::default()
    };
    let mut hand = vec!["Forest", "Forest", "Tireless Tracker", "Lotus Cobra"];
    hand.extend(dorks);
    let bottomed = bottomed_with_features(&db, &hand, 1, landfall);
    assert!(
        matches!(bottomed.as_slice(), [card] if dorks.contains(&card.as_str())),
        "{bottomed:?}"
    );
}

/// CR 103.5: fast mana whose mana ability reads the rest of the hand is kept only when the hand
/// it keeps supplies it. Mox Opal needs three artifacts for metalcraft (CR 602.1b), Mox Amber a
/// colored (CR 105.2) legendary creature or planeswalker. Without them each is an ordinary
/// zero-cost card, bottomed before Ornithopter. With them each is kept: Mox Opal with
/// Ornithopter and Memnite, Time Warp bottomed; Mox Amber with Isamaru, Ornithopter bottomed.
#[test]
fn fast_mana_that_needs_the_rest_of_the_hand_is_kept_only_with_it() {
    let db = integration_card_db();
    let with = |cards: &[&'static str]| {
        let mut hand = vec!["Island", "Swamp", "Ornithopter"];
        hand.extend(cards);
        while hand.len() < 7 {
            hand.push("Grizzly Bears");
        }
        bottomed_without_a_catalog(&db, &hand, 1)
    };
    assert_eq!(with(&["Mox Opal"]), ["Mox Opal"]);
    assert_eq!(with(&["Mox Opal", "Memnite", "Time Warp"]), ["Time Warp"]);
    assert_eq!(with(&["Mox Amber"]), ["Mox Amber"]);
    assert_eq!(
        with(&["Mox Amber", "Isamaru, Hound of Konda"]),
        ["Ornithopter"]
    );
}

/// CR 103.5: fast mana is judged by the hand kept, not the hand dealt. Bottoming Ornithopter, the
/// hand's least card, would leave Mox Opal two artifacts and no metalcraft (CR 602.1b), so the
/// Opal is bottomed instead. Bottoming Time Warp would leave Chrome Mox no colored card to
/// exile, so the Mox is bottomed instead.
#[test]
fn fast_mana_the_bottoming_would_disable_is_not_kept() {
    let db = integration_card_db();
    let bottomed = bottomed_without_a_catalog(
        &db,
        &[
            "Island",
            "Swamp",
            "Mox Opal",
            "Ornithopter",
            "Memnite",
            "Grizzly Bears",
            "Grizzly Bears",
        ],
        1,
    );
    assert_eq!(bottomed, ["Mox Opal"]);
    let bottomed = bottomed_without_a_catalog(
        &db,
        &[
            "Island",
            "Swamp",
            "Chrome Mox",
            "Time Warp",
            "Ornithopter",
            "Memnite",
        ],
        1,
    );
    assert_eq!(bottomed, ["Chrome Mox"]);
}

/// CR 103.5: a one-land hand kept for its artifact mana keeps that mana: Sol Ring, which the
/// Island casts on the first turn, stays with the Island, and the hand bottoms its most
/// expensive spells. The rock is the hand's mana even when it is a card of a live combo: with
/// Underworld Breach, Brain Freeze and Lotus Petal rehearsed to a win, a hand of the three, a
/// Mountain and three other spells that keeps three cards keeps the Mountain, the Petal and one
/// of the other two pieces.
#[test]
fn a_one_land_hand_keeps_the_rock_that_makes_its_mana() {
    let db = integration_card_db();
    let bottomed = bottomed_without_a_catalog(
        &db,
        &[
            "Island",
            "Sol Ring",
            "Brainstorm",
            "Counterspell",
            "Wrath of God",
            "Time Warp",
            "Shivan Dragon",
        ],
        2,
    );
    assert!(
        !bottomed
            .iter()
            .any(|card| card == "Sol Ring" || card == "Island"),
        "{bottomed:?}"
    );

    let hand = [
        "Mountain",
        "Lotus Petal",
        "Underworld Breach",
        "Brain Freeze",
        "Grizzly Bears",
        "Shivan Dragon",
        "Wrath of God",
    ];
    let state = pregame_deck(&db, &hand, p0_bottoms(4));
    let breach = combo("breach-petal", &breach_pieces("Lotus Petal"));
    let session = unrehearsed_session(&state, vec![breach]);
    let mut bottomed = selected_names(&state, &p0_answer_with(&state, &session));
    assert!(
        matches!(
            session.rehearsals(P0).as_slice(),
            [(_, Rehearsal::Wins { .. })]
        ),
        "{:?}",
        session.rehearsals(P0)
    );
    bottomed.sort();
    assert!(
        bottomed
            == [
                "Brain Freeze",
                "Grizzly Bears",
                "Shivan Dragon",
                "Wrath of God"
            ]
            || bottomed
                == [
                    "Grizzly Bears",
                    "Shivan Dragon",
                    "Underworld Breach",
                    "Wrath of God"
                ],
        "{bottomed:?}"
    );
}

/// CR 103.5: a one-land hand's rock is judged by the hand kept too. With an Island, Chrome Mox
/// casts on the first turn by exiling Counterspell, the hand's one colored card; bottoming the
/// Counterspell, the hand's least spell, would leave the Mox nothing to exile and no mana, so
/// the Mox is bottomed instead.
#[test]
fn a_one_land_rock_the_bottoming_would_disable_is_not_kept() {
    let db = integration_card_db();
    let bottomed = bottomed_without_a_catalog(
        &db,
        &[
            "Island",
            "Chrome Mox",
            "Counterspell",
            "Ornithopter",
            "Memnite",
            "Juggernaut",
        ],
        1,
    );
    assert_eq!(bottomed, ["Chrome Mox"]);
}

/// CR 103.5 + CR 107.3: an {X} tutor is read at X 0, so Green Sun's Zenith, whose base cost is
/// one mana, keeps the cheap-tutor bonus and is kept over the hand's costlier spells, while
/// Exsanguinate, an {X} spell that is no search, is left at the floor and bottomed.
#[test]
fn an_x_tutor_is_kept_over_an_x_spell_that_is_no_search() {
    let db = integration_card_db();
    let bottomed = bottomed_without_a_catalog(
        &db,
        &[
            "Forest",
            "Swamp",
            "Island",
            "Green Sun's Zenith",
            "Exsanguinate",
            "Wrath of God",
            "Time Warp",
        ],
        2,
    );
    assert_eq!(bottomed, ["Exsanguinate", "Time Warp"]);
}

/// Lion's Eye Diamond's mana ability discards the hand, so it is no fast mana to an opening hand:
/// without a catalog it is the card bottomed, where Lotus Petal is kept. With Underworld Breach,
/// Brain Freeze and the Diamond rehearsed to a win before the first turn, the Diamond is a card
/// of the combo and is kept, and Shivan Dragon goes instead.
#[test]
fn lions_eye_diamond_is_kept_only_for_its_combo() {
    let db = integration_card_db();
    let hand = [
        "Lion's Eye Diamond",
        "Lotus Petal",
        "Island",
        "Swamp",
        "Mountain",
        "Grizzly Bears",
        "Shivan Dragon",
    ];
    let state = pregame_deck(&db, &hand, p0_bottoms(1));
    let plain = p0_answer_with(&state, &unrehearsed_session(&state, Vec::new()));
    assert_eq!(selected_names(&state, &plain), ["Lion's Eye Diamond"]);
    let breach = combo("breach-led", &breach_pieces("Lion's Eye Diamond"));
    let session = unrehearsed_session(&state, vec![breach]);
    let pursuing = p0_answer_with(&state, &session);
    assert!(
        matches!(
            session.rehearsals(P0).as_slice(),
            [(_, Rehearsal::Wins { .. })]
        ),
        "{:?}",
        session.rehearsals(P0)
    );
    assert_eq!(selected_names(&state, &pursuing), ["Shivan Dragon"]);
}

/// CR 103.5: a rehearsal before the first turn that the clock cuts short is not counted against
/// the game's rehearsals. Given a millisecond a search, every rehearsal of the four combos at
/// the first keep decision is cut short and none is kept; the keep decisions after one and two
/// mulligans try none of them again. The game's four rehearsals are all still to run, so the
/// seat's first main phase rehearses Thassa's Oracle with Demonic Consultation to a win.
#[test]
fn pregame_rehearsals_the_clock_cuts_short_leave_the_game_its_rehearsals() {
    let db = integration_card_db();
    let hand = [
        "Island",
        "Swamp",
        "Mountain",
        "Grizzly Bears",
        "Shivan Dragon",
        "Wrath of God",
        "Time Warp",
    ];
    let state = pregame_deck(&db, &hand, p0_declares());
    let session = unrehearsed_session(&state, pregame_combos());
    let mut hurried = create_config_for_players(AiDifficulty::Medium, Platform::Native, 2);
    hurried.search.time_budget_ms = Some(1);
    for mulligans in 0..3 {
        let mut keep = state.clone();
        keep.waiting_for = p0_declares_after(mulligans);
        let contract = AiDecisionContract::issue(&keep, P0);
        let mut rng = SmallRng::seed_from_u64(SEED);
        choose_action_with_issued_contract(&keep, &hurried, &mut rng, &session, &contract)
            .expect("P0 owes an answer");
    }
    assert!(
        session.rehearsals(P0).is_empty(),
        "{:?}",
        session.rehearsals(P0)
    );

    let mut main = state.clone();
    main.turn_number = 1;
    main.active_player = P0;
    main.priority_player = P0;
    main.phase = Phase::PreCombatMain;
    main.waiting_for = WaitingFor::Priority { player: P0 };
    main.loop_detection = LoopDetectionMode::Interactive;
    let config =
        create_config_for_players(AiDifficulty::Medium, Platform::Native, 2).into_measurement(SEED);
    let ai_players: HashSet<PlayerId> = [P0].into_iter().collect();
    let ai_configs: HashMap<PlayerId, _> = [(P0, config)].into_iter().collect();
    let mut rng = SmallRng::seed_from_u64(SEED);
    drop(run_ai_action(
        &mut main,
        &ai_players,
        &ai_configs,
        &mut rng,
        &session,
    ));
    assert!(
        matches!(
            session.rehearsals(P0).as_slice(),
            [(id, Rehearsal::Wins { .. })] if id == "consultation"
        ),
        "{:?}",
        session.rehearsals(P0)
    );
}

/// What P1 casts for P0's Force of Will to answer.
#[derive(Clone, Copy)]
enum P1Casts {
    /// Grizzly Bears: no threat to P0.
    Bears,
    /// Lightning Bolt ("Lightning Bolt deals 3 damage to any target.") at P0.
    BoltAtP0,
    /// An instant reading "You win the game."
    Victory,
}

/// P0 holding Force of Will, Brain Freeze and `also_in_hand`, with `islands` Islands, at
/// `p0_life`, Underworld Breach and Lotus Petal in its library, has priority with what P1 cast
/// on the stack; P1 has `p1_creatures` untapped Grizzly Bears on the battlefield. Returns the
/// state, Force of Will and P1's creatures.
fn force_of_will_facing(
    db: &CardDatabase,
    islands: usize,
    also_in_hand: &[&str],
    p0_life: i32,
    p1_creatures: usize,
    p1_casts: P1Casts,
) -> (GameState, ObjectId, Vec<ObjectId>) {
    let mut board = Board::new(db);
    let force = board.hand("Force of Will");
    board.hand("Brain Freeze");
    for card in also_in_hand {
        board.hand(card);
    }
    board.lands("Island", islands);
    board.library("Underworld Breach");
    board.library("Lotus Petal");
    let spell = match p1_casts {
        P1Casts::Bears => board
            .scenario
            .add_real_card(P1, "Grizzly Bears", Zone::Hand, db),
        P1Casts::BoltAtP0 => board
            .scenario
            .add_real_card(P1, "Lightning Bolt", Zone::Hand, db),
        P1Casts::Victory => board
            .scenario
            .add_spell_to_hand_from_oracle(P1, "Victory", true, "You win the game.")
            .id(),
    };
    for land in ["Forest", "Forest", "Mountain"] {
        board
            .scenario
            .add_real_card(P1, land, Zone::Battlefield, db);
    }
    let creatures = (0..p1_creatures)
        .map(|_| {
            board
                .scenario
                .add_real_card(P1, "Grizzly Bears", Zone::Battlefield, db)
        })
        .collect();
    board.scenario.with_life(P0, p0_life);
    board.knows_its_deck();
    let mut state = board.build();
    state.active_player = P1;
    state.priority_player = P1;
    state.waiting_for = WaitingFor::Priority { player: P1 };
    let card_id = state.objects[&spell].card_id;
    engine::game::engine::apply_as_current_for_simulation(
        &mut state,
        GameAction::CastSpell {
            object_id: spell,
            card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Auto,
        },
    )
    .expect("P1's spell is announced");
    // CR 601.2c: Lightning Bolt targets P0.
    while matches!(state.waiting_for, WaitingFor::TargetSelection { .. }) {
        engine::game::engine::apply_as_current_for_simulation(
            &mut state,
            GameAction::SelectTargets {
                targets: vec![TargetRef::Player(P0)],
            },
        )
        .expect("P0 is a legal target");
    }
    // CR 117.3c: P1 holds priority after casting; it passes to P0.
    engine::game::engine::apply_as_current_for_simulation(&mut state, GameAction::PassPriority)
        .expect("P1 passes with its spell on the stack");
    assert_eq!(
        state.waiting_for,
        WaitingFor::Priority { player: P0 },
        "reach: P0 answers P1's spell"
    );
    (state, force, creatures)
}

/// `state` once P0 announces Force of Will, at its cost choice (CR 118.9 + CR 601.2b): index 0
/// exiles a blue card from hand and pays 1 life, index 1 pays {3}{U}{U}.
fn announce_force_of_will(state: &GameState, force: ObjectId) -> GameState {
    let mut state = state.clone();
    let card_id = state.objects[&force].card_id;
    engine::game::engine::apply_as_current_for_simulation(
        &mut state,
        GameAction::CastSpell {
            object_id: force,
            card_id,
            targets: Vec::new(),
            payment_mode: CastPaymentMode::Auto,
        },
    )
    .expect("Force of Will is announced");
    assert!(
        matches!(
            state.waiting_for,
            WaitingFor::OptionalCostChoice { player: P0, .. }
        ),
        "reach: Force of Will's cost choice, not {:?}",
        state.waiting_for
    );
    state
}

/// [`force_of_will_facing`] P1's Grizzly Bears, at Force of Will's cost choice.
fn force_of_will_at_its_cost_choice(
    db: &CardDatabase,
    islands: usize,
    also_in_hand: &[&str],
    p0_life: i32,
    p1_attackers: usize,
) -> GameState {
    let (state, force, _) = force_of_will_facing(
        db,
        islands,
        also_in_hand,
        p0_life,
        p1_attackers,
        P1Casts::Bears,
    );
    announce_force_of_will(&state, force)
}

/// `state` at Force of Will's cost choice once P0 withdraws the spell, at P0's next priority:
/// the engine forgets a withdrawn cast once priority passes (`cancelled_casts`), so only the
/// session remembers it.
fn withdraw_force_of_will(state: &GameState) -> GameState {
    let mut withdrawn = state.clone();
    engine::game::engine::apply_as_current_for_simulation(&mut withdrawn, GameAction::CancelCast)
        .expect("the announcement is reversed");
    withdrawn.cancelled_casts.clear();
    withdrawn
}

/// Whether P0's tactical gate admits casting `card` at `state` with `session`: the score
/// worker scores every candidate the gate stands, and a rejected one scores no better than
/// negative infinity.
fn cast_admitted(state: &GameState, session: &Arc<AiSession>, card: ObjectId) -> bool {
    let config =
        create_config_for_players(AiDifficulty::Medium, Platform::Native, 2).into_measurement(SEED);
    phase_ai::search::score_candidates_for_parallel_worker(state, P0, &config, Some(session))
        .iter()
        .any(|(action, score)| {
            matches!(action, GameAction::CastSpell { object_id, .. } if *object_id == card)
                && score.is_finite()
        })
}

/// P0's session holding a rehearsed Underworld Breach + Brain Freeze + Lotus Petal win.
fn breach_session(state: &GameState) -> Arc<AiSession> {
    let entry = combo(
        "breach",
        &["Underworld Breach", "Brain Freeze", "Lotus Petal"],
    );
    let wins = Rehearsal::Wins {
        with: Vec::new(),
        cast: vec!["Brain Freeze".to_string()],
        setup: Vec::new(),
        makes: Vec::new(),
        finish: Vec::new(),
    };
    Arc::new(
        AiSession::from_game(state)
            .with_combos(P0, vec![entry.clone()])
            .with_rehearsals(P0, [(entry.id, wins)]),
    )
}

/// CR 118.9 + CR 601.2b: Force of Will's alternative cost would exile Brain Freeze, the only
/// other blue card in hand and a card of the combo P0 is putting together. With five Islands
/// P0 pays {3}{U}{U} instead; with none it withdraws the spell rather than give up
/// the piece, and the session keeps it from announcing Force of Will again while nothing it pays
/// with changes.
#[test]
fn a_pitch_spell_keeps_a_combo_card_when_another_payment_exists() {
    let db = integration_card_db();
    let state = force_of_will_at_its_cost_choice(&db, 5, &[], 20, 0);
    assert_eq!(
        p0_answer_with(&state, &breach_session(&state)),
        GameAction::DecideOptionalCost { index: 1 },
        "five Islands pay {{3}}{{U}}{{U}}"
    );

    let state = force_of_will_at_its_cost_choice(&db, 0, &[], 20, 0);
    let session = breach_session(&state);
    assert_eq!(p0_answer_with(&state, &session), GameAction::CancelCast);
    let withdrawn = withdraw_force_of_will(&state);
    let force = withdrawn
        .objects
        .values()
        .find(|object| object.name == "Force of Will" && object.zone == Zone::Hand)
        .expect("Force of Will is back in hand")
        .id;
    let contract = AiDecisionContract::issue(&withdrawn, P0);
    assert!(
        contract
            .candidates
            .iter()
            .any(|candidate| matches!(candidate.action, GameAction::CastSpell { object_id, .. } if object_id == force)),
        "reach: the engine issues Force of Will again"
    );
    assert!(
        cast_admitted(
            &withdrawn,
            &Arc::new(AiSession::from_game(&withdrawn)),
            force
        ),
        "control: a fresh session with no combo announces Force of Will"
    );
    assert!(
        !matches!(
            p0_answer_with(&withdrawn, &session),
            GameAction::CastSpell { object_id, .. } if object_id == force
        ),
        "a withdrawn spell is not announced again with the same resources"
    );
    assert!(!cast_admitted(&withdrawn, &session, force));
}

/// CR 118.9 + CR 601.2b: announcing a spell commits P0 to paying for it, so a pitch spell only a
/// combo card can pay for is not announced: with no Islands and Brain Freeze its only other blue
/// card, P0 leaves Force of Will in hand. It may announce it once a card outside the combo can be
/// pitched (Daze), once five Islands pay {3}{U}{U}, or when it is putting no combo together.
#[test]
fn a_pitch_spell_only_a_combo_card_pays_for_is_not_announced() {
    let db = integration_card_db();
    let (state, force, _) = force_of_will_facing(&db, 0, &[], 20, 0, P1Casts::Bears);
    assert!(!cast_admitted(&state, &breach_session(&state), force));
    assert!(
        cast_admitted(&state, &Arc::new(AiSession::from_game(&state)), force),
        "control: no combo"
    );

    let (state, force, _) = force_of_will_facing(&db, 0, &["Daze"], 20, 0, P1Casts::Bears);
    assert!(
        cast_admitted(&state, &breach_session(&state), force),
        "Daze"
    );

    let (state, force, _) = force_of_will_facing(&db, 5, &[], 20, 0, P1Casts::Bears);
    assert!(
        cast_admitted(&state, &breach_session(&state), force),
        "Islands"
    );
}

/// CR 104.3b + CR 508.1k + CR 510.1a: P1's Grizzly Bears, tapped as it attacked, would deal P0 at
/// 2 life its last 2 damage, so P0 pitches Brain Freeze to Force of Will to stay alive. The
/// same Bears tapped but not attacking threatens nothing, and P0 withdraws the spell.
#[test]
fn a_pitch_spell_pays_with_a_combo_card_against_a_tapped_lethal_attacker() {
    let db = integration_card_db();
    let (state, force, creatures) = force_of_will_facing(&db, 0, &[], 2, 1, P1Casts::Bears);
    let bears = creatures[0];
    let mut tapped = state.clone();
    tapped.objects.get_mut(&bears).unwrap().tapped = true;
    let mut attacking = tapped.clone();
    attacking.phase = Phase::DeclareBlockers;
    attacking.combat = Some(engine::game::combat::CombatState {
        attackers: vec![engine::game::combat::AttackerInfo::attacking_player(
            bears, P0,
        )],
        ..Default::default()
    });

    assert!(cast_admitted(
        &attacking,
        &breach_session(&attacking),
        force
    ));
    let at_cost = announce_force_of_will(&attacking, force);
    assert_eq!(
        p0_answer_with(&at_cost, &breach_session(&at_cost)),
        GameAction::DecideOptionalCost { index: 0 }
    );

    let at_cost = announce_force_of_will(&tapped, force);
    assert_eq!(
        p0_answer_with(&at_cost, &breach_session(&at_cost)),
        GameAction::CancelCast,
        "control: a tapped creature that is not attacking"
    );
}

/// CR 104.3b + CR 120.3a / CR 104.2b: Lightning Bolt at P0, at 3 life, or a spell that makes P1
/// win the game, ends the game unless Force of Will counters it; P0 pitches Brain Freeze to it.
#[test]
fn a_pitch_spell_pays_with_a_combo_card_against_a_spell_that_ends_the_game() {
    let db = integration_card_db();
    for (p0_life, p1_casts) in [(3, P1Casts::BoltAtP0), (20, P1Casts::Victory)] {
        let (state, force, _) = force_of_will_facing(&db, 0, &[], p0_life, 0, p1_casts);
        assert!(cast_admitted(&state, &breach_session(&state), force));
        let at_cost = announce_force_of_will(&state, force);
        assert_eq!(
            p0_answer_with(&at_cost, &breach_session(&at_cost)),
            GameAction::DecideOptionalCost { index: 0 }
        );
    }
    let (state, force, _) = force_of_will_facing(&db, 0, &[], 4, 0, P1Casts::BoltAtP0);
    assert!(
        !cast_admitted(&state, &breach_session(&state), force),
        "control: at 4 life Lightning Bolt is not lethal"
    );
}

/// P0 at 3 life withdraws Force of Will rather than pitch Brain Freeze while P1's only creature
/// is a 2/2. Once three +1/+1 counters make it a 5/5 that could attack for P0's life, the
/// position P0 withdrew in has changed (`cast_resources`) and P0 may announce it again.
#[test]
fn a_withdrawn_pitch_spell_returns_once_a_threat_turns_lethal() {
    let db = integration_card_db();
    let (state, force, creatures) = force_of_will_facing(&db, 0, &[], 3, 1, P1Casts::Bears);
    let session = breach_session(&state);
    let at_cost = announce_force_of_will(&state, force);
    assert_eq!(p0_answer_with(&at_cost, &session), GameAction::CancelCast);
    let mut withdrawn = withdraw_force_of_will(&at_cost);
    assert!(!cast_admitted(&withdrawn, &session, force));

    let bears = withdrawn.objects.get_mut(&creatures[0]).unwrap();
    bears.counters.insert(CounterType::Plus1Plus1, 3);
    bears.power = Some(5);
    bears.toughness = Some(5);
    assert!(cast_admitted(&withdrawn, &session, force));
}

/// Negative controls: the alternative cost is paid when it can exile a card outside the combo
/// (Daze), when P0 is putting no combo together, and when P1's attackers would kill P0.
#[test]
fn a_pitch_spell_pitches_a_card_the_combo_does_not_need() {
    let db = integration_card_db();
    let pitch = GameAction::DecideOptionalCost { index: 0 };

    let state = force_of_will_at_its_cost_choice(&db, 5, &["Daze"], 20, 0);
    assert_eq!(p0_answer_with(&state, &breach_session(&state)), pitch);

    let state = force_of_will_at_its_cost_choice(&db, 0, &[], 20, 0);
    let no_combo = Arc::new(AiSession::from_game(&state));
    assert_eq!(p0_answer_with(&state, &no_combo), pitch);

    let state = force_of_will_at_its_cost_choice(&db, 0, &[], 3, 2);
    assert_eq!(p0_answer_with(&state, &breach_session(&state)), pitch);
}

/// P0's main phase with Grizzly Bears ({1}{G}) in hand and Lotus Petal and a Forest on the
/// battlefield, Underworld Breach and Brain Freeze in its library: Bears is paid for only with
/// Petal. Returns where Bears and Petal are once P0 first passes priority.
fn bears_beside_lotus_petal(
    db: &CardDatabase,
    session: impl Fn(&GameState) -> Arc<AiSession>,
) -> (Zone, Zone) {
    let mut board = Board::new(db);
    let bears = board.hand("Grizzly Bears");
    let petal = board.battlefield("Lotus Petal");
    board.battlefield("Forest");
    board.library("Underworld Breach");
    board.library("Brain Freeze");
    board.knows_its_deck();
    let mut state = board.build();
    state.loop_detection = LoopDetectionMode::Interactive;
    let session = session(&state);
    let config =
        create_config_for_players(AiDifficulty::Medium, Platform::Native, 2).into_measurement(SEED);
    let ai_players: HashSet<PlayerId> = [P0].into_iter().collect();
    let ai_configs: HashMap<PlayerId, _> = [(P0, config)].into_iter().collect();
    let mut rng = SmallRng::seed_from_u64(SEED);
    // Up to P0's first pass: later steps rehearse again, against a board that holds no win.
    for _ in 0..30 {
        let ControlFlow::Continue(result) =
            run_ai_action(&mut state, &ai_players, &ai_configs, &mut rng, &session)
        else {
            break;
        };
        if matches!(result.action, GameAction::PassPriority) {
            break;
        }
    }
    let zone = |card: ObjectId| state.objects[&card].zone;
    (zone(bears), zone(petal))
}

/// CR 701.21a: Lotus Petal sacrifices itself for its mana. A seat putting together a combo Petal
/// is a card of keeps it rather than spend it on Grizzly Bears; a seat with no combo spends it.
#[test]
fn a_seat_keeps_a_self_sacrificing_combo_card_for_its_combo() {
    let db = integration_card_db();
    let breach = |state: &GameState| {
        let entry = combo(
            "breach",
            &["Underworld Breach", "Brain Freeze", "Lotus Petal"],
        );
        let wins = Rehearsal::Wins {
            with: Vec::new(),
            cast: vec!["Brain Freeze".to_string()],
            setup: Vec::new(),
            makes: Vec::new(),
            finish: Vec::new(),
        };
        Arc::new(
            AiSession::from_game(state)
                .with_combos(P0, vec![entry.clone()])
                .with_rehearsals(P0, [(entry.id, wins)]),
        )
    };
    assert_eq!(
        bears_beside_lotus_petal(&db, breach),
        (Zone::Hand, Zone::Battlefield)
    );
    assert_eq!(
        bears_beside_lotus_petal(&db, |state| Arc::new(AiSession::from_game(state))),
        (Zone::Stack, Zone::Graveyard),
        "control: with no combo Petal pays for Bears"
    );
}
