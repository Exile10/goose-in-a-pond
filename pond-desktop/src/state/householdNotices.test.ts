import { describe, expect, it } from "vitest";
import type { HouseholdNotice, ScheduleRunNotification } from "../api/types";
import {
  NOTICE_CAP,
  centreUnreadCount,
  foldedIntoRun,
  historyId,
  isTransient,
  listedNotices,
  mergeNotices,
  noticeTarget,
} from "./householdNotices";
import { reducer, buildInitialState } from "./reducer";

function notice(over: Partial<HouseholdNotice> = {}): HouseholdNotice {
  return {
    id: "n1",
    category: "info",
    title: "Model downloaded",
    body: "ready",
    timestamp: "2026-10-28T07:00:00Z",
    data: null,
    read: false,
    ...over,
  };
}

function run(id: string, read = false): ScheduleRunNotification {
  return {
    id,
    scheduleId: "s1",
    scheduleName: "Daily Brief",
    status: "completed",
    result: "ok",
    error: null,
    startedAt: "2026-10-28T07:00:00Z",
    finishedAt: "2026-10-28T07:00:01Z",
    durationMs: 1000,
    read,
    excerpt: "ok",
    recipe: null,
  };
}

describe("historyId", () => {
  it("maps this device's own copy back to the household id", () => {
    expect(historyId("proposal-7:pond-desktop-abc", "pond-desktop-abc")).toBe("proposal-7");
  });

  it("leaves a broadcast copy, and another device's suffix, alone", () => {
    expect(historyId("disk-1", "pond-desktop-abc")).toBe("disk-1");
    expect(historyId("proposal-7:phone-liz", "pond-desktop-abc")).toBe("proposal-7:phone-liz");
    expect(historyId("x:", "")).toBe("x:");
  });
});

describe("mergeNotices", () => {
  it("keeps one notice per id, newest first, with the incoming content", () => {
    const merged = mergeNotices(
      [notice({ id: "a", timestamp: "2026-10-28T06:00:00Z", body: "old" })],
      [
        notice({ id: "a", timestamp: "2026-10-28T06:00:00Z", body: "new" }),
        notice({ id: "b", timestamp: "2026-10-28T08:00:00Z" }),
      ],
    );
    expect(merged.map((n) => n.id)).toEqual(["b", "a"]);
    expect(merged[1].body).toBe("new");
  });

  it("a live copy of a notice read here, or read on the Pond, stays read", () => {
    const readHere = mergeNotices([notice({ read: true })], [notice({ read: false })]);
    expect(readHere[0].read).toBe(true);
    const readOnPond = mergeNotices([notice({ read: false })], [notice({ read: true })]);
    expect(readOnPond[0].read).toBe(true);
  });

  it("never keeps a transient status", () => {
    const warmup = notice({ id: "warmup-1", data: { kind: "pond_warmup", transient: true } });
    expect(isTransient(warmup)).toBe(true);
    expect(mergeNotices([], [warmup])).toEqual([]);
  });

  it("is capped", () => {
    const many = Array.from({ length: NOTICE_CAP + 5 }, (_, i) =>
      notice({ id: `n${i}`, timestamp: new Date(Date.UTC(2026, 9, 1, 0, i)).toISOString() }),
    );
    const merged = mergeNotices([], many);
    expect(merged).toHaveLength(NOTICE_CAP);
    expect(merged[0].id).toBe(`n${NOTICE_CAP + 4}`);
  });
});

describe("schedule notices and run cards", () => {
  const scheduleNotice = notice({
    id: "sched",
    data: { open: "schedule", schedule_id: "s1", run_id: "r1" },
  });

  it("folds a schedule notice into its run's card", () => {
    expect(foldedIntoRun(scheduleNotice, [run("r1")])).toBe(true);
    expect(listedNotices([scheduleNotice], [run("r1")])).toEqual([]);
  });

  it("lists it when its run has no card", () => {
    expect(foldedIntoRun(scheduleNotice, [run("r2")])).toBe(false);
    expect(listedNotices([scheduleNotice], [])).toEqual([scheduleNotice]);
  });

  it("counts unread runs and unread listed notices, once each", () => {
    expect(
      centreUnreadCount(
        [run("r1"), run("r2", true)],
        [scheduleNotice, notice({ id: "x" }), notice({ id: "y", read: true })],
      ),
    ).toBe(2);
  });
});

/** Where a notice leads `minutes` after it was sent, with an id no summary has. */
function leads(data: HouseholdNotice["data"], id = "n1", minutes = 1) {
  const sent = notice({ id, data });
  return noticeTarget(sent, new Date(Date.parse(sent.timestamp) + minutes * 60_000));
}

