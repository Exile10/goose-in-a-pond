// The feed holds real schedule runs and the Pond's household notices: no fixtures, so its count
// matches the bell's badge.

import { act, render, screen, cleanup, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, beforeEach, onTestFinished, vi } from "vitest";
import "../../i18n";
import type { HouseholdNotice, PastOutage, ReliabilityReport, ScheduleRunNotification } from "../../api/types";
import { centreUnreadCount } from "../../state/householdNotices";

const appState = {
  serverOnline: true,
  scheduleRuns: [] as ScheduleRunNotification[],
  householdNotices: [] as HouseholdNotice[],
  noticeFeedFailed: false,
};
const dispatch = vi.fn();
const markNotificationsRead = vi.fn();
const deviceSelf = vi.fn();

vi.mock("../../state/useAppContext", () => ({
  useAppState: () => appState,
  useAppDispatch: () => dispatch,
}));

const getLongTask = vi.fn();
const listSchedules = vi.fn();
const getScheduleRuns = vi.fn();
const getReliability = vi.fn();
vi.mock("../../api/PondApiClient", () => ({
  api: {
    markNotificationsRead: (ids: string[]) => markNotificationsRead(ids),
    deviceSelf: () => deviceSelf(),
    getLongTask: (id: string) => getLongTask(id),
    listSchedules: () => listSchedules(),
    getScheduleRuns: (id: string) => getScheduleRuns(id),
    getReliability: (days: number) => getReliability(days),
  },
}));

import { ConfirmProvider } from "../../components/shared";
import { doneTask } from "../../longtasks/longTaskFixtures";
import { takeSettingsCategory } from "../../settings/openCategory";
import { NotificationsView } from "./Notifications";
import { __resetViewerForTests } from "../../hooks/useViewer";

function notice(over: Partial<HouseholdNotice> = {}): HouseholdNotice {
  return {
    id: "n1",
    category: "info",
    title: "Model downloaded",
    body: '"qwen3" finished downloading and is ready to use.',
    timestamp: new Date().toISOString(),
    data: { open: "models", kind: "model_downloaded" },
    read: false,
    ...over,
  };
}

function run(over: Partial<ScheduleRunNotification> = {}): ScheduleRunNotification {
  return {
    id: "r1",
    scheduleId: "s1",
    scheduleName: "Morning briefing",
    status: "completed",
    result: "Read the news",
    error: null,
    startedAt: new Date().toISOString(),
    finishedAt: new Date().toISOString(),
    read: false,
    ...over,
  } as ScheduleRunNotification;
}

beforeEach(() => {
  __resetViewerForTests();
  cleanup();
  appState.serverOnline = true;
  appState.scheduleRuns = [];
  appState.householdNotices = [];
  appState.noticeFeedFailed = false;
  getLongTask.mockReset();
  listSchedules.mockReset();
  listSchedules.mockResolvedValue([{ id: "s" }, { id: "s1" }]);
  getScheduleRuns.mockReset();
  getScheduleRuns.mockResolvedValue([]);
  // Still reading, unless a test is about the report.
  getReliability.mockReset();
  getReliability.mockReturnValue(new Promise(() => {}));
  dispatch.mockReset();
  deviceSelf.mockReset();
  deviceSelf.mockResolvedValue({ device_id: "d1", profile: null, role: "owner" });
  markNotificationsRead.mockReset();
  markNotificationsRead.mockResolvedValue({ marked: 0 });
});

