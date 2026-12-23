import { useEffect, useId, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { openExternal } from "../../../api/followSignIn";
import { Switch } from "../../../components/Switch";
import { useConfirm } from "../../../components/shared";
import { collectDiagnostics, type Diagnostics } from "../../../feedback/diagnostics";
import { FEEDBACK_COPY as COPY } from "../../../feedback/feedbackCopy";
import { keepDraft, readDraft } from "../../../feedback/feedbackDraft";
import {
  AREAS,
  ISSUES_URL,
  SECURITY_URL,
  buildLink,
  buildReport,
  fitReport,
  linkFits,
  reportText,
  type FeedbackArea,
  type FeedbackKind,
  type FeedbackReport,
} from "../../../feedback/report";
import { markOpened, readReports, removeReport, saveReport, type SavedReport } from "../../../feedback/savedReports";
import { copyText } from "../../../lib/copyText";
import { HubIco } from "../../primitives/HubIco";
import { HP_PATHS } from "../../primitives/icons";
import { DetailShell } from "./DetailShell";
import { Card, Row } from "./controls";
import "./feedback.css";

const KINDS: readonly FeedbackKind[] = ["problem", "idea"];

function subscribeToConnection(onChange: () => void) {
  window.addEventListener("online", onChange);
  window.addEventListener("offline", onChange);
  return () => {
    window.removeEventListener("online", onChange);
    window.removeEventListener("offline", onChange);
  };
}

function formatWhen(iso: string): string {
  return new Date(iso).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

interface Notice {
  /** The card whose button was pressed, so the answer appears beside it. */
  at: "write" | "saved" | "links";
  text: string;
  ok: boolean;
}

function NoticeLine({ notice, at }: { notice: Notice | null; at: Notice["at"] }) {
  return (
    <div role="status" aria-live="polite">
      {notice?.at === at && (
        <p className="fb-notice" data-ok={notice.ok}>
          {notice.text}
        </p>
      )}
    </div>
  );
}

/** Every field a report's link carries, as it carries it. */
function ReportPreview({ report }: { report: FeedbackReport }) {
  return (
    <dl className="fb-preview">
      {report.fields.map((field) => (
        <div key={field.param}>
          <dt>{COPY.fields[field.param]}</dt>
          <dd>
            <pre data-param={field.param}>{field.value}</pre>
          </dd>
        </div>
      ))}
    </dl>
  );
}

interface SavedItemProps {
  saved: SavedReport;
  onOpen: () => void;
  onCopy: (text: string) => void;
  onSent: () => void;
  onDelete: () => void;
}

function SavedItem({ saved, onOpen, onCopy, onSent, onDelete }: SavedItemProps) {
  const [shown, setShown] = useState(false);
  const titleId = useId();
  const { report } = saved;
  const fits = linkFits(report);
  return (
    <li aria-labelledby={titleId}>
      <span className="srow__text">
        <span className="srow__label" id={titleId}>
          {report.fields.find((field) => field.param === "title")?.value}
        </span>
        <span className="srow__sub">
          {saved.openedAt ? COPY.openedOn(formatWhen(saved.openedAt)) : COPY.savedOn(formatWhen(saved.savedAt))}
        </span>
      </span>
      {shown && <ReportPreview report={report} />}
      {!fits && <p className="fb-hint">{COPY.tooLong}</p>}
      <div className="fb-actions">
        <button className="mrow__btn" type="button" aria-describedby={titleId} aria-expanded={shown} onClick={() => setShown(!shown)}>
          {shown ? COPY.hide : COPY.show}
        </button>
        <button className="mrow__btn" type="button" aria-describedby={titleId} disabled={!fits} onClick={onOpen}>
          {COPY.open}
        </button>
        <button
          className="mrow__btn"
          type="button"
          aria-describedby={titleId}
          onClick={() => onCopy(fits ? buildLink(report) : reportText(report, COPY.fields))}
        >
          {fits ? COPY.copyLink : COPY.copyText}
        </button>
        <button className="mrow__btn" type="button" aria-describedby={titleId} onClick={onSent}>
          {COPY.sent}
        </button>
        <button className="mrow__btn" type="button" aria-describedby={titleId} onClick={onDelete}>
          {COPY.delete}
        </button>
      </div>
    </li>
  );
}

interface FeedbackDetailProps {
  go: (route: string) => void;
}

/** The form as a page of the hub's settings. The app's Settings page shows it under its own heading. */
export function FeedbackDetail({ go }: FeedbackDetailProps) {
  return (
    <DetailShell title={COPY.title} subtitle={COPY.subtitle} accent="#475569" onBack={() => go("settings")}>
      <FeedbackForm />
    </DetailShell>
  );
}

export function FeedbackForm() {
  const confirm = useConfirm();
  const online = useSyncExternalStore(subscribeToConnection, () => navigator.onLine);
  const ids = useId();

  const [unsent] = useState(readDraft);
  const [kind, setKind] = useState<FeedbackKind>(unsent.kind);
  const [area, setArea] = useState<FeedbackArea>(unsent.area);
  const [note, setNote] = useState(unsent.note);
  const [detail, setDetail] = useState(unsent.detail);
  const [collected, setCollected] = useState<Diagnostics | null>(unsent.collected);
  const [withDiagnostics, setWithDiagnostics] = useState(unsent.collected !== null);
  const [diagnostics, setDiagnostics] = useState(unsent.diagnostics);
  const [draftKept, setDraftKept] = useState(true);
  const [reports, setReports] = useState(readReports);
  const [notice, setNotice] = useState<Notice | null>(null);
  // Turning diagnostics off, or saving, abandons a collection still under way.
  const collection = useRef(0);

  const draft = useMemo(
    () => ({ kind, area, note, detail, diagnostics: withDiagnostics ? diagnostics : "" }),
    [kind, area, note, detail, diagnostics, withDiagnostics],
  );
  const fitted = useMemo(() => fitReport(draft), [draft]);
  const collecting = withDiagnostics && collected === null;
  const ready = note.trim() !== "" && !collecting;

  useEffect(() => {
    setDraftKept(keepDraft({ ...draft, collected }));
  }, [draft, collected]);

  function clearDiagnostics() {
    collection.current++;
    setWithDiagnostics(false);
    setCollected(null);
    setDiagnostics("");
  }

  async function changeDiagnostics(on: boolean) {
    clearDiagnostics();
    if (!on) return;
    const run = collection.current;
    setWithDiagnostics(true);
    try {
      const found = await collectDiagnostics();
      if (run !== collection.current) return;
      setCollected(found);
      setDiagnostics(found.text);
    } catch (e) {
      console.warn("[Feedback] diagnostics could not be collected:", e instanceof Error ? e.name : "unknown");
      if (run !== collection.current) return;
      clearDiagnostics();
      setNotice({ at: "write", text: COPY.diagnosticsFailed, ok: false });
    }
  }

  /** Moves the report from the form to the saved list. Null leaves the form as it was. */
  function keepReport(): SavedReport | null {
    const saved = saveReport(fitted.report);
    if (saved) {
      setReports(readReports());
      setNote("");
      setDetail("");
      clearDiagnostics();
    }
    return saved;
  }

  function save() {
    const saved = keepReport();
    setNotice({ at: "write", text: saved ? COPY.saved : COPY.saveFailed, ok: saved !== null });
  }

  async function open(report: FeedbackReport, saved: SavedReport | null, at: Notice["at"]) {
    try {
      await openExternal(buildLink(report));
      console.info("[Feedback] report handed to the browser");
      const marked = saved !== null && markOpened(saved.id);
      if (saved) setReports(readReports());
      const text = !saved ? COPY.openedNotSaved : marked ? COPY.opened : COPY.openedNotMarked;
      setNotice({ at, text, ok: marked });
    } catch (e) {
      // The error can repeat the link, which holds the report, so only its kind is logged.
      console.warn("[Feedback] GitHub could not be opened:", e instanceof Error ? e.name : "unknown");
      setNotice({ at, text: saved ? COPY.openFailed : COPY.openFailedNotSaved, ok: false });
    }
  }

  /** Kept before it is opened, so a failure to open or an unfinished form loses nothing. */
  function openNew() {
    const { report } = fitted;
    void open(report, keepReport(), "write");
  }

  function remove(saved: SavedReport, done: string) {
    const ok = removeReport(saved.id);
    setReports(readReports());
    setNotice({ at: "saved", text: ok ? done : COPY.updateFailed, ok });
  }

  async function deleteSaved(saved: SavedReport) {
    const sure = await confirm(COPY.deleteConfirm, { confirmLabel: COPY.delete, destructive: true });
    if (sure) remove(saved, COPY.deleted);
  }

  async function copy(text: string, at: Notice["at"]) {
    const ok = await copyText(text);
    setNotice({ at, text: ok ? COPY.copied : COPY.copyFailed, ok });
  }

  async function openPage(url: string) {
    try {
      await openExternal(url);
    } catch (e) {
      console.warn("[Feedback] a project page could not be opened:", e);
      setNotice({ at: "links", text: COPY.pageFailed, ok: false });
    }
  }

  const chevron = <HubIco d={HP_PATHS.chevR} size={16} color="var(--color-text-tertiary)" />;

  return (
    <>
      <Card>
        <div className="fb-block">
          <span className="fb-label" id={`${ids}-kind`}>{COPY.kindTitle}</span>
          <div className="hseg fb-kinds" role="group" aria-labelledby={`${ids}-kind`}>
            {KINDS.map((option) => (
              <button
                key={option}
                className="hseg__opt"
                type="button"
                data-active={kind === option}
                aria-pressed={kind === option}
                onClick={() => setKind(option)}
              >
                {COPY.kinds[option]}
              </button>
            ))}
          </div>
        </div>
        <div className="fb-block">
          <label className="fb-label" htmlFor={`${ids}-area`}>{COPY.area}</label>
          <select
            id={`${ids}-area`}
            className="fb-input"
            value={area}
            onChange={(e) => setArea(e.target.value as FeedbackArea)}
          >
            {AREAS.map((option) => <option key={option}>{option}</option>)}
          </select>
        </div>
        <div className="fb-block">
          <label className="fb-label" htmlFor={`${ids}-note`}>{COPY.note[kind]}</label>
          <textarea
            id={`${ids}-note`}
            className="fb-input"
            rows={5}
            value={note}
            onChange={(e) => setNote(e.target.value)}
          />
        </div>
        <div className="fb-block">
          <label className="fb-label" htmlFor={`${ids}-detail`}>{COPY.detail[kind]}</label>
          <textarea
            id={`${ids}-detail`}
            className="fb-input"
            rows={3}
            value={detail}
            aria-describedby={`${ids}-detail-hint`}
            onChange={(e) => setDetail(e.target.value)}
          />
          <p className="fb-hint" id={`${ids}-detail-hint`}>{COPY.detailHint}</p>
        </div>
      </Card>

      <Card title={COPY.diagnosticsTitle}>
        <Row
          label={COPY.diagnosticsLabel}
          sub={COPY.diagnosticsSub}
          control={
            <Switch checked={withDiagnostics} label={COPY.diagnosticsLabel} onChange={(on) => void changeDiagnostics(on)} />
          }
        />
        {collecting && <p className="fb-block fb-hint" role="status">{COPY.collecting}</p>}
        {withDiagnostics && collected && (
          <div className="fb-block">
            {collected.errors === "refused" && <p className="fb-hint">{COPY.errorsRefused}</p>}
            {collected.errors === "failed" && <p className="fb-hint">{COPY.errorsFailed}</p>}
            {collected.incomplete && <p className="fb-hint">{COPY.detailsFailed}</p>}
            <label className="fb-label" htmlFor={`${ids}-diagnostics`}>{COPY.diagnosticsEdit}</label>
            <textarea
              id={`${ids}-diagnostics`}
              className="fb-input fb-input--log"
              rows={8}
              spellCheck={false}
              value={diagnostics}
              onChange={(e) => setDiagnostics(e.target.value)}
            />
            <p className="fb-hint">{COPY.diagnosticsNote}</p>
          </div>
        )}
      </Card>

      <Card title={COPY.previewTitle}>
        <div className="fb-block">
          {note.trim() === "" ? <p className="fb-hint">{COPY.previewEmpty}</p> : <ReportPreview report={fitted.report} />}
          <div className="fb-status" role="status">
            {fitted.tooLong && <p className="fb-notice" data-ok={false}>{COPY.tooLong}</p>}
            {fitted.shortened && <p className="fb-notice" data-ok={false}>{COPY.shortened}</p>}
            {!draftKept && <p className="fb-notice" data-ok={false}>{COPY.draftNotKept}</p>}
            {!online && <p className="fb-notice" data-ok={false}>{COPY.offline}</p>}
          </div>
          <p className="fb-public">{COPY.publicNotice}</p>
          <div className="fb-actions">
            <button className="mrow__btn" type="button" disabled={!ready || fitted.tooLong} onClick={openNew}>
              {COPY.open}
            </button>
            <button className="mrow__btn" type="button" disabled={!ready} onClick={save}>
              {COPY.save}
            </button>
            {(fitted.tooLong || fitted.shortened) && (
              <button
                className="mrow__btn"
                type="button"
                onClick={() => void copy(reportText(buildReport(draft), COPY.fields), "write")}
              >
                {COPY.copyFull}
              </button>
            )}
          </div>
          <NoticeLine notice={notice} at="write" />
        </div>
      </Card>

      {(reports === null || reports.length > 0 || notice?.at === "saved") && (
        <Card title={COPY.savedTitle}>
          <div className="fb-block">
            <p className="fb-hint">{reports === null ? COPY.savedUnreadable : COPY.savedNote}</p>
            <NoticeLine notice={notice} at="saved" />
          </div>
          <ul className="fb-saved">
            {(reports ?? []).map((saved) => (
              <SavedItem
                key={saved.id}
                saved={saved}
                onOpen={() => void open(saved.report, saved, "saved")}
                onCopy={(text) => void copy(text, "saved")}
                onSent={() => remove(saved, COPY.markedSent)}
                onDelete={() => void deleteSaved(saved)}
              />
            ))}
          </ul>
        </Card>
      )}

      <Card>
        <Row label={COPY.existing} sub={COPY.existingSub} control={chevron} onClick={() => void openPage(ISSUES_URL)} />
        <Row label={COPY.security} sub={COPY.securitySub} control={chevron} onClick={() => void openPage(SECURITY_URL)} />
        <NoticeLine notice={notice} at="links" />
      </Card>
    </>
  );
}
