// Voice mode goes on in the open conversation, so it has to start over once this browser is
// someone else's, in the desktop shell and in a plain browser alike.

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DeviceSelf } from "./api/types";

const shell = vi.hoisted(() => ({
  desktop: true,
  heard: new Map<string, Set<(payload: unknown) => void>>(),
  invoke: vi.fn(),
}));
vi.mock("./shell", () => ({
  invoke: shell.invoke,
  isDesktopShell: () => shell.desktop,
  listen: (event: string, handler: (payload: unknown) => void) => {
    const handlers = shell.heard.get(event) ?? new Set();
    shell.heard.set(event, handlers.add(handler));
    return () => handlers.delete(handler);
  },
}));
vi.mock("./api/PondApiClient", () => ({
  defaultServerUrl: () => "http://pond.test",
  api: {
    deviceSelf: vi.fn(),
    connect: vi.fn(async () => "token"),
    getOnboardingStatus: vi.fn(async () => ({ onboarded: true })),
    getSettings: vi.fn(async () => ({})),
    listSessions: vi.fn(async () => []),
    getAllRecentRuns: vi.fn(async () => []),
    notificationHistory: vi.fn(async () => ({ device_id: "d1", notifications: [] })),
    streamNotifications: async function* () { await new Promise(() => {}); yield* []; },
    streamScheduleEvents: async function* () { await new Promise(() => {}); yield* []; },
    heartbeatSelf: vi.fn(async () => {}),
    onSignInRequired: () => () => {},
    onSignedOut: () => () => {},
  },
}));
vi.mock("./hub/state/hubDataStore", () => ({ refreshHomeData: vi.fn() }));
vi.mock("./modes/GuiMode", () => ({ GuiMode: () => null }));
const createVoiceBackend = vi.hoisted(() => vi.fn());
vi.mock("./modes/voice/VoiceBackend", () => ({ createVoiceBackend }));

import { App } from "./App";
import { api } from "./api/PondApiClient";
import { __resetViewerForTests, viewerMayHaveChanged } from "./hooks/useViewer";
import type { VoiceBackend } from "./modes/voice/VoiceBackend";
import { AppContextProvider } from "./state/AppContext";
import { useAppDispatch, useAppState } from "./state/useAppContext";

let state: ReturnType<typeof useAppState>;
let dispatch: ReturnType<typeof useAppDispatch>;
function Probe() {
  state = useAppState();
  dispatch = useAppDispatch();
  return null;
}

const as = (role: DeviceSelf["role"]) =>
  vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role });

async function becomes(role: DeviceSelf["role"]) {
  as(role);
  await act(async () => viewerMayHaveChanged());
}

async function openVoiceIn(session: string) {
  render(<AppContextProvider><Probe /><App /></AppContextProvider>);
  await act(async () => {});
  act(() => dispatch({ type: "SET_SESSION_ID", payload: session }));
  await act(async () => dispatch({ type: "SET_MODE", payload: "voice" }));
}

beforeEach(() => {
  localStorage.clear();
  __resetViewerForTests();
  shell.heard.clear();
  shell.invoke.mockReset();
  as("member");
});
afterEach(cleanup);

