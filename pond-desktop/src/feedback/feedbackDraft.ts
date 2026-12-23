// The report being written, kept for this browser tab so that leaving the screen, or having to sign
// in again, does not lose it. Session storage, because signing in reloads the page.

import type { Diagnostics } from "./diagnostics";
import { AREAS, type FeedbackDraft } from "./report";

const KEY = "giap_feedback_draft";

export interface UnsentDraft extends FeedbackDraft {
  /** What was collected; null while diagnostics are off or still being collected. */
  collected: Diagnostics | null;
}

const EMPTY: UnsentDraft = { kind: "problem", area: AREAS[0], note: "", detail: "", diagnostics: "", collected: null };

function isCollected(value: unknown): value is Diagnostics | null {
  if (value === null) return true;
  const found = value as Partial<Diagnostics> | undefined;
  return (
    typeof found?.text === "string" &&
    ["included", "refused", "failed"].includes(found.errors ?? "") &&
    typeof found.incomplete === "boolean"
  );
}

function isDraft(value: unknown): value is UnsentDraft {
  const draft = value as Partial<UnsentDraft> | null;
  return (
    (draft?.kind === "problem" || draft?.kind === "idea") &&
    AREAS.some((area) => area === draft.area) &&
    [draft.note, draft.detail, draft.diagnostics].every((text) => typeof text === "string") &&
    isCollected(draft.collected)
  );
}

export function readDraft(): UnsentDraft {
  try {
    const stored = sessionStorage.getItem(KEY);
    if (stored === null) return EMPTY;
    const draft: unknown = JSON.parse(stored);
    if (isDraft(draft)) return draft;
    console.warn("[Feedback] the unsent draft has another shape and was not used");
  } catch (e) {
    console.warn("[Feedback] the unsent draft could not be read:", e instanceof Error ? e.name : "unknown");
  }
  return EMPTY;
}

/** Whether the draft will still be there after the screen closes. An empty one is forgotten. */
export function keepDraft(draft: UnsentDraft): boolean {
  try {
    if (draft.note === "" && draft.detail === "" && draft.collected === null) sessionStorage.removeItem(KEY);
    else sessionStorage.setItem(KEY, JSON.stringify(draft));
    return true;
  } catch (e) {
    console.warn("[Feedback] the unsent draft could not be kept:", e instanceof Error ? e.name : "unknown");
    return false;
  }
}
