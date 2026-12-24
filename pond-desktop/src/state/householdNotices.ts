// The notification centre's household notices: what the Pond raised (model downloads, disk,
// remote access, pairing, Matter, rules, proposals, schedule results...), merged from the
// history the Pond keeps (`GET /notifications/history`) and its live stream. Pure, so the
// reducer, the bell and the page all count and order the same list.
// docs/architecture/notifications.md, "The dashboard", is the contract.

import type { GuiSection } from "../desktopState";
import type { HouseholdNotice, ScheduleRunNotification } from "../api/types";

/** The most notices kept in memory; the Pond's history answers at most 200 per read. */
export const NOTICE_CAP = 200;

/** `data.transient`: a live-only status (the model warming up), which the centre never lists. */
export function isTransient(notice: Pick<HouseholdNotice, "data">): boolean {
  return notice.data?.transient === true;
}

/**
 * The household id of a notice as this device received it. A copy queued for this device (a
 * member's notice, or a phone's copy of a broadcast) carries `"{id}:{deviceId}"`, the Pond's
 * `per_device_notification_id`; the history lists the notice under `id`.
 */
export function historyId(id: string, deviceId: string): string {
  const suffix = `:${deviceId}`;
  return deviceId && id.endsWith(suffix) ? id.slice(0, -suffix.length) : id;
}

/**
 * Merge `incoming` into `existing` by id, newest first. A notice already marked read on either
 * side stays read: the Pond's flag may lag a mark this screen has just sent, and a live copy
 * arrives unread. Content comes from `incoming`.
 */
export function mergeNotices(
  existing: HouseholdNotice[],
  incoming: HouseholdNotice[],
): HouseholdNotice[] {
  const byId = new Map(existing.map((n) => [n.id, n]));
  for (const n of incoming) {
    if (isTransient(n)) continue;
    const known = byId.get(n.id);
    byId.set(n.id, { ...n, read: n.read || (known?.read ?? false) });
  }
  return [...byId.values()]
    .sort((a, b) => Date.parse(b.timestamp) - Date.parse(a.timestamp))
    .slice(0, NOTICE_CAP);
}

/**
 * The run a schedule-result notice reports on, when that run already has its own card in the
 * centre: that card (with "View on Canvas") speaks for it, so the notice is not listed twice.
 */
export function foldedIntoRun(
  notice: HouseholdNotice,
  runs: ScheduleRunNotification[],
): boolean {
  if (notice.data?.open !== "schedule") return false;
  const runId = notice.data?.run_id;
  return typeof runId === "string" && runs.some((r) => r.id === runId);
}

/** The notices the centre lists: every one not folded into a schedule run's card. */
export function listedNotices(
  notices: HouseholdNotice[],
  runs: ScheduleRunNotification[],
): HouseholdNotice[] {
  return notices.filter((n) => !foldedIntoRun(n, runs));
}

/** What the bell and the page header count: unread runs plus unread listed notices. */
export function centreUnreadCount(
  runs: ScheduleRunNotification[],
  notices: HouseholdNotice[],
): number {
  return (
    runs.filter((r) => !r.read).length +
    listedNotices(notices, runs).filter((n) => !n.read).length
  );
}

/**
 * A thing a notice asked a screen to open. The Notifications page asks (`REQUEST_PLACE`), goes to
 * the screen, and the screen takes it once (`useRequestedPlace`). A conversation and a web watch
 * have their own requests in the reducer.
 */
export type RequestedPlace =
  /** One schedule's runs, at the run the notice reports on. */
  | { kind: "schedule"; scheduleId: string; runId: string | null }
  | { kind: "anchor"; anchorId: string }
  | { kind: "deliverable"; deliverableId: string }
  | { kind: "questions"; batchId: string | null }
  | { kind: "idea_cards"; cardId: string | null }
  | { kind: "goose_activity" }
  | { kind: "specialists" }
  /** A suggestion waiting for a yes or a no, among Home's. */
  | { kind: "proposal"; proposalId: string }
  /** What the cameras saw; every camera's when the notice knows no single one. */
  | { kind: "camera_events"; cameraId: string | null }
  /** The phones waiting to be let in, and the request the notice is about. */
  | { kind: "pairing_requests"; requestId: string | null };

/** What a notice opens on the Notifications page itself. */
export type PlaceHere = { kind: "task"; taskId: string } | { kind: "reliability" };

/** Where a press on a notice leads: a screen, and the one thing on it when the notice names one. */
export interface NoticeTarget {
  /** Names the action: `notifications.open.{label}` in i18n.ts. */
  label: string;
  section: GuiSection;
  sessionId?: string;
  watchId?: string;
  place?: RequestedPlace;
  here?: PlaceHere;
  /** The category of the settings catalogue to start at. */
  settingsCategory?: string;
}

/** The shape of an id the Pond mints: nothing that could be a path or a query. */
const POND_ID = /^[A-Za-z0-9_-]{1,128}$/;

