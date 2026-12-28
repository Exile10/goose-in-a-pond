import { useEffect, useMemo, useState } from "react";
import { api } from "../api/PondApiClient";
import type { RequestedPlace } from "./householdNotices";

type SchedulePlace = Extract<RequestedPlace, { kind: "schedule" }>;

/** How far back a run a notice names is looked for. */
export const NAMED_RUN_REACH = 50;

/** The most schedules missing from the list whose runs are read for one page of notices. */
const GONE_READS_MAX = 20;

/** Names one schedule notice's target among those `useGoneSchedules` found gone. */
export function schedulePlaceKey(place: SchedulePlace): string {
  return `${place.scheduleId} ${place.runId ?? ""}`;
}

/**
 * The places, by `schedulePlaceKey`, with nothing left to show: the schedule is off the Pond, as a
 * one-off is once it has run, and so is the run. A place that has not been checked, or could not
 * be, is not among them, and the Schedules screen then says what is missing.
 */
export function useGoneSchedules(places: SchedulePlace[]): ReadonlySet<string> {
  const [gone, setGone] = useState<ReadonlySet<string>>(new Set());
  // One read per set of places, not per render or per notice marked read.
  const wanted = JSON.stringify(places);
  const asked = useMemo(() => JSON.parse(wanted) as SchedulePlace[], [wanted]);

  useEffect(() => {
    if (asked.length === 0) return;
    let live = true;

    async function look(): Promise<void> {
      const listed = new Set((await api.listSchedules()).map((s) => s.id));
      const missing = asked.filter((p) => !listed.has(p.scheduleId));
      const found = new Set(missing.filter((p) => p.runId === null).map(schedulePlaceKey));
      const withRuns = missing.filter((p) => p.runId !== null);
      for (const scheduleId of [...new Set(withRuns.map((p) => p.scheduleId))].slice(0, GONE_READS_MAX)) {
        if (!live) return;
        const kept = new Set((await api.getScheduleRuns(scheduleId, NAMED_RUN_REACH)).map((r) => r.id));
        for (const p of withRuns) {
          if (p.scheduleId === scheduleId && p.runId !== null && !kept.has(p.runId)) found.add(schedulePlaceKey(p));
        }
      }
      if (live) setGone(found);
    }

    look().catch((e) => console.warn("[notifications] could not check which schedules are gone:", e));
    return () => {
      live = false;
    };
  }, [asked]);

  return gone;
}
