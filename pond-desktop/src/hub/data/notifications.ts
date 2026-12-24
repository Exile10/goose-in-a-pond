// ─── Notification center — type defs ──────────────────────────────────────────
// Two kinds of card: a schedule or routine run (Notifications.tsx builds them from scheduleRuns),
// and a household notice from the Pond, styled by its own category.

import type { ScheduleRunNotification } from "../../api/types";
import type { NoticeTarget } from "../../state/householdNotices";

/** `schedule` and `routine` are run cards; the rest are a household notice's own category. */
export type NotificationCategory =
  | "schedule"
  | "routine"
  | "info"
  | "alert"
  | "action_required";

/** A household notice's category as the centre styles it; an unknown one reads as `info`. */
export function noticeCategory(category: string): NotificationCategory {
  return category === "alert" || category === "action_required" ? category : "info";
}

/** A press's destination: a section, and for a notice the one thing it names there. */
export type NotificationAction = Omit<NoticeTarget, "label" | "section"> & {
  /** The words on the button. */
  label: string;
  route: string;
  /** Carried when route is "canvas" and the notification comes from a schedule run. */
  run?: ScheduleRunNotification;
};

export interface Notification {
  id: string;
  /** Whether a run card or a household notice, for marking it read. */
  source: "run" | "notice";
  category: NotificationCategory;
  title: string;
  body: string;
  /** ISO 8601 string */
  timestamp: string;
  read: boolean;
  action?: NotificationAction;
  /** What the notice is about (`data.kind` from the Pond), for its icon. */
  kind?: string;
  /** The screen the notice points at (`data.open`), for its icon when it names no kind. */
  open?: string;
}

export interface NotificationGroup {
  label: "Today" | "Yesterday" | "Earlier";
  items: Notification[];
}

// ─── Severity colour map ──────────────────────────────────────────────────────
/** Each category's hue. The icon's tint is mixed from it in CSS, so it suits a light or dark page. */
export const CATEGORY_COLOR: Record<NotificationCategory, string> = {
  schedule:        "#7C3AED",
  routine:         "#0D9488",
  info:            "#0EA5E9",
  alert:           "#DC2626",
  action_required: "#D97706",
};

/** The pictures a notification can carry; the view maps each to its icon. */
export type NoticeIcon =
  | "unlocked" | "schedule" | "routine" | "download" | "downloadFailed" | "disk" | "diskLow"
  | "extensions" | "offline" | "online" | "signIn" | "deviceRemoved" | "devices" | "chat"
  | "watch" | "models" | "remote" | "todos" | "news" | "cart" | "camera"
  | "info" | "alert" | "request";

/** By what the notice is about: the most specific picture there is. */
const ICON_FOR_KIND: Record<string, NoticeIcon> = {
  model_downloaded: "download",
  model_download_failed: "downloadFailed",
  startup_problems: "extensions",
  disk_low: "diskLow",
  disk_recovered: "disk",
  remote_access_down: "offline",
  remote_access_sign_in: "signIn",
  remote_access_restored: "online",
  pond_lost_power: "offline",
  pond_lost_internet: "offline",
  device_removed: "deviceRemoved",
  sign_in_expired: "signIn",
};

/** By the screen it opens, for a notice that names no kind ("My Pond unlocked" opens My Pond). */
const ICON_FOR_OPEN: Record<string, NoticeIcon> = {
  my_pond: "unlocked",
  schedule: "schedule",
  devices: "devices",
  chat: "chat",
  watch: "watch",
  models: "models",
  extensions: "extensions",
  remote_access: "remote",
  todos: "todos",
  news: "news",
  cart: "cart",
  vision_events: "camera",
};

const ICON_FOR_CATEGORY: Record<NotificationCategory, NoticeIcon> = {
  schedule: "schedule",
  routine: "routine",
  info: "info",
  alert: "alert",
  action_required: "request",
};