/** A camera's id is the name the household gave it ("Back yard"), so any words, but no control characters. */
const CAMERA_NAME = /^\P{Cc}{1,128}$/u;

/** How long a phone's request to be let in stands (`REQUEST_TTL_MINUTES` on the Pond). */
const PAIRING_REQUEST_MS = 10 * 60_000;

/** Starts the id of "N notices from quiet hours" (`morning_notice` on the Pond). */
const QUIET_SUMMARY = "quiet-";

/** The screen for a kind of notice the Pond used to send with no `open`, so stored ones lead there. */
const OPEN_FOR_KIND: Record<string, string> = {
  pond_lost_power: "reliability",
  pond_lost_internet: "reliability",
  sign_in_expired: "extensions",
};

/**
 * Where a press on a notice leads on the dashboard, or null when it has no screen that is really
 * about the notice: the row then shows no action and a press only marks it read. So `my_pond`,
 * `todos`, `news`, `cart` and `check_in`, which are screens of the phone, open nothing here, and
 * neither does a hint this dashboard does not know, nor a pairing request that has lapsed by `now`.
 * An id not of the shape the Pond mints is dropped and the screen kept, except a camera's, which
 * would open every other camera instead. "Route hints" in docs/architecture/notifications.md is the
 * contract.
 */
export function noticeTarget(
  notice: Pick<HouseholdNotice, "id" | "data" | "timestamp">,
  now: Date,
): NoticeTarget | null {
  const data = notice.data;
  if (!data) return null;
  // A summary stands for several notices, and an older Pond gave it a copy of one of theirs. Only
  // one led by a single notice (an outage) is about that notice.
  if (notice.id.startsWith(QUIET_SUMMARY) && data.leads_morning !== true) return null;

  const id = (key: string): string | null => {
    const raw = data[key];
    return typeof raw === "string" && POND_ID.test(raw) ? raw : null;
  };

  // What an action asks for is more exact than the `open` beside it, which older apps read.
  switch (data.action) {
    case "pairing_request":
      if (now.getTime() - Date.parse(notice.timestamp) >= PAIRING_REQUEST_MS) return null;
      return {
        label: "pairingRequest",
        section: "pairing",
        place: { kind: "pairing_requests", requestId: id("request_id") },
      };
    case "agent_offer":
      return { label: "specialists", section: "mygoose", place: { kind: "specialists" } };
    case "device_link":
      // Answered on the member's phone alone.
      return null;
  }

  switch (data.open ?? OPEN_FOR_KIND[String(data.kind)]) {
    case "schedule": {
      const scheduleId = id("schedule_id");
      if (!scheduleId) return { label: "schedules", section: "schedules" };
      return {
        label: "schedule",
        section: "schedules",
        place: { kind: "schedule", scheduleId, runId: id("run_id") },
      };
    }
    case "chat": {
      // Before the conversation it may also name, which does not show the question.
      const proposalId = id("proposal_id");
      if (proposalId) {
        return { label: "proposal", section: "dashboard", place: { kind: "proposal", proposalId } };
      }
      const sessionId = id("session_id");
      if (sessionId) return { label: "chat", section: "chat", sessionId };
      const taskId = id("long_task_id");
      if (taskId) return { label: "task", section: "notifications", here: { kind: "task", taskId } };
      return { label: "chat", section: "chat" };
    }
    case "devices":
      return { label: "devices", section: "devices" };
    case "models":
      return { label: "models", section: "models" };
    case "extensions":
      return { label: "extensions", section: "extensions" };
    case "remote_access":
      return { label: "remoteAccess", section: "settings", settingsCategory: "connections" };
    case "watch": {
      const watchId = id("watch_id");
      return watchId
        ? { label: "watch", section: "watches", watchId }
        : { label: "watches", section: "watches" };
    }
    case "anchor": {
      const anchorId = id("anchor_id");
      if (!anchorId) return { label: "myGoose", section: "mygoose" };
      return { label: "anchor", section: "mygoose", place: { kind: "anchor", anchorId } };
    }
    case "deliverable": {
      const deliverableId = id("deliverable_id");
      if (!deliverableId) return { label: "myGoose", section: "mygoose" };
      return { label: "deliverable", section: "mygoose", place: { kind: "deliverable", deliverableId } };
    }
    case "questions":
      return { label: "questions", section: "mygoose", place: { kind: "questions", batchId: id("batch_id") } };
    case "idea_cards":
      return { label: "ideas", section: "mygoose", place: { kind: "idea_cards", cardId: id("card_id") } };
    case "goose_activity":
      return { label: "gooseActivity", section: "mygoose", place: { kind: "goose_activity" } };
    case "vision_events": {
      const named = data.camera_id ?? null;
      const cameraId = typeof named === "string" ? named.trim() : null;
      if (named !== null && (cameraId === null || !CAMERA_NAME.test(cameraId))) return null;
      return { label: "cameras", section: "logs", place: { kind: "camera_events", cameraId } };
    }
    case "reliability":
      return { label: "reliability", section: "notifications", here: { kind: "reliability" } };
    default:
      return null;
  }
}