describe("noticeTarget", () => {
  it.each([
    ["devices", "devices"],
    ["models", "models"],
    ["extensions", "extensions"],
    ["chat", "chat"],
    ["schedule", "schedules"],
    ["watch", "watches"],
    ["anchor", "mygoose"],
    ["deliverable", "mygoose"],
  ])("opens the %s section alone when the notice names nothing on it", (hint, section) => {
    const target = leads({ open: hint });
    expect(target?.section).toBe(section);
    expect(target?.place).toBeUndefined();
  });

  it.each([
    [{ open: "schedule", schedule_id: "s1", run_id: "r1" }, "schedules", { kind: "schedule", scheduleId: "s1", runId: "r1" }],
    [{ open: "schedule", schedule_id: "s1" }, "schedules", { kind: "schedule", scheduleId: "s1", runId: null }],
    [{ open: "anchor", anchor_id: "a1" }, "mygoose", { kind: "anchor", anchorId: "a1" }],
    [{ open: "deliverable", deliverable_id: "d1" }, "mygoose", { kind: "deliverable", deliverableId: "d1" }],
    [{ open: "questions", anchor_id: "a1", batch_id: "b1" }, "mygoose", { kind: "questions", batchId: "b1" }],
    [{ open: "idea_cards", card_id: "c1" }, "mygoose", { kind: "idea_cards", cardId: "c1" }],
    [{ open: "goose_activity" }, "mygoose", { kind: "goose_activity" }],
    [{ open: "vision_events", camera_id: "front-door" }, "logs", { kind: "camera_events", cameraId: "front-door" }],
    [{ open: "vision_events" }, "logs", { kind: "camera_events", cameraId: null }],
    [{ open: "vision_events", camera_id: "Back yard" }, "logs", { kind: "camera_events", cameraId: "Back yard" }],
    [{ open: "vision_events", camera_id: " Cámara 2 " }, "logs", { kind: "camera_events", cameraId: "Cámara 2" }],
    [{ open: "vision_events", camera_id: "a".repeat(128) }, "logs", { kind: "camera_events", cameraId: "a".repeat(128) }],
    [{ open: "chat", proposal_id: "p1" }, "dashboard", { kind: "proposal", proposalId: "p1" }],
    // A conversation does not show the question, so the suggestion comes first.
    [{ open: "chat", proposal_id: "p1", session_id: "s1" }, "dashboard", { kind: "proposal", proposalId: "p1" }],
    [{ action: "pairing_request", request_id: "q1", open: "devices" }, "pairing", { kind: "pairing_requests", requestId: "q1" }],
    [{ action: "agent_offer", agent: "budget" }, "mygoose", { kind: "specialists" }],
  ])("leads %j to the thing it names", (data, section, place) => {
    expect(leads(data)).toMatchObject({ section, place });
  });

  it("opens a pairing request only for the ten minutes it stands", () => {
    const asks = { action: "pairing_request", request_id: "q1", open: "devices" };
    expect(leads(asks, "n1", 9.9)?.section).toBe("pairing");
    expect(leads(asks, "n1", 10)).toBeNull();
  });

  it.each([[""], ["   "], ["yard\u0000"], ["a\nb"], ["a".repeat(129)], [7], [{}]])(
    "opens no camera's events rather than another camera's for the unusable id %j",
    (camera_id) => {
      expect(leads({ open: "vision_events", camera_id })).toBeNull();
    },
  );

  it("opens remote access where it is switched on, in Settings", () => {
    expect(leads({ open: "remote_access" })).toMatchObject({ section: "settings", settingsCategory: "connections" });
  });

  it("opens the watch a notice names", () => {
    expect(leads({ open: "watch", watch_id: "0b7c-9f" })).toMatchObject({ section: "watches", watchId: "0b7c-9f" });
  });

  it("opens a task's conversation, or its own report when it was started outside one", () => {
    expect(leads({ open: "chat", long_task_id: "t1", session_id: "sess-1" })).toEqual({
      label: "chat",
      section: "chat",
      sessionId: "sess-1",
    });
    expect(leads({ open: "chat", long_task_id: "t1" })?.here).toEqual({ kind: "task", taskId: "t1" });
  });

  it("knows an outage and a lapsed sign-in stored before the Pond said what they open", () => {
    expect(leads({ kind: "pond_lost_power", leads_morning: true })?.here).toEqual({ kind: "reliability" });
    expect(leads({ kind: "pond_lost_internet", leads_morning: true })?.here).toEqual({ kind: "reliability" });
    expect(leads({ open: "reliability", kind: "pond_lost_power" })?.here).toEqual({ kind: "reliability" });
    expect(leads({ kind: "sign_in_expired" })?.section).toBe("extensions");
  });

  it.each([
    [null],
    [{}],
    [{ open: 3 }],
    [{ open: "garden" }],
    [{ open: "constructor" }],
    [{ kind: "constructor" }],
    [{ open: "my_pond" }],
    [{ open: "news", digest_id: "d1" }],
    [{ open: "cart", cart_id: "c1" }],
    [{ open: "notifications" }],
    [{ open: "check_in", quiet_pass: true }],
    [{ action: "todo_offer", open: "todos", reminder_id: "r1" }],
    [{ action: "device_link", request_id: "q1", open: "devices" }],
    [{ action: "form_confirm", id: "f1" }],
    [{ kind: "disk_unknown" }],
  ])("opens nothing for %j, which this dashboard has no screen for", (data) => {
    expect(leads(data)).toBeNull();
  });

  it("opens nothing for a quiet-hours summary, whatever notice it was given a copy of", () => {
    const copied = { open: "devices", quiet_pass: true };
    expect(leads(copied, "quiet-202612230700")).toBeNull();
    expect(leads(copied, "quiet-202612230700:phone-liz")).toBeNull();
    // One that repeats only what was addressed to its phone (`OWN_SUMMARY_PREFIX` on the Pond).
    expect(leads(copied, "quiet-own-202612230700-phone-ada")).toBeNull();
    // The same data on a notice of its own is not a summary's.
    expect(leads(copied)?.section).toBe("devices");
  });

  it("opens what leads a quiet-hours summary", () => {
    const outage = { open: "reliability", kind: "pond_lost_power", leads_morning: true };
    expect(leads(outage, "quiet-202612230700")?.here).toEqual({ kind: "reliability" });
  });

  it.each([["../settings"], [""], [7], ["a".repeat(129)]])(
    "drops an id the Pond does not mint (%j) and keeps the screen",
    (id) => {
      expect(leads({ open: "chat", session_id: id })).toEqual({ label: "chat", section: "chat" });
      expect(leads({ open: "watch", watch_id: id })).toEqual({ label: "watches", section: "watches" });
      expect(leads({ open: "schedule", schedule_id: id })).toEqual({ label: "schedules", section: "schedules" });
    },
  );
});