/**
 * The picture a notification carries: what it is about when the Pond says (its kind), else the
 * screen it opens, else its category's. So "My Pond unlocked" shows an open padlock and a model
 * download an arrow into a tray, where both used to show their category's warning or info sign.
 */
export function noticeIcon(n: Pick<Notification, "kind" | "open" | "category">): NoticeIcon {
  return (
    (n.kind && ICON_FOR_KIND[n.kind]) ||
    (n.open && ICON_FOR_OPEN[n.open]) ||
    ICON_FOR_CATEGORY[n.category]
  );
}

/** One row of the list: the newest of a run of identical notices, with the older ones it stands for. */
export interface NotificationRow {
  notification: Notification;
  /** Every notification the row stands for, newest first: just the one, or the whole repeat. */
  members: Notification[];
}

/**
 * Whether two notices lead to the same thing. The run or the task behind each is one occurrence of
 * it, so it does not count: an alert that went off all night stays one row, which opens the newest.
 */
function sameTarget(a: NotificationAction | undefined, b: NotificationAction | undefined): boolean {
  const target = (action: NotificationAction | undefined) =>
    JSON.stringify(action, (key, value) => (key === "runId" || key === "taskId" ? undefined : value));
  return target(a) === target(b);
}

/**
 * Folds notices that say the same thing one after another ("My Pond unlocked", five times) into one
 * row, so a repeated alert reads as one thing that happened several times. Schedule runs never fold:
 * each run is its own result. The list is newest first, and so is each row's `members`.
 */
export function foldRepeats(items: Notification[]): NotificationRow[] {
  const rows: NotificationRow[] = [];
  for (const n of items) {
    const last = rows[rows.length - 1];
    const same =
      last &&
      n.source === "notice" &&
      last.notification.source === "notice" &&
      n.category === last.notification.category &&
      n.title === last.notification.title &&
      n.body === last.notification.body &&
      sameTarget(n.action, last.notification.action);
    if (same) last.members.push(n);
    else rows.push({ notification: n, members: [n] });
  }
  return rows;
}

// ─── Grouping helper ──────────────────────────────────────────────────────────
export function groupNotifications(
  items: Notification[],
  now: Date = new Date(),
): NotificationGroup[] {
  const todayStr = toDateStr(now);
  const yesterdayDate = new Date(now);
  yesterdayDate.setDate(yesterdayDate.getDate() - 1);
  const yesterdayStr = toDateStr(yesterdayDate);

  const today: Notification[] = [];
  const yesterday: Notification[] = [];
  const earlier: Notification[] = [];

  for (const n of items) {
    const d = toDateStr(new Date(n.timestamp));
    if (d === todayStr) today.push(n);
    else if (d === yesterdayStr) yesterday.push(n);
    else earlier.push(n);
  }

  const groups: NotificationGroup[] = [];
  if (today.length)     groups.push({ label: "Today",     items: today });
  if (yesterday.length) groups.push({ label: "Yesterday", items: yesterday });
  if (earlier.length)   groups.push({ label: "Earlier",   items: earlier });
  return groups;
}

/** The day on the reader's own clock, not UTC's: at 02:00 in Nairobi it is already today. */
function toDateStr(d: Date): string {
  return `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;
}

// ─── Relative time formatter ──────────────────────────────────────────────────
export function relativeTime(timestamp: string, now: Date = new Date()): string {
  const diff = now.getTime() - new Date(timestamp).getTime();
  const mins  = Math.floor(diff / 60_000);
  const hours = Math.floor(diff / 3_600_000);
  const days  = Math.floor(diff / 86_400_000);

  if (mins < 1)   return "just now";
  if (mins < 60)  return `${mins}m ago`;
  if (hours < 24) return `${hours}h ago`;
  if (days === 1) {
    const ts = new Date(timestamp);
    return `Yesterday ${ts.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}`;
  }
  const ts = new Date(timestamp);
  return ts.toLocaleDateString([], { month: "short", day: "numeric" }) +
    " · " + ts.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}