describe("what the feed will not remember", () => {
  it("shows the empty state on a pond that has raised nothing", async () => {
    render(<NotificationsView />);
    expect(await screen.findByText("Nothing here yet")).toBeTruthy();
    expect(screen.getByText("You're all caught up")).toBeTruthy();
  });

  it("says neither that all is read nor that there is nothing until it knows who is looking", async () => {
    let answer: (self: unknown) => void = () => {};
    deviceSelf.mockReturnValue(new Promise((resolve) => { answer = resolve; }));
    render(<NotificationsView />);
    expect(screen.queryByText("Nothing here yet")).toBeNull();
    expect(screen.queryByText("You're all caught up")).toBeNull();
    expect(screen.getByText(/^Checking what this device may be shown/)).toBeTruthy();

    await act(async () => answer({ device_id: "d1", profile: null, role: "member" }));
    expect(screen.getByText("Nothing here yet")).toBeTruthy();
    expect(screen.queryByText(/^Checking/)).toBeNull();
  });

  it("tells a visitor the household's notices are not shown, never that there are none", async () => {
    const NOT_SHOWN = "Not shown on this device: any notices meant for the household";
    deviceSelf.mockResolvedValue({ device_id: "d1", profile: null, role: "guest" });
    render(<NotificationsView />);
    expect(await screen.findByText(NOT_SHOWN)).toBeTruthy();
    expect(screen.queryByText("Nothing here yet")).toBeNull();
    expect(screen.queryByText("You're all caught up")).toBeNull();
    cleanup();

    // Their own notices are listed, with the line above them.
    appState.householdNotices = [notice({ read: true })];
    render(<NotificationsView />);
    expect(await screen.findByText(NOT_SHOWN)).toBeTruthy();
    expect(screen.getByText("Model downloaded")).toBeTruthy();
    expect(screen.queryByText("You're all caught up")).toBeNull();
  });

  it("invents no security, camera or battery events", () => {
    render(<NotificationsView />);
    expect(screen.queryByText("Front door unlocked")).toBeNull();
    expect(screen.queryByText("Garage door left open")).toBeNull();
    expect(screen.queryByText("Driveway — motion detected")).toBeNull();
    expect(screen.queryByText("Bedroom sensor — 12%")).toBeNull();
    expect(screen.queryByText("Earlier")).toBeNull();
  });

  /** The bell's badge is `centreUnreadCount`; the header must count the same. */
  it("counts exactly the unread runs and notices the bell counts", () => {
    appState.scheduleRuns = [
      run({ id: "r1", read: false }),
      run({ id: "r2", read: true }),
    ];
    appState.householdNotices = [
      notice({ id: "n1" }),
      notice({ id: "n2", read: true }),
      // Folded into run r1's card, so neither listed nor counted twice.
      notice({ id: "n3", data: { open: "schedule", schedule_id: "s1", run_id: "r1" } }),
    ];
    render(<NotificationsView />);
    const unread = centreUnreadCount(appState.scheduleRuns, appState.householdNotices);
    expect(unread).toBe(2);
    expect(screen.getByText(`${unread} unread`)).toBeTruthy();
  });

  it("still shows the runs the pond actually has", () => {
    appState.scheduleRuns = [run({ scheduleName: "Morning briefing" })];
    render(<NotificationsView />);
    expect(screen.getByText("Morning briefing triggered")).toBeTruthy();
    expect(screen.queryByText("Nothing here yet")).toBeNull();
  });

  it("previews a run that wrote markdown as plain text", () => {
    appState.scheduleRuns = [run({ result: "### Briefing\n\n*   **Exchange Rate:** 129 KES" })];
    render(<NotificationsView />);
    expect(screen.getByText("Briefing Exchange Rate: 129 KES")).toBeTruthy();
  });

  it("stays empty when the server is unreachable", async () => {
    appState.serverOnline = false;
    render(<NotificationsView />);
    expect(await screen.findByText("Nothing here yet")).toBeTruthy();
    expect(
      screen.getByText("Connect to Goose server to see schedule and routine history"),
    ).toBeTruthy();
  });
});