describe("reducer", () => {
  it("holds a requested watch until the watches screen takes it", () => {
    let state = reducer(buildInitialState(), { type: "REQUEST_WATCH", payload: "w1" });
    expect(state.requestedWatch).toBe("w1");
    state = reducer(state, { type: "TAKE_WATCH_REQUEST" });
    expect(state.requestedWatch).toBeNull();
    expect(reducer(state, { type: "TAKE_WATCH_REQUEST" })).toBe(state);
  });

  it("holds a requested place until the screen it is on takes it", () => {
    const place = { kind: "anchor", anchorId: "a1" } as const;
    let state = reducer(buildInitialState(), { type: "REQUEST_PLACE", payload: place });
    expect(state.requestedPlace).toBe(place);
    state = reducer(state, { type: "TAKE_PLACE_REQUEST" });
    expect(state.requestedPlace).toBeNull();
    expect(reducer(state, { type: "TAKE_PLACE_REQUEST" })).toBe(state);
  });

  it("holds a requested conversation until the chat takes it", () => {
    let state = reducer(buildInitialState(), { type: "REQUEST_CONVERSATION", payload: "sess-1" });
    expect(state.requestedConversation).toBe("sess-1");
    state = reducer(state, { type: "TAKE_CONVERSATION_REQUEST" });
    expect(state.requestedConversation).toBeNull();
    expect(reducer(state, { type: "TAKE_CONVERSATION_REQUEST" })).toBe(state);
  });

  it("merges notices by id and marks them read", () => {
    let state = buildInitialState();
    state = reducer(state, {
      type: "MERGE_HOUSEHOLD_NOTICES",
      payload: [notice({ id: "a" }), notice({ id: "b" })],
    });
    state = reducer(state, { type: "MERGE_HOUSEHOLD_NOTICES", payload: [notice({ id: "a" })] });
    expect(state.householdNotices.map((n) => n.id).sort()).toEqual(["a", "b"]);

    state = reducer(state, { type: "MARK_NOTICES_READ", payload: ["a"] });
    expect(state.householdNotices.find((n) => n.id === "a")?.read).toBe(true);
    expect(state.householdNotices.find((n) => n.id === "b")?.read).toBe(false);
  });

  it("records whether the notice feed is failing", () => {
    let state = buildInitialState();
    expect(state.noticeFeedFailed).toBe(false);
    state = reducer(state, { type: "SET_NOTICE_FEED_FAILED", payload: true });
    expect(state.noticeFeedFailed).toBe(true);
    const same = reducer(state, { type: "SET_NOTICE_FEED_FAILED", payload: true });
    expect(same).toBe(state);
  });
});
