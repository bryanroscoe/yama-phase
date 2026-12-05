import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { EngineAdapter, GameState, GameplayPreferences, ViewerInteraction } from "../../adapter/types";
import { dispatchActionForGameSession } from "../../game/dispatch";
import { useGameplayPreferencesSync } from "../useGameplayPreferencesSync";
import {
  nextGameSessionGeneration,
  useGameStore,
} from "../../stores/gameStore";
import { usePreferencesStore } from "../../stores/preferencesStore";
import { useUiStore } from "../../stores/uiStore";

vi.mock("../../game/dispatch", () => ({ dispatchActionForGameSession: vi.fn() }));

const adapter = {} as EngineAdapter;
const gameState = {} as GameState;

describe("useGameplayPreferencesSync", () => {
  beforeEach(() => {
    vi.mocked(dispatchActionForGameSession).mockReset().mockResolvedValue(true);
    usePreferencesStore.setState({
      phaseStops: [],
      priorityPassingMode: "Standard",
      unCardActionsEnabled: false,
    });
    useGameStore.setState({
      adapter: null,
      gameState: null,
      engineCommitEpoch: 0,
      gameSessionGeneration: nextGameSessionGeneration(),
      viewerInteraction: null,
    });
  });

  afterEach(() => cleanup());

  it("adopts each reconnect envelope on the same lifecycle without sending it back", async () => {
    const server = { initialGameplayPreferences: {
      phase_stops: [], priority_passing_mode: "Standard", full_control: false,
    } as GameplayPreferences };
    const serverAdapter = server as unknown as EngineAdapter;
    useGameStore.setState({ adapter: serverAdapter, gameState, engineCommitEpoch: 1 });
    const generation = useGameStore.getState().gameSessionGeneration;
    renderHook(() => useGameplayPreferencesSync());

    act(() => {
      server.initialGameplayPreferences = {
        phase_stops: [{ phase: "Draw", scope: "OwnTurn" }],
        priority_passing_mode: "SkipLowUseWindows", full_control: true,
      };
      useGameStore.setState({ engineCommitEpoch: 2 });
    });
    expect(useGameStore.getState().gameSessionGeneration).toBe(generation);
    expect(usePreferencesStore.getState().phaseStops).toEqual([{ phase: "Draw", scope: "OwnTurn" }]);
    expect(usePreferencesStore.getState().priorityPassingMode).toBe("SkipLowUseWindows");
    expect(useUiStore.getState().fullControl).toBe(true);
    expect(dispatchActionForGameSession).not.toHaveBeenCalled();

    act(() => useUiStore.getState().toggleFullControl());
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(1));
    expect(dispatchActionForGameSession).toHaveBeenLastCalledWith(
      { type: "SetPriorityPassingMode", data: { mode: "SkipLowUseWindows" } }, serverAdapter, generation,
    );
  });

  it("drops an old preference completion before adopting a newer reconnect envelope", async () => {
    const server = { initialGameplayPreferences: {
      phase_stops: [], priority_passing_mode: "Standard", full_control: false,
    } as GameplayPreferences };
    const serverAdapter = server as unknown as EngineAdapter;
    useGameStore.setState({ adapter: serverAdapter, gameState, engineCommitEpoch: 1 });
    renderHook(() => useGameplayPreferencesSync());
    let finish!: () => void;
    vi.mocked(dispatchActionForGameSession).mockImplementationOnce(() => new Promise<boolean>((resolve) => { finish = () => resolve(true); }));
    act(() => usePreferencesStore.getState().setPhaseStops([{ phase: "End", scope: "AllTurns" }]));
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(1));
    act(() => {
      // Both a pending mode change and an older stops response must lose to
      // the accepted reconnect, even though the adapter/generation stay put.
      usePreferencesStore.getState().setPriorityPassingMode("SkipLowUseWindows");
      server.initialGameplayPreferences = {
        phase_stops: [{ phase: "Upkeep", scope: "OwnTurn" }],
        priority_passing_mode: "Standard", full_control: true,
      };
      useGameStore.setState({ engineCommitEpoch: 2 });
    });
    await act(async () => { finish(); });
    expect(usePreferencesStore.getState().phaseStops).toEqual([{ phase: "Upkeep", scope: "OwnTurn" }]);
    expect(usePreferencesStore.getState().priorityPassingMode).toBe("Standard");
    expect(useUiStore.getState().fullControl).toBe(true);
    expect(dispatchActionForGameSession).toHaveBeenCalledTimes(1);
  });

  it.each(["writable", "read-only"])("drops a completed mode send before a %s reconnect can receive stale un-card preferences", async (attachment) => {
    const initial: GameplayPreferences = {
      phase_stops: [], priority_passing_mode: "Standard", full_control: false,
      un_card_actions_enabled: true,
    };
    const server: { initialGameplayPreferences: GameplayPreferences | null } = { initialGameplayPreferences: initial };
    const serverAdapter = server as unknown as EngineAdapter;
    useGameStore.setState({ adapter: serverAdapter, gameState, engineCommitEpoch: 1 });
    renderHook(() => useGameplayPreferencesSync());
    let finish!: () => void;
    vi.mocked(dispatchActionForGameSession).mockImplementationOnce(() => new Promise<boolean>((resolve) => { finish = () => resolve(true); }));
    act(() => usePreferencesStore.getState().setPriorityPassingMode("SkipLowUseWindows"));
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(1));
    act(() => {
      usePreferencesStore.setState({ unCardActionsEnabled: false });
      server.initialGameplayPreferences = attachment === "writable" ? { ...initial } : null;
      useGameStore.setState({ engineCommitEpoch: 2 });
    });
    await act(async () => { finish(); });
    expect(dispatchActionForGameSession).toHaveBeenCalledTimes(1);
    if (attachment === "writable") {
      expect(usePreferencesStore.getState().unCardActionsEnabled).toBe(true);
      expect(usePreferencesStore.getState().priorityPassingMode).toBe("Standard");
    }
  });

  it("adopts server preferences without dispatching bootstrap actions, then sends explicit changes", async () => {
    const serverAdapter = {
      initialGameplayPreferences: {
        phase_stops: [{ phase: "Upkeep", scope: "OpponentsTurns" }],
        priority_passing_mode: "Standard",
        full_control: true,
      },
    } as unknown as EngineAdapter;
    useGameStore.setState({ adapter: serverAdapter, gameState, engineCommitEpoch: 1 });
    const hook = renderHook(() => useGameplayPreferencesSync());

    expect(usePreferencesStore.getState().phaseStops).toEqual([{ phase: "Upkeep", scope: "OpponentsTurns" }]);
    expect(useUiStore.getState().fullControl).toBe(true);
    expect(dispatchActionForGameSession).not.toHaveBeenCalled();
    hook.unmount();
    renderHook(() => useGameplayPreferencesSync());
    act(() => {
      useGameStore.setState({ engineCommitEpoch: 2 });
      usePreferencesStore.setState({ cardSize: "large" });
    });
    expect(dispatchActionForGameSession).not.toHaveBeenCalled();

    act(() => usePreferencesStore.getState().setPhaseStops([]));
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(1));
    expect(dispatchActionForGameSession).toHaveBeenLastCalledWith(
      { type: "SetPhaseStops", data: { stops: [] } }, serverAdapter, expect.any(Number),
    );
    act(() => useUiStore.getState().toggleFullControl());
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(2));
    expect(dispatchActionForGameSession).toHaveBeenLastCalledWith(
      { type: "SetPriorityPassingMode", data: { mode: "Standard" } }, serverAdapter, expect.any(Number),
    );
    // A genuinely new attachment adopts the host again, even on the same adapter.
    act(() => useGameStore.setState({ gameSessionGeneration: nextGameSessionGeneration() }));
    expect(useUiStore.getState().fullControl).toBe(true);
    expect(usePreferencesStore.getState().phaseStops).toEqual([{ phase: "Upkeep", scope: "OpponentsTurns" }]);
    expect(dispatchActionForGameSession).toHaveBeenCalledTimes(2);
  });

  it("preserves temporary server holds and pass modes when unrelated preferences change", async () => {
    const serverAdapter = {
      initialGameplayPreferences: { phase_stops: [], priority_passing_mode: "Standard", full_control: false },
    } as unknown as EngineAdapter;
    useUiStore.setState({ fullControl: true });
    usePreferencesStore.getState().setPriorityPassingMode("SkipLowUseWindows");
    useGameStore.setState({ adapter: serverAdapter, gameState, engineCommitEpoch: 1 });
    renderHook(() => useGameplayPreferencesSync());
    expect(useUiStore.getState().fullControl).toBe(false);
    expect(usePreferencesStore.getState().priorityPassingMode).toBe("Standard");
    expect(dispatchActionForGameSession).not.toHaveBeenCalled();

    act(() => usePreferencesStore.getState().setPhaseStops([{ phase: "End", scope: "OwnTurn" }]));
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(1));
    expect(dispatchActionForGameSession).toHaveBeenLastCalledWith(
      { type: "SetPhaseStops", data: { stops: [{ phase: "End", scope: "OwnTurn" }] } }, serverAdapter, expect.any(Number),
    );
    act(() => usePreferencesStore.getState().setPriorityPassingMode("SkipLowUseWindows"));
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(2));
    expect(dispatchActionForGameSession).toHaveBeenLastCalledWith(
      { type: "SetPriorityPassingMode", data: { mode: "SkipLowUseWindows" } }, serverAdapter, expect.any(Number),
    );
  });

  it("adopts hosted un-card opt-in without replaying it and sends only an explicit change", async () => {
    const server = { initialGameplayPreferences: {
      phase_stops: [], priority_passing_mode: "Standard", full_control: false,
      un_card_actions_enabled: true,
    } as GameplayPreferences };
    const serverAdapter = server as unknown as EngineAdapter;
    useGameStore.setState({ adapter: serverAdapter, gameState, engineCommitEpoch: 1 });
    renderHook(() => useGameplayPreferencesSync());
    expect(usePreferencesStore.getState().unCardActionsEnabled).toBe(true);
    expect(dispatchActionForGameSession).not.toHaveBeenCalled();
    act(() => usePreferencesStore.setState({ unCardActionsEnabled: false }));
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(1));
    expect(dispatchActionForGameSession).toHaveBeenLastCalledWith(
      { type: "UnAction", data: { action: { type: "SetEnabled", data: { enabled: false } } } },
      serverAdapter, expect.any(Number),
    );
    act(() => {
      server.initialGameplayPreferences = { ...server.initialGameplayPreferences, un_card_actions_enabled: true };
      useGameStore.setState({ engineCommitEpoch: 2 });
    });
    expect(usePreferencesStore.getState().unCardActionsEnabled).toBe(true);
    expect(dispatchActionForGameSession).toHaveBeenCalledTimes(1);
  });

  it("keeps a read-only server attachment from sending local defaults", () => {
    const spectatorAdapter = { initialGameplayPreferences: null } as unknown as EngineAdapter;
    useGameStore.setState({ adapter: spectatorAdapter, gameState, engineCommitEpoch: 1 });
    renderHook(() => useGameplayPreferencesSync());
    expect(dispatchActionForGameSession).not.toHaveBeenCalled();
    act(() => useUiStore.getState().toggleFullControl());
    expect(dispatchActionForGameSession).not.toHaveBeenCalled();
  });

  it("waits for an installed snapshot, dedupes, and resends for a fresh lifecycle", async () => {
    renderHook(() => useGameplayPreferencesSync());

    act(() => {
      useGameStore.setState({ adapter });
    });
    expect(dispatchActionForGameSession).not.toHaveBeenCalled();

    act(() => {
      useGameStore.setState({ gameState, engineCommitEpoch: 1 });
    });
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(3));
    expect(dispatchActionForGameSession).toHaveBeenNthCalledWith(
      1,
      { type: "SetPhaseStops", data: { stops: [] } },
      adapter,
      expect.any(Number),
    );
    expect(dispatchActionForGameSession).toHaveBeenNthCalledWith(
      2,
      { type: "SetPriorityPassingMode", data: { mode: "Standard" } },
      adapter,
      expect.any(Number),
    );
    expect(dispatchActionForGameSession).toHaveBeenNthCalledWith(
      3,
      { type: "UnAction", data: { action: { type: "SetEnabled", data: { enabled: false } } } },
      adapter,
      expect.any(Number),
    );

    act(() => {
      useGameStore.setState({ engineCommitEpoch: 2 });
    });
    expect(dispatchActionForGameSession).toHaveBeenCalledTimes(3);

    act(() => {
      usePreferencesStore.getState().setPhaseStops([]);
      usePreferencesStore.getState().setPriorityPassingMode("Standard");
    });
    expect(dispatchActionForGameSession).toHaveBeenCalledTimes(3);

    act(() => usePreferencesStore.getState().setPriorityPassingMode("SkipLowUseWindows"));
    await waitFor(() => {
      expect(dispatchActionForGameSession).toHaveBeenLastCalledWith(
        { type: "SetPriorityPassingMode", data: { mode: "SkipLowUseWindows" } },
        adapter,
        expect.any(Number),
      );
      expect(dispatchActionForGameSession).toHaveBeenCalledTimes(4);
    });

    const firstGeneration = useGameStore.getState().gameSessionGeneration;
    act(() => {
      useGameStore.setState({ gameSessionGeneration: nextGameSessionGeneration() });
    });
    expect(useGameStore.getState().gameSessionGeneration).toBeGreaterThan(firstGeneration);
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(7));

    const secondGeneration = useGameStore.getState().gameSessionGeneration;
    act(() => {
      useGameStore.setState({ gameSessionGeneration: nextGameSessionGeneration() });
    });
    expect(useGameStore.getState().gameSessionGeneration).toBeGreaterThan(secondGeneration);
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(10));
  });

  // A restore (undo, an approved takeback, a debug restore of the same game)
  // puts back an engine state from before some sends, and keeps the session.
  it("sends every preference again after a rewind, including one a rewind overtakes", async () => {
    useGameStore.setState({ adapter, gameState, engineCommitEpoch: 1, rewindCount: 0 });
    renderHook(() => useGameplayPreferencesSync());
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(3));

    // A mode change is still being sent when the game is rewound.
    let finishSend!: () => void;
    vi.mocked(dispatchActionForGameSession).mockImplementationOnce(
      () => new Promise<boolean>((resolve) => { finishSend = () => resolve(true); }),
    );
    act(() => usePreferencesStore.getState().setPriorityPassingMode("SkipLowUseWindows"));
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(4));
    act(() => useGameStore.setState({ rewindCount: 1 }));
    await act(async () => finishSend());

    // All three go again, onto the rewound game, and only once.
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(7));
    expect(vi.mocked(dispatchActionForGameSession).mock.calls.slice(4).map(([action]) => action)).toEqual([
      { type: "SetPhaseStops", data: { stops: [] } },
      { type: "SetPriorityPassingMode", data: { mode: "SkipLowUseWindows" } },
      { type: "UnAction", data: { action: { type: "SetEnabled", data: { enabled: false } } } },
    ]);
    act(() => useGameStore.setState({ engineCommitEpoch: 2 }));
    expect(dispatchActionForGameSession).toHaveBeenCalledTimes(7);
  });

  it("retries rejected sends without duplicating successful preferences", async () => {
    vi.mocked(dispatchActionForGameSession)
      .mockRejectedValueOnce(new Error("transient"))
      .mockResolvedValue(true);
    useGameStore.setState({ adapter, gameState, engineCommitEpoch: 1 });
    renderHook(() => useGameplayPreferencesSync());

    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(1));

    act(() => usePreferencesStore.getState().setPhaseStops([]));
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(4));
    expect(dispatchActionForGameSession).toHaveBeenNthCalledWith(
      2,
      { type: "SetPhaseStops", data: { stops: [] } },
      adapter,
      expect.any(Number),
    );
    expect(dispatchActionForGameSession).toHaveBeenNthCalledWith(
      3,
      { type: "SetPriorityPassingMode", data: { mode: "Standard" } },
      adapter,
      expect.any(Number),
    );
    expect(dispatchActionForGameSession).toHaveBeenNthCalledWith(
      4,
      { type: "UnAction", data: { action: { type: "SetEnabled", data: { enabled: false } } } },
      adapter,
      expect.any(Number),
    );

    act(() => usePreferencesStore.getState().setPhaseStops([]));
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(4));
  });

  it("retries an unavailable preference on the next notification, keeping applied values cached", async () => {
    useGameStore.setState({ adapter, gameState, engineCommitEpoch: 1 });
    vi.mocked(dispatchActionForGameSession)
      .mockResolvedValueOnce(true)
      .mockResolvedValueOnce(false);
    renderHook(() => useGameplayPreferencesSync());
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(2));
    await act(async () => {});
    expect(dispatchActionForGameSession).toHaveBeenCalledTimes(2);

    act(() => useGameStore.setState({ engineCommitEpoch: 2 }));
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(4));
    expect(vi.mocked(dispatchActionForGameSession).mock.calls.slice(2).map(([action]) => action)).toEqual([
      { type: "SetPriorityPassingMode", data: { mode: "Standard" } },
      { type: "UnAction", data: { action: { type: "SetEnabled", data: { enabled: false } } } },
    ]);
  });

  it("holds preferences while the engine freezes them, and sends them once it stops", async () => {
    const endStop = { phase: "End", scope: "AllTurns" } as const;
    const offerOpen = (preferencesFrozen: boolean) =>
      ({
        waitingForKind: { simultaneous: null, terminal: false, code: "shortcut", preferencesFrozen },
      }) as ViewerInteraction;
    useGameStore.setState({ adapter, gameState, engineCommitEpoch: 1, viewerInteraction: offerOpen(true) });
    renderHook(() => useGameplayPreferencesSync());

    act(() => usePreferencesStore.getState().setPhaseStops([endStop]));
    act(() => useGameStore.setState({ engineCommitEpoch: 2 }));
    await act(async () => {});
    expect(dispatchActionForGameSession).not.toHaveBeenCalled();

    act(() => useGameStore.setState({ engineCommitEpoch: 3, viewerInteraction: offerOpen(false) }));
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(3));
    expect(dispatchActionForGameSession).toHaveBeenNthCalledWith(
      1,
      { type: "SetPhaseStops", data: { stops: [endStop] } },
      adapter,
      expect.any(Number),
    );
  });

  it("overrides the synced mode while Full Control is on, and restores it when off", async () => {
    useGameStore.setState({ adapter, gameState, engineCommitEpoch: 1 });
    renderHook(() => useGameplayPreferencesSync());
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(3));
    expect(dispatchActionForGameSession).toHaveBeenNthCalledWith(
      2,
      { type: "SetPriorityPassingMode", data: { mode: "Standard" } },
      adapter,
      expect.any(Number),
    );

    // Full Control is one value of the selected priority mode, so choosing it
    // reaches the engine through the same preference subscription.
    act(() => usePreferencesStore.getState().setPriorityPassingMode("FullControl"));
    await waitFor(() => {
      expect(dispatchActionForGameSession).toHaveBeenLastCalledWith(
        { type: "SetPriorityPassingMode", data: { mode: "FullControl" } },
        adapter,
        expect.any(Number),
      );
    });

    // An unrelated UI write must not re-dispatch the standing mode.
    const callsAfterOverride = vi.mocked(dispatchActionForGameSession).mock.calls.length;
    act(() => useUiStore.setState({ selectedCardIds: [] }));
    expect(dispatchActionForGameSession).toHaveBeenCalledTimes(callsAfterOverride);

    act(() => usePreferencesStore.getState().setPriorityPassingMode("Standard"));
    await waitFor(() => {
      expect(dispatchActionForGameSession).toHaveBeenLastCalledWith(
        { type: "SetPriorityPassingMode", data: { mode: "Standard" } },
        adapter,
        expect.any(Number),
      );
    });
  });

  it("leaves the engine on Normal after Full Control is chosen and reverted while its send is in flight", async () => {
    useGameStore.setState({ adapter, gameState, engineCommitEpoch: 1 });
    renderHook(() => useGameplayPreferencesSync());
    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(3));

    // The engine's mode, as the sends reach it. The Full Control send is held.
    let engineMode = "Standard";
    let releaseFullControl: () => void = () => {};
    vi.mocked(dispatchActionForGameSession).mockImplementation(async (action) => {
      if (action.type !== "SetPriorityPassingMode") return true;
      if (action.data.mode === "FullControl") {
        await new Promise<void>((resolve) => { releaseFullControl = resolve; });
      }
      engineMode = action.data.mode;
      return true;
    });

    act(() => usePreferencesStore.getState().setPriorityPassingMode("FullControl"));
    await waitFor(() => expect(vi.mocked(dispatchActionForGameSession).mock.calls.at(-1)?.[0])
      .toEqual({ type: "SetPriorityPassingMode", data: { mode: "FullControl" } }));
    // Back to Normal before the first send returns.
    act(() => usePreferencesStore.getState().setPriorityPassingMode("Standard"));
    await act(async () => { releaseFullControl(); });

    await waitFor(() => expect(engineMode).toBe("Standard"));
    expect(usePreferencesStore.getState().priorityPassingMode).toBe("Standard");
  });

  it("explicitly syncs Un-card actions preference on session start, and updates when toggled", async () => {
    useGameStore.setState({ adapter, gameState, engineCommitEpoch: 1 });
    renderHook(() => useGameplayPreferencesSync());

    await waitFor(() => expect(dispatchActionForGameSession).toHaveBeenCalledTimes(3));
    expect(dispatchActionForGameSession).toHaveBeenNthCalledWith(
      3,
      { type: "UnAction", data: { action: { type: "SetEnabled", data: { enabled: false } } } },
      adapter,
      expect.any(Number),
    );

    act(() => usePreferencesStore.getState().setUnCardActionsEnabled(true));
    await waitFor(() =>
      expect(dispatchActionForGameSession).toHaveBeenLastCalledWith(
        { type: "UnAction", data: { action: { type: "SetEnabled", data: { enabled: true } } } },
        adapter,
        expect.any(Number),
      ),
    );
    expect(dispatchActionForGameSession).toHaveBeenCalledTimes(4);

    act(() => usePreferencesStore.getState().setUnCardActionsEnabled(false));
    await waitFor(() =>
      expect(dispatchActionForGameSession).toHaveBeenLastCalledWith(
        { type: "UnAction", data: { action: { type: "SetEnabled", data: { enabled: false } } } },
        adapter,
        expect.any(Number),
      ),
    );
    expect(dispatchActionForGameSession).toHaveBeenCalledTimes(5);
  });
});