describe("the Pond's household notices", () => {
  it("lists every category with its title, body, time and styling", () => {
    appState.householdNotices = [
      notice({ id: "i", category: "info", title: "Model downloaded" }),
      notice({
        id: "a",
        category: "alert",
        title: "The Pond is running out of space",
        body: "Only 1 GB of 64 GB is free on the Pond's disk.",
      }),
      notice({
        id: "r",
        category: "action_required",
        title: "Remote access needs signing in",
        data: { open: "remote_access", kind: "remote_access_sign_in" },
      }),
    ];
    render(<NotificationsView />);

    const alert = screen.getByRole("article", { name: "The Pond is running out of space, unread" });
    expect(alert.getAttribute("data-category")).toBe("alert");
    expect(alert.textContent).toContain("Alert");
    expect(alert.textContent).toContain("Only 1 GB of 64 GB is free on the Pond's disk.");
    expect(alert.textContent).toContain("just now");

    const action = screen.getByRole("article", { name: "Remote access needs signing in, unread" });
    expect(action.getAttribute("data-category")).toBe("action_required");
    expect(action.textContent).toContain("Action needed");

    const info = screen.getByRole("article", { name: "Model downloaded, unread" });
    expect(info.getAttribute("data-category")).toBe("info");
    expect(info.textContent).not.toContain("Info");
  });

  it("renders an unknown category as info", () => {
    appState.householdNotices = [notice({ category: "something-new", title: "Odd one" })];
    render(<NotificationsView />);
    expect(
      screen.getByRole("article", { name: "Odd one, unread" }).getAttribute("data-category"),
    ).toBe("info");
  });

  it.each([
    ["schedule", "schedules", "Open schedules"],
    ["devices", "devices", "Open devices"],
    ["chat", "chat", "Open chat"],
    ["models", "models", "Open models"],
    ["extensions", "extensions", "Open extensions"],
    ["remote_access", "settings", "Open remote access"],
    ["watch", "watches", "Open watches"],
    ["goose_activity", "mygoose", "See what Goose did"],
    ["vision_events", "logs", "Open camera events"],
  ])("an %s hint opens the %s section", (hint, section, label) => {
    const go = vi.fn();
    appState.householdNotices = [notice({ id: "n9", title: "T", data: { open: hint } })];
    render(<NotificationsView go={go} />);
    fireEvent.click(screen.getByText(label));
    expect(go).toHaveBeenCalledWith(section, undefined);
    expect(dispatch).toHaveBeenCalledWith({ type: "MARK_NOTICES_READ", payload: ["n9"] });
    expect(markNotificationsRead).toHaveBeenCalledWith(["n9"]);
  });

  it("asks for the conversation a task-done notice names, then opens chat", () => {
    const go = vi.fn();
    appState.householdNotices = [
      notice({
        id: "long-task-t1",
        title: "Task done: How Embassies work?",
        data: { open: "chat", long_task_id: "t1", session_id: "sess-embassies" },
      }),
    ];
    render(<NotificationsView go={go} />);
    fireEvent.click(screen.getByText("Open chat"));
    expect(dispatch).toHaveBeenCalledWith({ type: "REQUEST_CONVERSATION", payload: "sess-embassies" });
    expect(go).toHaveBeenCalledWith("chat", undefined);
  });

  it("asks for the watch a watch notice names, then opens the watches screen", () => {
    const go = vi.fn();
    appState.householdNotices = [
      notice({ id: "w", title: "Price down: Subaru Forester", data: { open: "watch", watch_id: "watch-7" } }),
    ];
    render(<NotificationsView go={go} />);
    fireEvent.click(screen.getByText("Open the watch"));
    expect(dispatch).toHaveBeenCalledWith({ type: "REQUEST_WATCH", payload: "watch-7" });
    expect(go).toHaveBeenCalledWith("watches", undefined);
  });

  it("opens chat alone for a malformed conversation id", () => {
    const go = vi.fn();
    appState.householdNotices = [
      notice({ id: "p", title: "A suggestion", data: { open: "chat", session_id: "../settings" } }),
    ];
    render(<NotificationsView go={go} />);
    fireEvent.click(screen.getByText("Open chat"));
    expect(dispatch).not.toHaveBeenCalledWith(
      expect.objectContaining({ type: "REQUEST_CONVERSATION" }),
    );
    expect(go).toHaveBeenCalledWith("chat", undefined);
  });

  it("asks for the one thing a notice names, then opens the screen it is on", () => {
    const go = vi.fn();
    appState.householdNotices = [
      notice({ id: "d", title: "Ready: Plan for Diani trip", data: { open: "deliverable", deliverable_id: "d-1" } }),
    ];
    render(<NotificationsView go={go} />);
    fireEvent.click(screen.getByText("Read it"));
    expect(dispatch).toHaveBeenCalledWith({
      type: "REQUEST_PLACE",
      payload: { kind: "deliverable", deliverableId: "d-1" },
    });
    expect(go).toHaveBeenCalledWith("mygoose", undefined);
  });

  it("opens Settings at Connections for remote access", () => {
    appState.householdNotices = [notice({ id: "ra", title: "Remote access stopped", data: { open: "remote_access" } })];
    render(<NotificationsView go={vi.fn()} />);
    fireEvent.click(screen.getByText("Open remote access"));
    expect(takeSettingsCategory()).toBe("connections");
  });

  it("reads an agent's result here when it has no conversation, and comes back to the list", async () => {
    const task = doneTask();
    getLongTask.mockResolvedValue(task);
    const go = vi.fn();
    appState.householdNotices = [
      notice({ id: "agent-run-1", title: "From late-night-gate-alert", data: { open: "chat", long_task_id: task.id } }),
    ];
    render(
      <ConfirmProvider>
        <NotificationsView go={go} />
      </ConfirmProvider>,
    );
    fireEvent.click(screen.getByText("Open the report"));
    expect(await screen.findByText(task.goal)).toBeTruthy();
    expect(getLongTask).toHaveBeenCalledWith(task.id);
    expect(go).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Back to notifications" }));
    expect(screen.getByRole("article", { name: /late-night-gate-alert/ })).toBeTruthy();
  });

  it("goes down to the Reliability card for an outage, old or new", () => {
    const scroll = vi.fn();
    Element.prototype.scrollIntoView = scroll;
    onTestFinished(() => {
      delete (Element.prototype as Partial<Element>).scrollIntoView;
    });
    const go = vi.fn();
    appState.householdNotices = [
      notice({ id: "p", title: "Your Pond lost power", data: { kind: "pond_lost_power", leads_morning: true } }),
    ];
    render(<NotificationsView go={go} />);
    fireEvent.click(screen.getByText("Open reliability"));
    expect(scroll).toHaveBeenCalled();
    expect(document.activeElement?.className).toBe("nfeed__reliability");
    expect(go).not.toHaveBeenCalled();
  });

  describe("the report an outage notice opens", () => {
    const outage = (daysAgo: number) =>
      notice({
        id: `p${daysAgo}`,
        title: "Your Pond lost power",
        timestamp: new Date(Date.now() - daysAgo * 86_400_000).toISOString(),
        data: { kind: "pond_lost_power", open: "reliability" },
      });
    const report = (days: number, outages: PastOutage[]): ReliabilityReport => ({
      days,
      outages,
      notices: { queued: 0, woken: 0, fetched: 0, fetched_within_a_minute: 0, fetched_after_an_hour: 0, shown: 0, opened: 0, spoken: 0 },
      turns: { asked: 0, answered: 0 },
      phones: { paired: 0, test: 0, unseen: 0, with_push_token: 0 },
      stops: 0,
      android_push_key: true,
      apple_push_key: true,
    });
    const cut: PastOutage = { kind: "power", ended_at: new Date().toISOString(), lasted_secs: 7200 };

    it("reaches back 30 days for a notice older than a week", async () => {
      getReliability.mockImplementation(async (days: number) => report(days, days === 30 ? [cut] : []));
      appState.householdNotices = [outage(12)];
      render(<NotificationsView go={vi.fn()} />);
      await screen.findByText("No power or internet cuts in the last 7 days.");
      fireEvent.click(screen.getByText("Open reliability"));
      expect(await screen.findByText("Lost power")).toBeTruthy();
      expect(screen.getByRole("button", { name: "30 days" }).getAttribute("aria-pressed")).toBe("true");
      expect(getReliability.mock.calls).toEqual([[7], [30]]);
    });

    it("does not pull the list away after another notice was opened while it read", async () => {
      const scroll = vi.fn();
      Element.prototype.scrollIntoView = scroll;
      onTestFinished(() => {
        delete (Element.prototype as Partial<Element>).scrollIntoView;
      });
      getReliability.mockReturnValueOnce(new Promise(() => {}));
      getReliability.mockReturnValueOnce(new Promise(() => {}));
      getReliability.mockResolvedValue(report(7, [cut]));
      const task = doneTask();
      getLongTask.mockResolvedValue(task);
      appState.householdNotices = [
        outage(0),
        notice({ id: "agent-run-1", title: "From late-night-gate-alert", data: { open: "chat", long_task_id: task.id } }),
      ];
      render(
        <ConfirmProvider>
          <NotificationsView go={vi.fn()} />
        </ConfirmProvider>,
      );
      fireEvent.click(screen.getByText("Open reliability"));
      const pressed = scroll.mock.calls.length;
      fireEvent.click(screen.getByText("Open the report"));
      await screen.findByText(task.goal);
      fireEvent.click(screen.getByRole("button", { name: "Back to notifications" }));
      await screen.findByText("Lost power");
      expect(scroll).toHaveBeenCalledTimes(pressed);
    });

    it("is read again on every press, and brought up once it is drawn", async () => {
      const seen: string[] = [];
      Element.prototype.scrollIntoView = function (this: Element) {
        seen.push(this.textContent ?? "");
      };
      onTestFinished(() => {
        delete (Element.prototype as Partial<Element>).scrollIntoView;
      });
      getReliability.mockResolvedValueOnce(report(7, []));
      getReliability.mockResolvedValue(report(7, [cut]));
      appState.householdNotices = [outage(0)];
      render(<NotificationsView go={vi.fn()} />);
      await screen.findByText("No power or internet cuts in the last 7 days.");
      expect(seen).toEqual([]);

      fireEvent.click(screen.getByText("Open reliability"));
      await screen.findByText("Lost power");
      expect(seen.at(-1)).toContain("Lost power");
      fireEvent.click(screen.getByText("Open reliability"));
      await screen.findByText("Lost power");
      expect(getReliability.mock.calls).toEqual([[7], [7], [7]]);

      // Changing the period by hand moves nothing.
      const landed = seen.length;
      fireEvent.click(screen.getByRole("button", { name: "30 days" }));
      await screen.findByText("Lost power");
      expect(seen).toHaveLength(landed);
    });
  });

  it("offers no way to a one-off schedule once nothing is left of it, and keeps the one whose run is", async () => {
    getScheduleRuns.mockImplementation(async (id: string) => (id === "kept" ? [{ id: "r1" }] : []));
    appState.householdNotices = [
      notice({ id: "k", title: "Pay rent", data: { open: "schedule", schedule_id: "kept", run_id: "r1" } }),
      notice({ id: "g", title: "Call Mum", data: { open: "schedule", schedule_id: "gone", run_id: "r2" } }),
    ];
    render(<NotificationsView go={vi.fn()} />);
    await waitFor(() =>
      expect(screen.getByRole("article", { name: /Call Mum/ }).getAttribute("data-opens")).toBe("false"),
    );
    expect(screen.getByRole("article", { name: /Pay rent/ }).textContent).toContain("Open the schedule");
  });

  it("takes the arrow off a pairing request when it lapses with the page open", () => {
    vi.useFakeTimers();
    onTestFinished(() => {
      vi.useRealTimers();
    });
    appState.householdNotices = [
      notice({ id: "p", title: "A phone wants to pair", data: { action: "pairing_request", request_id: "q1" } }),
    ];
    render(<NotificationsView go={vi.fn()} />);
    expect(screen.getByText("Answer the request")).toBeTruthy();
    act(() => vi.advanceTimersByTime(11 * 60_000));
    expect(screen.queryByText("Answer the request")).toBeNull();
  });

  it("offers to answer a suggestion with no conversation open", () => {
    appState.householdNotices = [
      notice({ id: "s", title: "A suggestion", data: { open: "chat", proposal_id: "p-1" } }),
    ];
    render(<NotificationsView go={vi.fn()} />);
    fireEvent.click(screen.getByText("Answer the suggestion"));
    expect(dispatch).toHaveBeenCalledWith({
      type: "REQUEST_PLACE",
      payload: { kind: "proposal", proposalId: "p-1" },
    });
  });

  it("does not look or act like a button when there is nothing to open", () => {
    const go = vi.fn();
    appState.householdNotices = [
      notice({ id: "u", title: "My Pond unlocked", data: { open: "my_pond" } }),
      notice({ id: "m", title: "Model downloaded", data: { open: "models" } }),
    ];
    render(<NotificationsView go={go} />);
    const plain = screen.getByRole("article", { name: "My Pond unlocked, unread" });
    expect(plain.hasAttribute("tabindex")).toBe(false);
    expect(plain.getAttribute("data-opens")).toBe("false");
    expect(plain.querySelector(".ncard__cta svg")).toBeNull();
    const opens = screen.getByRole("article", { name: "Model downloaded, unread" });
    expect(opens.tabIndex).toBe(0);
    expect(opens.getAttribute("data-opens")).toBe("true");

    fireEvent.click(plain);
    expect(markNotificationsRead).toHaveBeenCalledWith(["u"]);
    expect(go).not.toHaveBeenCalled();
  });

  it("marks such a notice read from the keyboard too, and then offers nothing", () => {
    appState.householdNotices = [notice({ id: "u", title: "My Pond unlocked", data: { open: "my_pond" } })];
    render(<NotificationsView go={vi.fn()} />);
    fireEvent.click(screen.getByRole("button", { name: "Mark read" }));
    expect(markNotificationsRead).toHaveBeenCalledWith(["u"]);
    cleanup();
    appState.householdNotices = [{ ...appState.householdNotices[0], read: true }];
    render(<NotificationsView go={vi.fn()} />);
    expect(screen.queryByRole("button", { name: "Mark read" })).toBeNull();
  });

  it("names every action it offers in words", () => {
    const hints: HouseholdNotice["data"][] = [
      { open: "schedule" }, { open: "schedule", schedule_id: "s" }, { open: "chat" },
      { open: "chat", long_task_id: "t" }, { open: "chat", proposal_id: "p" }, { open: "devices" },
      { open: "models" }, { open: "extensions" }, { open: "remote_access" }, { open: "watch" },
      { open: "watch", watch_id: "w" }, { open: "anchor" }, { open: "anchor", anchor_id: "a" },
      { open: "deliverable", deliverable_id: "d" }, { open: "questions" }, { open: "idea_cards" },
      { open: "goose_activity" }, { open: "vision_events" }, { open: "reliability" },
      { action: "pairing_request" }, { action: "agent_offer" },
    ];
    appState.householdNotices = hints.map((data, i) => notice({ id: `h${i}`, title: `T${i}`, data }));
    render(<NotificationsView go={vi.fn()} />);
    const words = [...document.querySelectorAll(".ncard__cta")].map((b) => b.textContent ?? "");
    expect(words).toHaveLength(hints.length);
    expect(words.filter((w) => w.includes("notifications.open"))).toEqual([]);
  });

  it("offers no action for a notice with no hint, or one it does not know", () => {
    appState.householdNotices = [
      notice({ id: "x", title: "A rule fired", data: null }),
      notice({ id: "y", title: "From the future", data: { open: "garden" } }),
      notice({ id: "c", title: "Goose has a question for you", data: { open: "check_in", quiet_pass: true } }),
      notice({
        id: "l",
        title: "A dashboard asks to be yours",
        data: { action: "device_link", request_id: "q1", open: "devices", quiet_pass: true },
      }),
    ];
    render(<NotificationsView go={vi.fn()} />);
    expect(screen.queryByRole("button", { name: /^Open / })).toBeNull();
  });

  it("keeps a schedule run's card, with View on Canvas, instead of its notice", () => {
    appState.scheduleRuns = [run({ id: "r1", scheduleName: "Daily Brief" })];
    appState.householdNotices = [
      notice({
        id: "sched-notice",
        title: "Schedule: Daily Brief",
        data: { open: "schedule", schedule_id: "s1", run_id: "r1" },
      }),
    ];
    render(<NotificationsView />);
    expect(screen.getByText("Daily Brief triggered")).toBeTruthy();
    expect(screen.getByText("View on Canvas")).toBeTruthy();
    expect(screen.queryByText("Schedule: Daily Brief")).toBeNull();
  });

  it("says unread by a dot and a heavier row, never a coloured edge, and says it to a screen reader", () => {
    appState.householdNotices = [
      notice({ id: "u", title: "Unread one" }),
      notice({ id: "r", title: "Read one", read: true, timestamp: new Date(Date.now() - 60_000).toISOString() }),
    ];
    render(<NotificationsView />);
    const unread = screen.getByRole("article", { name: "Unread one, unread" });
    const read = screen.getByRole("article", { name: "Read one" });
    expect(unread.getAttribute("data-read")).toBe("false");
    expect(read.getAttribute("data-read")).toBe("true");
    expect(unread.querySelector(".ncard__dot")).toBeTruthy();
    expect(unread.getAttribute("style") ?? "").not.toContain("border");
  });

  it("folds identical notices in a row into one, which reads them all when opened", () => {
    // Midday, so four hours back stays in today's group: before 04:00 the fold splits at midnight.
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date(2026, 10, 25, 12, 0));
    onTestFinished(() => {
      vi.useRealTimers();
    });
    const at = (min: number) => new Date(Date.now() - min * 60_000).toISOString();
    const unlocked = { category: "alert", title: "My Pond unlocked", body: "Emmanuel's A57 unlocked it.", data: { open: "my_pond" } };
    appState.householdNotices = [
      notice({ id: "a1", ...unlocked, timestamp: at(6) }),
      notice({ id: "a2", ...unlocked, timestamp: at(60) }),
      notice({ id: "a3", ...unlocked, timestamp: at(180), read: true }),
      notice({ id: "m", timestamp: at(200) }),
      notice({ id: "a4", ...unlocked, timestamp: at(240) }),
    ];
    render(<NotificationsView />);
    const rows = screen.getAllByRole("article");
    // Three in a row fold into one; the one after the model notice starts its own row.
    expect(rows).toHaveLength(3);
    expect(rows[0].textContent).toContain("3 times");
    expect(rows[2].textContent).not.toContain("times");
    fireEvent.click(rows[0]);
    expect(markNotificationsRead).toHaveBeenCalledWith(["a1", "a2"]);
  });

  it("keeps an agent's repeated alert one row, though each run is a task of its own", () => {
    const at = (min: number) => new Date(Date.now() - min * 1000).toISOString();
    const alert = { title: "Late night gate alert", body: "Camera c920 saw someone." };
    appState.householdNotices = [
      notice({ id: "a1", ...alert, timestamp: at(1), data: { open: "chat", long_task_id: "t1" } }),
      notice({ id: "a2", ...alert, timestamp: at(2), data: { open: "chat", long_task_id: "t2" } }),
      notice({ id: "a3", ...alert, timestamp: at(3), data: { open: "deliverable", deliverable_id: "d1" } }),
      notice({ id: "a4", ...alert, timestamp: at(4), data: { open: "deliverable", deliverable_id: "d2" } }),
    ];
    render(<NotificationsView />);
    expect(screen.getAllByRole("article")).toHaveLength(3);
  });

  it("marks every run and notice read, here and on the Pond", () => {
    appState.scheduleRuns = [run({ id: "r1" })];
    appState.householdNotices = [
      notice({ id: "n1" }),
      notice({ id: "n2", read: true }),
      notice({ id: "n3", data: { open: "schedule", run_id: "r1" } }),
    ];
    render(<NotificationsView />);
    fireEvent.click(screen.getByText("Mark all read"));
    expect(dispatch).toHaveBeenCalledWith({ type: "MARK_ALL_RUNS_READ" });
    expect(dispatch).toHaveBeenCalledWith({
      type: "MARK_NOTICES_READ",
      payload: ["n1", "n3"],
    });
    expect(markNotificationsRead).toHaveBeenCalledWith(["n1", "n3"]);
  });

  it("says so when the read state could not be saved", async () => {
    markNotificationsRead.mockRejectedValue(new Error("offline"));
    vi.spyOn(console, "warn").mockImplementation(() => {});
    appState.householdNotices = [notice({ id: "n1" })];
    render(<NotificationsView />);
    fireEvent.click(screen.getByText("Mark all read"));
    await waitFor(() =>
      expect(screen.getByRole("alert").textContent).toContain("Could not save"),
    );
  });

  it("says so while the notices cannot be loaded", () => {
    appState.noticeFeedFailed = true;
    render(<NotificationsView />);
    expect(screen.getByText(/could not be loaded/).getAttribute("role")).toBe("status");
  });
});
