// Reports kept on this device until the person says they were sent. A report holds only the fields
// the preview showed.

import type { FeedbackReport, ReportField } from "./report";

const KEY = "giap_feedback_reports";

export interface SavedReport {
  id: string;
  savedAt: string;
  /** When its link was last opened, which does not mean it was submitted. */
  openedAt?: string;
  report: FeedbackReport;
}

function isField(value: unknown): value is ReportField {
  const field = value as ReportField | null;
  return typeof field?.param === "string" && typeof field.value === "string";
}

function isSaved(value: unknown): value is SavedReport {
  const saved = value as SavedReport | null;
  return (
    typeof saved?.id === "string" &&
    typeof saved.savedAt === "string" &&
    Array.isArray(saved.report?.fields) &&
    saved.report.fields.every(isField)
  );
}

interface Stored {
  /** Newest first; null when what is stored is not a list. */
  reports: SavedReport[] | null;
  /** What this version cannot read, as text. */
  unreadable: string | null;
}

function read(): Stored {
  let stored: string | null = null;
  try {
    stored = localStorage.getItem(KEY);
    if (stored === null) return { reports: [], unreadable: null };
    const parsed: unknown = JSON.parse(stored);
    if (!Array.isArray(parsed)) throw new Error("not a list");
    const others = parsed.filter((entry) => !isSaved(entry));
    if (others.length > 0) console.warn(`[Feedback] ${others.length} saved reports could not be read`);
    return { reports: parsed.filter(isSaved), unreadable: others.length > 0 ? JSON.stringify(others) : null };
  } catch (e) {
    console.warn("[Feedback] saved reports could not be read:", e instanceof Error ? e.name : "unknown");
    return { reports: null, unreadable: stored };
  }
}

/** Newest first; null when what is stored cannot be read. */
export function readReports(): SavedReport[] | null {
  return read().reports;
}

function change(update: (reports: SavedReport[]) => SavedReport[]): boolean {
  const { reports, unreadable } = read();
  try {
    if (unreadable !== null) {
      // Another version of the app may still read these, so the list is not written over them.
      localStorage.setItem(`${KEY}_unreadable_${newId()}`, unreadable);
      console.info("[Feedback] saved reports that could not be read were set aside");
    }
    localStorage.setItem(KEY, JSON.stringify(update(reports ?? [])));
    return true;
  } catch (e) {
    console.warn("[Feedback] saved reports could not be written:", e instanceof Error ? e.name : "unknown");
    return false;
  }
}

// Not crypto.randomUUID: a dashboard opened over plain HTTP on the home network has none.
function newId(): string {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

/** Keeps a report; null when this device would not store it. */
export function saveReport(report: FeedbackReport): SavedReport | null {
  const saved: SavedReport = { id: newId(), savedAt: new Date().toISOString(), report };
  if (!change((reports) => [saved, ...reports])) return null;
  console.info("[Feedback] report saved on this device");
  return saved;
}

export function markOpened(id: string): boolean {
  const openedAt = new Date().toISOString();
  return change((reports) => reports.map((saved) => (saved.id === id ? { ...saved, openedAt } : saved)));
}

export function removeReport(id: string): boolean {
  return change((reports) => reports.filter((saved) => saved.id !== id));
}
