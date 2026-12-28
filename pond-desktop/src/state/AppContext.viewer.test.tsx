// The bell's notices and runs are read once and then followed, so they have to be read again when
// this browser becomes someone else's.

import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, onTestFinished, vi } from "vitest";
import { ApiError, type HouseholdNotice } from "../api/types";

vi.mock("../api/PondApiClient", () => ({
  defaultServerUrl: () => "http://pond.test",
  api: {
    deviceSelf: vi.fn(),
    notificationHistory: vi.fn(),
    streamNotifications: vi.fn(),
    streamScheduleEvents: vi.fn(),
    getAllRecentRuns: vi.fn(),
    getOnboardingStatus: vi.fn(),
    heartbeatSelf: vi.fn(),
    getSessionMessages: vi.fn(),
    onSignInRequired: () => () => {},
    onSignedOut: vi.fn(() => () => {}),
  },
}));
vi.mock("../shell", () => ({ invoke: vi.fn(), listen: vi.fn(), isDesktopShell: () => false }));
vi.mock("../hub/state/hubDataStore", () => ({ refreshHomeData: vi.fn() }));

import { api } from "../api/PondApiClient";
import { __resetViewerForTests, viewerMayHaveChanged } from "../hooks/useViewer";
import { userRow } from "../test-support/keptRows";
import { AppContextProvider } from "./AppContext";
import { __resetChatRunForTests, getChatRun, openSession } from "./chatRunStore";
import { useAppDispatch, useAppState } from "./useAppContext";

const notice = (id: string): HouseholdNotice => ({
  id, category: "info", title: id, body: "", timestamp: "2026-12-28T07:00:00Z", data: null, read: false,
});

/** An open stream with nothing on it, which ends when the feed is stopped. */
async function* quiet(signal: AbortSignal): AsyncGenerator<never> {
  await new Promise<void>((resolve) => signal.addEventListener("abort", () => resolve(), { once: true }));
}

function pondAnswers(role: "owner" | "member" | "guest" | null, notices: string[], runs: string[] = []) {
  vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role });
  vi.mocked(api.notificationHistory).mockResolvedValue({ device_id: "d1", notifications: notices.map(notice) });
  vi.mocked(api.getAllRecentRuns).mockResolvedValue(
    runs.map((id) => ({ id, schedule_id: "s", schedule_name: id, status: "completed", started_at: "" })) as never,
  );
}

let shown: ReturnType<typeof useAppState>;
let dispatch: ReturnType<typeof useAppDispatch>;
function Listed() {
  const { householdNotices, scheduleRuns } = useAppState();
  shown = useAppState();
  dispatch = useAppDispatch();
  return <p data-testid="listed">{[...householdNotices, ...scheduleRuns].map((n) => n.id).join(" ")}</p>;
}
const listed = () => screen.getByTestId("listed").textContent;

beforeEach(() => {
  vi.mocked(api.streamNotifications).mockImplementation((_id, signal) => quiet(signal));
  vi.mocked(api.streamScheduleEvents).mockImplementation((signal) => quiet(signal));
  vi.mocked(api.getOnboardingStatus).mockResolvedValue({ onboarded: true } as never);
  vi.mocked(api.heartbeatSelf).mockResolvedValue(undefined);
});
afterEach(() => {
  cleanup();
  __resetChatRunForTests();
  __resetViewerForTests();
  vi.clearAllMocks();
});

async function open() {
  render(<AppContextProvider><Listed /></AppContextProvider>);
  await act(async () => {});
}

it("reads the older household notices once a visitor's dashboard is linked to a member", async () => {
  pondAnswers(null, ["own"]);
  await open();
  await waitFor(() => expect(listed()).toBe("own"));

  pondAnswers("member", ["own", "household"], ["brief"]);
  await act(async () => viewerMayHaveChanged());
  await waitFor(() => expect(listed()).toBe("own household brief"));
});

it("drops the household's notices and runs once a member is made a guest", async () => {
  pondAnswers("member", ["own", "household"], ["brief"]);
  await open();
  await waitFor(() => expect(listed()).toBe("own household brief"));

  pondAnswers("guest", ["own"]);
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
  await waitFor(() => expect(listed()).toBe("own"));
});

it("asks for the runs again when they cannot be read after the change, until someone else is looking", async () => {
  vi.useFakeTimers();
  onTestFinished(() => {
    vi.useRealTimers();
  });
  vi.spyOn(console, "warn").mockImplementation(() => {});
  pondAnswers("guest", []);
  await open();
  pondAnswers("member", [], ["brief"]);
  vi.mocked(api.getAllRecentRuns).mockRejectedValueOnce(new Error("429"));
  await act(async () => viewerMayHaveChanged());
  await act(() => vi.advanceTimersByTimeAsync(1_999));
  expect(listed()).toBe("");
  await act(() => vi.advanceTimersByTimeAsync(1));
  expect(listed()).toBe("brief");

  pondAnswers("guest", []);
  vi.mocked(api.getAllRecentRuns).mockRejectedValue(new Error("429"));
  await act(async () => viewerMayHaveChanged());
  pondAnswers("member", []);
  await act(async () => viewerMayHaveChanged());
  const reads = vi.mocked(api.getAllRecentRuns).mock.calls.length;
  await act(() => vi.advanceTimersByTimeAsync(30_000));
  expect(api.getAllRecentRuns).toHaveBeenCalledTimes(reads);
});

