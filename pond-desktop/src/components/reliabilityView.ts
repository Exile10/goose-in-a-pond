import i18n from "../i18n";
import type { PastOutage, ReliabilityReport } from "../api/types";

export const RELIABILITY_DAYS = [7, 30] as const;
export type ReliabilityDays = (typeof RELIABILITY_DAYS)[number];

const DAY_MS = 24 * 60 * 60_000;

/**
 * The period whose report holds the cut a notice from `timestamp` tells of. The week stops a day
 * short, since a cut ends before its notice: a quiet-hours summary comes the morning after it.
 */
export function daysReaching(timestamp: string, now: Date): ReliabilityDays {
  const age = now.getTime() - Date.parse(timestamp);
  return age < 6 * DAY_MS ? 7 : 30;
}

export function share(n: number, of: number): string {
  if (of <= 0) return `${n}`;
  return `${n} of ${of} (${Math.round((n / of) * 100)}%)`;
}

export interface ReliabilityLine {
  label: string;
  value: string;
  /** A line that names a failure is drawn heavier; no hue carries the meaning. */
  problem?: boolean;
}

/** A length of time as a person says it roughly, in the words of the Pond's own notice (`about`). */
function roughly(secs: number): string {
  const minutes = Math.round(secs / 60);
  if (minutes < 1) return i18n.t("reliability.length.moment");
  if (minutes < 90) return i18n.t("reliability.length.minutes", { count: minutes });
  if (minutes < 36 * 60) return i18n.t("reliability.length.hours", { count: Math.round(minutes / 60) });
  return i18n.t("reliability.length.days", { count: Math.round(minutes / (24 * 60)) });
}

/** One cut: what went, when it was back, and for how long it was gone. */
export function outageLine(cut: PastOutage): ReliabilityLine {
  const back = new Date(cut.ended_at).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
  return {
    label: i18n.t(`reliability.cut.${cut.kind}`),
    value:
      cut.lasted_secs === null
        ? i18n.t("reliability.backUntimed", { back })
        : i18n.t("reliability.back", { back, length: roughly(cut.lasted_secs) }),
  };
}

/** The report in plain words, one line per fact a household would ask about. */
export function reliabilityLines(r: ReliabilityReport): ReliabilityLine[] {
  const { notices: n, turns: t, phones: p } = r;
  const unanswered = Math.max(0, t.asked - t.answered);
  return [
    { label: "Notices sent", value: `${n.queued}` },
    { label: "Fetched within a minute", value: share(n.fetched_within_a_minute, n.queued) },
    { label: "Fetched at all", value: share(n.fetched, n.queued) },
    { label: "Fetched after more than an hour", value: `${n.fetched_after_an_hour}`, problem: n.fetched_after_an_hour > 0 },
    { label: "Phone woken by push", value: share(n.woken, n.queued) },
    { label: "Shown on a phone", value: share(n.shown, n.fetched) },
    { label: "Opened", value: share(n.opened, n.shown) },
    { label: "Said aloud in the room", value: `${n.spoken}` },
    { label: "Messages answered", value: share(t.answered, t.asked) },
    { label: "Left without a reply", value: `${unanswered}`, problem: unanswered > 0 },
    { label: "Phones paired", value: p.test > 0 ? `${p.paired} (${p.test} for testing)` : `${p.paired}` },
    { label: "Phones that can be woken", value: share(p.with_push_token, p.paired) },
    { label: "Phones not seen lately", value: `${p.unseen}`, problem: p.unseen > 0 },
    { label: "Times the pond stopped", value: `${r.stops}` },
    { label: "Android push key", value: r.android_push_key ? "present" : "missing", problem: !r.android_push_key },
    { label: "Apple push key", value: r.apple_push_key ? "present" : "missing", problem: !r.apple_push_key },
  ];
}