describe("voice mode in the desktop shell", () => {
  /** What the shell was asked of the voice child, in order, and the answers it still owes. */
  let asked: unknown[][];
  let owed: Array<(result?: unknown) => void>;
  const say = (event: string, payload: unknown) =>
    act(async () => [...(shell.heard.get(event) ?? [])].forEach((hear) => hear(payload)));
  const pay = (result?: unknown) => act(async () => owed.shift()!(result));

  beforeEach(() => {
    shell.desktop = true;
    asked = [];
    owed = [];
    shell.invoke.mockImplementation((command: string, ...args: unknown[]) => {
      if (command === "server_health") return Promise.resolve(true);
      asked.push([command, ...args]);
      return new Promise((resolve) => owed.push(resolve));
    });
  });

  afterEach(async () => {
    cleanup();
    await new Promise((resolve) => setTimeout(resolve, 5));
    owed.forEach((answer) => answer());
    await new Promise((resolve) => setTimeout(resolve));
  });

  it("stops the member's session, then starts a fresh one for the guest", async () => {
    await openVoiceIn("s-theirs");
    expect(asked).toEqual([["start_voice_session", { sessionId: "s-theirs" }]]);
    await pay("s-theirs");
    await say("voice-ready", { session_id: "s-theirs" });

    await becomes("guest");
    // Past the pause a stop on leaving voice mode waits: it must not reach the new session.
    await act(() => new Promise((resolve) => setTimeout(resolve, 5)));
    expect(asked.slice(1)).toEqual([["stop_voice_session"], ["start_voice_session", { sessionId: null }]]);

    await say("voice-tool-result", { tool: "calendar", id: "c1", content: "Clinic on Monday" });
    await say("voice-done", { session_id: "s-theirs" });
    await say("voice-session-ended", { code: 0, reason: "stopped", session_id: "s-theirs" });
    expect(state).toMatchObject({ sessionId: null, contextCards: [], transcript: [] });
    expect(asked).toHaveLength(3);

    await pay();
    await pay("s-guest");
    await say("voice-ready", { session_id: "s-guest" });
    expect(state).toMatchObject({ sessionId: "s-guest", voiceState: "wait" });
    expect(screen.getByRole("button", { name: "Stop session" })).toBeTruthy();
  });

  it("takes no session from a start that is answered after the change", async () => {
    await openVoiceIn("s-theirs");
    await becomes("guest");
    await pay("s-theirs");
    expect(state.sessionId).toBeNull();
  });

  it("shows no error of a start that fails after the change", async () => {
    await openVoiceIn("s-theirs");
    await becomes("guest");
    await pay(Promise.reject(new Error("spawn failed")));
    expect(state).toMatchObject({ voiceState: "idle", voiceError: null });
  });

  it("goes on for a visitor who becomes a member", async () => {
    as("guest");
    await openVoiceIn("s-own");
    await becomes("member");
    await act(() => new Promise((resolve) => setTimeout(resolve, 5)));
    expect(asked).toEqual([["start_voice_session", { sessionId: "s-own" }]]);
  });
});

describe("voice mode in a browser", () => {
  let backends: Array<{ [K in keyof VoiceBackend]: VoiceBackend[K] }>;
  beforeEach(() => {
    shell.desktop = false;
    backends = [];
    createVoiceBackend.mockImplementation(async () => {
      const backend = { destroy: vi.fn(), runPipeline: vi.fn(), recordWithVad: vi.fn() } as unknown as VoiceBackend;
      backends.push(backend);
      return backend;
    });
  });

  it("drops the member's turn, and waits for the guest's", async () => {
    await openVoiceIn("s-theirs");
    act(() => backends[0].onStateChange!("speaking"));
    await becomes("guest");
    expect(backends[0].destroy).toHaveBeenCalled();
    expect(backends).toHaveLength(2);
    expect(state).toMatchObject({ sessionId: null, voiceState: "idle" });
  });

  it.each([
    ["asked for", [() => screen.getByRole("button", { name: /Start Listening/ }).click()]],
    ["begun by talking over a reply", [() => backends[0].onStateChange!("speaking"), () => backends[0].onWakeInterrupt!()]],
  ])("sends nothing of a recording %s that ends after the change", async (_how, steps) => {
    await openVoiceIn("s-theirs");
    let end: (wav: Blob) => void = () => {};
    vi.mocked(backends[0].recordWithVad).mockReturnValue(new Promise((resolve) => { end = resolve; }));
    for (const step of steps) act(step);
    expect(state.voiceState).toBe("recording");
    await becomes("guest");
    await act(async () => end(new Blob(["words"])));
    expect(backends[0].runPipeline).not.toHaveBeenCalled();
    expect(state).toMatchObject({ voiceState: "idle", transcript: [] });
  });
});
