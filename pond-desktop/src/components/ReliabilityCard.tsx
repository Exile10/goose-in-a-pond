import { useEffect, useState } from "react";
import { api } from "../api/PondApiClient";
import { ApiError } from "../api/types";
import type { PastOutage, ReliabilityReport } from "../api/types";
import i18n from "../i18n";
import {
  RELIABILITY_DAYS,
  outageLine,
  reliabilityLines,
  type ReliabilityDays,
  type ReliabilityLine,
} from "./reliabilityView";
import "./reliability-card.css";

type Load = { kind: "loading" } | { kind: "ready"; report: ReliabilityReport } | { kind: "locked" } | { kind: "failed" };

/** Cuts listed before the rest fold away, so a flaky line does not push the report off the page. */
const CUTS_SHOWN = 5;

function Lines({ lines }: { lines: ReliabilityLine[] }) {
  return (
    <dl className="rel__list">
      {lines.map((l, i) => (
        <div key={`${l.label}-${i}`} className="rel__row" data-problem={l.problem || undefined}>
          <dt>{l.label}</dt>
          <dd>{l.value}</dd>
        </div>
      ))}
    </dl>
  );
}

/** The power and internet cuts of the last `days` days, or a plain line when there were none. */
function Cuts({ outages, days }: { outages: PastOutage[]; days: number }) {
  const lines = outages.map(outageLine);
  const earlier = lines.slice(CUTS_SHOWN);
  return (
    <>
      <h3 className="rel__part">{i18n.t("reliability.cuts")}</h3>
      {lines.length === 0 ? (
        <p className="rel__quiet">{i18n.t("reliability.noCuts", { days })}</p>
      ) : (
        <Lines lines={lines.slice(0, CUTS_SHOWN)} />
      )}
      {earlier.length > 0 && (
        <details className="rel__earlier">
          <summary>{i18n.t("reliability.earlier", { count: earlier.length })}</summary>
          <Lines lines={earlier} />
        </details>
      )}
      <h3 className="rel__part">{i18n.t("reliability.rest")}</h3>
    </>
  );
}

interface Props {
  /** The period to start at. */
  startDays?: ReliabilityDays;
  /** Told each time a report, or the reason there is none, has been drawn. */
  onDrawn?: () => void;
}

/** Power and internet cuts, and whether notices arrived and messages were answered. Needs My Pond unlocked on a member's device. */
export function ReliabilityCard({ startDays = 7, onDrawn }: Props) {
  const [days, setDays] = useState<ReliabilityDays>(startDays);
  const [load, setLoad] = useState<Load>({ kind: "loading" });

  useEffect(() => {
    let live = true;
    setLoad({ kind: "loading" });
    (async () => {
      try {
        const report = await api.getReliability(days);
        if (live) setLoad({ kind: "ready", report });
      } catch (e) {
        if (live) setLoad(e instanceof ApiError && e.status === 403 ? { kind: "locked" } : { kind: "failed" });
      }
    })();
    return () => { live = false; };
  }, [days]);

  useEffect(() => {
    if (load.kind !== "loading") onDrawn?.();
  }, [load, onDrawn]);

  return (
    <section className="rel" aria-labelledby="rel-title">
      <header className="rel__head">
        <h2 className="rel__title" id="rel-title">Reliability</h2>
        <div className="rel__switch" role="group" aria-label="Period">
          {RELIABILITY_DAYS.map((d) => (
            <button key={d} type="button" className="rel__day" aria-pressed={days === d} onClick={() => setDays(d)}>
              {d} days
            </button>
          ))}
        </div>
      </header>
      {load.kind === "loading" && <p className="rel__quiet" role="status">Reading the last {days} days.</p>}
      {load.kind === "locked" && (
        <p className="rel__quiet" role="status">
          This is shown to a member whose My Pond is unlocked. Unlock it on your phone, then look again.
        </p>
      )}
      {load.kind === "failed" && <p className="rel__quiet" role="status">The pond could not read its record just now.</p>}
      {load.kind === "ready" && (
        <>
          {load.report.outages && <Cuts outages={load.report.outages} days={load.report.days} />}
          <Lines lines={reliabilityLines(load.report)} />
        </>
      )}
    </section>
  );
}
