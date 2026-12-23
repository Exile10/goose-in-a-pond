import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { keepDraft, readDraft, type UnsentDraft } from "./feedbackDraft";

const KEY = "giap_feedback_draft";
const EMPTY: UnsentDraft = {
  kind: "problem", area: "Dashboard (pond-desktop)", note: "", detail: "", diagnostics: "", collected: null,
};
const DRAFT: UnsentDraft = {
  kind: "idea", area: "Swahili", note: "Saa si sahihi", detail: "", diagnostics: "edited",
  collected: { text: "Model: gemma", errors: "refused", incomplete: false },
};

beforeEach(() => {
  sessionStorage.clear();
  vi.spyOn(console, "warn").mockImplementation(() => {});
});
afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("the unsent draft", () => {
  it("comes back as it was written", () => {
    expect(readDraft()).toEqual(EMPTY);
    expect(keepDraft(DRAFT)).toBe(true);
    expect(readDraft()).toEqual(DRAFT);
  });

  it("is forgotten once it is empty", () => {
    keepDraft(DRAFT);
    expect(keepDraft({ ...EMPTY, kind: "idea" })).toBe(true);
    expect(sessionStorage.getItem(KEY)).toBeNull();
  });

  it.each([
    ["broken text", "{broken"],
    ["null", "null"],
    ["an area the forms do not have", JSON.stringify({ ...DRAFT, area: "Garden" })],
    ["diagnostics of another shape", JSON.stringify({ ...DRAFT, collected: { text: 1 } })],
  ])("starts empty and logs it for %s", (_what, stored) => {
    sessionStorage.setItem(KEY, stored);
    expect(readDraft()).toEqual(EMPTY);
    expect(console.warn).toHaveBeenCalled();
  });

  it("says when the browser will not keep it, without logging the words", () => {
    vi.stubGlobal("sessionStorage", { setItem: () => { throw new DOMException("Saa si sahihi", "QuotaExceededError"); } });
    expect(keepDraft(DRAFT)).toBe(false);
    expect(JSON.stringify(vi.mocked(console.warn).mock.calls)).not.toContain("sahihi");
  });
});
