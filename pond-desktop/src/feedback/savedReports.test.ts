import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { markOpened, readReports, removeReport, saveReport } from "./savedReports";

const REPORT = { fields: [{ param: "title", value: "The clock is wrong" }] };
const KEY = "giap_feedback_reports";

beforeEach(() => {
  localStorage.clear();
  vi.spyOn(console, "info").mockImplementation(() => {});
  vi.spyOn(console, "warn").mockImplementation(() => {});
});
afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("saved reports", () => {
  it("keeps exactly the report's fields, newest first", () => {
    const first = saveReport(REPORT);
    const second = saveReport({ fields: [{ param: "title", value: "Another" }] });
    expect(readReports()).toEqual([second, first]);
    expect(first?.report).toEqual(REPORT);
  });

  it("stays after it was opened, until it is removed", () => {
    const saved = saveReport(REPORT)!;
    expect(markOpened(saved.id)).toBe(true);
    expect(readReports()?.[0].openedAt).toBeTruthy();
    expect(removeReport(saved.id)).toBe(true);
    expect(readReports()).toEqual([]);
  });

  it("answers null, not an empty list, when what is stored cannot be read", () => {
    localStorage.setItem(KEY, "{broken");
    expect(readReports()).toBeNull();
    localStorage.setItem(KEY, '"text"');
    expect(readReports()).toBeNull();
  });

  it("skips an entry of another shape and keeps the rest", () => {
    const saved = saveReport(REPORT);
    localStorage.setItem(KEY, JSON.stringify([null, { id: 1 }, { id: "x", savedAt: "y", report: { fields: [null] } }, saved]));
    expect(readReports()).toEqual([saved]);
  });

  const setAside = () =>
    Object.keys(localStorage).filter((key) => key.startsWith(`${KEY}_unreadable_`)).map((key) => localStorage.getItem(key));

  it("sets an unreadable list aside before saving over it", () => {
    localStorage.setItem(KEY, '{"version":2}');
    const saved = saveReport(REPORT);
    expect(readReports()).toEqual([saved]);
    expect(setAside()).toEqual(['{"version":2}']);
  });

  it("sets aside only the entries it cannot read, once", () => {
    const saved = saveReport(REPORT)!;
    localStorage.setItem(KEY, JSON.stringify([{ id: 1 }, saved]));
    expect(removeReport(saved.id)).toBe(true);
    expect(readReports()).toEqual([]);
    saveReport(REPORT);
    expect(setAside()).toEqual(['[{"id":1}]']);
  });

  it("leaves an unreadable list where it is when it cannot be set aside", () => {
    const setItem = vi.fn(() => { throw new DOMException("full", "QuotaExceededError"); });
    vi.stubGlobal("localStorage", { getItem: () => "{broken", setItem });
    expect(saveReport(REPORT)).toBeNull();
    expect(setItem).toHaveBeenCalledTimes(1);
    expect(setItem).not.toHaveBeenCalledWith(KEY, expect.anything());
  });

  it("says when the device would not store it", () => {
    vi.stubGlobal("localStorage", {
      getItem: () => null,
      setItem: () => { throw new DOMException("full", "QuotaExceededError"); },
    });
    expect(saveReport(REPORT)).toBeNull();
  });
});