it("opens the run feed a visitor was refused as soon as they are a member", async () => {
  vi.spyOn(console, "warn").mockImplementation(() => {});
  pondAnswers("guest", []);
  // eslint-disable-next-line require-yield
  vi.mocked(api.streamScheduleEvents).mockImplementation(async function* () { throw new ApiError(403, "refused"); });
  await open();
  expect(api.streamScheduleEvents).toHaveBeenCalledTimes(1);
  pondAnswers("member", []);
  await act(async () => viewerMayHaveChanged());
  expect(api.streamScheduleEvents).toHaveBeenCalledTimes(2);
});

it("leaves the feeds alone on a focus that changed nobody", async () => {
  pondAnswers("member", ["own"]);
  await open();
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
  expect(api.deviceSelf).toHaveBeenCalledTimes(2);
  expect(api.notificationHistory).toHaveBeenCalledTimes(1);
});

it("reads the feeds again when a failed role read is followed by an answer, and leaves an unread run unread", async () => {
  vi.spyOn(console, "warn").mockImplementation(() => {});
  pondAnswers("member", ["own"], ["brief"]);
  vi.mocked(api.deviceSelf).mockRejectedValue(new Error("offline"));
  const live = { run_id: "live", schedule_id: "s", schedule_label: "live", status: "completed" };
  vi.mocked(api.streamScheduleEvents).mockImplementationOnce(async function* (signal) {
    yield { event: "message", data: JSON.stringify(live) } as never;
    yield* quiet(signal);
  });
  await open();
  await waitFor(() => expect(listed()).toBe("own live brief"));
  expect(shown.unreadRunCount).toBe(1);

  pondAnswers("member", ["own"], ["live", "brief"]);
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
  await act(async () => {});
  expect(api.deviceSelf).toHaveBeenCalledTimes(2);
  expect(api.getAllRecentRuns).toHaveBeenCalledTimes(2);
  expect(listed()).toBe("own live brief");
  expect(shown.unreadRunCount).toBe(1);
});

it("takes a member's schedule pop-ups and run report away once they are made a guest", async () => {
  pondAnswers("member", []);
  await open();
  const run = { id: "r1", scheduleName: "Ring the clinic" } as never;
  act(() => {
    dispatch({
      type: "SCHEDULE_RESULT",
      payload: { id: "r1", schedule_id: "s", schedule_label: "Ring the clinic", status: "running", timestamp: 0 },
    });
    dispatch({ type: "SET_DEBRIEF_CONTEXT", payload: { type: "debrief", run } });
  });
  expect(shown.scheduleToasts).toHaveLength(1);

  pondAnswers("guest", []);
  await act(async () => viewerMayHaveChanged());
  expect(shown).toMatchObject({ scheduleToasts: [], latestScheduleResult: null, debriefContext: null });
});

async function openConversation() {
  vi.mocked(api.getSessionMessages).mockResolvedValue([userRow({ content: "what did the doctor say" })]);
  await act(async () => {
    await openSession("sess-1");
    dispatch({ type: "SET_SESSION_ID", payload: "sess-1" });
    dispatch({ type: "APPEND_TRANSCRIPT", payload: { id: 1, role: "user", text: "spoken", timestamp: 0 } });
  });
  expect(getChatRun().messages).toHaveLength(1);
}

it("takes the open conversation off the screen once a member is made a guest", async () => {
  pondAnswers("member", []);
  await open();
  await openConversation();

  pondAnswers("guest", []);
  await act(async () => viewerMayHaveChanged());
  expect(getChatRun()).toMatchObject({ messages: [], sessionId: undefined });
  expect(shown).toMatchObject({ sessionId: null, transcript: [] });
});

it("leaves it open for a visitor whose dashboard is linked to them", async () => {
  pondAnswers(null, []);
  await open();
  await openConversation();

  pondAnswers("member", []);
  await act(async () => viewerMayHaveChanged());
  expect(getChatRun().messages).toHaveLength(1);
  expect(shown.sessionId).toBe("sess-1");
});

it("clears a removed member's conversation as soon as the dashboard is signed out, and says so once", async () => {
  vi.mocked(api.deviceSelf).mockResolvedValue({
    device_id: "d1", profile: { id: "grace", display_name: "Grace" }, role: "member",
  });
  await open();
  await openConversation();

  // One member is left, so a dashboard linked to nobody is the household's own.
  pondAnswers("owner", []);
  const signedOut = vi.mocked(api.onSignedOut).mock.lastCall![0];
  await act(async () => signedOut());
  expect(getChatRun()).toMatchObject({ messages: [], sessionId: undefined });
  expect(shown).toMatchObject({ sessionId: null, transcript: [], signedOut: true });

  act(() => dispatch({ type: "SET_SIGNED_OUT", payload: false }));
  expect(shown.signedOut).toBe(false);
});
