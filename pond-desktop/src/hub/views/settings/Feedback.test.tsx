import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../../../api/followSignIn", () => ({ openExternal: vi.fn() }));
vi.mock("../../../feedback/diagnostics", () => ({ collectDiagnostics: vi.fn() }));
vi.mock("../../../lib/copyText", () => ({ copyText: vi.fn() }));

import { openExternal } from "../../../api/followSignIn";
import { ConfirmProvider } from "../../../components/shared";
import { collectDiagnostics } from "../../../feedback/diagnostics";
import { DIAGNOSTICS_TEXT, FEEDBACK_COPY as COPY } from "../../../feedback/feedbackCopy";
import { ISSUES_URL, SECURITY_URL } from "../../../feedback/report";
import { readReports } from "../../../feedback/savedReports";
import { copyText } from "../../../lib/copyText";
import { FeedbackDetail } from "./Feedback";

const TEXT = "Dashboard: 0.2.0 (browser, macOS)\nRecent errors, newest first:\n- pond_server: could not reach [hidden]";
const NOTE = "The clock is wrong & late.\nSaa si sahihi.";

function show() {
  return render(<ConfirmProvider><FeedbackDetail go={() => {}} /></ConfirmProvider>);
}
const button = (name: string) => screen.getByRole<HTMLButtonElement>("button", { name });
const write = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });
const press = async (name: string) => { await act(async () => { fireEvent.click(button(name)); }); };
const turnOnDiagnostics = async () => { await act(async () => { fireEvent.click(screen.getByRole("switch")); }); };

/** The preview's fields as a person reads them. */
const previewed = (root: ParentNode = document) =>
  [...root.querySelectorAll<HTMLElement>("pre[data-param]")].map((pre) => [pre.dataset.param, pre.textContent]);
const openedLink = () => vi.mocked(openExternal).mock.calls.at(-1)![0];

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  vi.clearAllMocks();
  vi.spyOn(console, "info").mockImplementation(() => {});
  vi.spyOn(console, "warn").mockImplementation(() => {});
  vi.mocked(openExternal).mockResolvedValue(undefined);
  vi.mocked(copyText).mockResolvedValue(true);
  vi.mocked(collectDiagnostics).mockResolvedValue({ text: TEXT, errors: "included", incomplete: false });
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("Send feedback", () => {
  it("says before the button that the issue is public, and collects and opens nothing by itself", () => {
    show();
    const notice = screen.getByText(COPY.publicNotice);
    expect(notice.compareDocumentPosition(button(COPY.open)) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(screen.getByRole("switch").getAttribute("aria-checked")).toBe("false");
    expect(button(COPY.open).disabled).toBe(true);
    expect(collectDiagnostics).not.toHaveBeenCalled();
    expect(openExternal).not.toHaveBeenCalled();
  });

  it("opens a link that carries exactly what the preview shows, edits included", async () => {
    show();
    write(COPY.note.problem, NOTE);
    write(COPY.detail.problem, "1. Open Home");
    await turnOnDiagnostics();
    write(COPY.diagnosticsEdit, "Dashboard: 0.2.0\n- one line I kept");
    const shown = previewed();
    expect(shown).toContainEqual(["logs", "Dashboard: 0.2.0\n- one line I kept"]);

    await press(COPY.open);
    expect([...new URL(openedLink()).searchParams]).toEqual(shown);
  });

  it("leaves the diagnostics out again when they are switched off", async () => {
    show();
    write(COPY.note.problem, NOTE);
    await turnOnDiagnostics();
    expect(previewed()).toContainEqual(["logs", TEXT]);
    await turnOnDiagnostics();
    expect(previewed().some(([param]) => param === "logs")).toBe(false);
  });

  it("ignores diagnostics that arrive after they were switched off", async () => {
    let answer: (value: Awaited<ReturnType<typeof collectDiagnostics>>) => void = () => {};
    vi.mocked(collectDiagnostics).mockReturnValue(new Promise((resolve) => { answer = resolve; }));
    show();
    write(COPY.note.problem, NOTE);
    await turnOnDiagnostics();
    expect(screen.getByText(COPY.collecting)).toBeTruthy();
    expect(button(COPY.open).disabled).toBe(true);
    await turnOnDiagnostics();
    await act(async () => answer({ text: TEXT, errors: "included", incomplete: false }));
    expect(previewed().some(([param]) => param === "logs")).toBe(false);
    expect(button(COPY.open).disabled).toBe(false);
  });

  it("says when the Pond refused its errors, and when collecting failed", async () => {
    vi.mocked(collectDiagnostics).mockResolvedValueOnce({ text: TEXT, errors: "refused", incomplete: true });
    show();
    await turnOnDiagnostics();
    expect(screen.getByText(COPY.errorsRefused)).toBeTruthy();
    expect(screen.getByText(COPY.detailsFailed)).toBeTruthy();
    await turnOnDiagnostics();

    vi.mocked(collectDiagnostics).mockRejectedValueOnce(new Error("broken"));
    await turnOnDiagnostics();
    expect(screen.getByText(COPY.diagnosticsFailed)).toBeTruthy();
    expect(screen.getByRole("switch").getAttribute("aria-checked")).toBe("false");
  });

  it("uses the feature form for an idea", async () => {
    show();
    fireEvent.click(button(COPY.kinds.idea));
    write(COPY.note.idea, "Show the moon");
    await press(COPY.open);
    expect(new URL(openedLink()).searchParams.get("template")).toBe("feature.yml");
    expect(new URL(openedLink()).searchParams.get("what")).toBe("Show the moon");
  });
});

describe("what does not fit in a link", () => {
  it("says the diagnostics were cut and copies them whole", async () => {
    const long = Array.from({ length: 400 }, (_, i) => `- pond_server: could not save ${i}`).join("\n");
    show();
    write(COPY.note.problem, NOTE);
    await turnOnDiagnostics();
    write(COPY.diagnosticsEdit, long);
    expect(screen.getByText(COPY.shortened)).toBeTruthy();
    expect(previewed().find(([param]) => param === "logs")?.[1]).toContain(DIAGNOSTICS_TEXT.cut);
    await press(COPY.copyFull);
    expect(vi.mocked(copyText).mock.calls[0][0]).toContain(long);
    expect(screen.getByText(COPY.copied)).toBeTruthy();
  });

  it("does not open a link for words that are too long, but saves and copies them whole", async () => {
    const note = "ሰ".repeat(1000);
    show();
    write(COPY.note.problem, note);
    expect(screen.getByText(COPY.tooLong)).toBeTruthy();
    expect(button(COPY.open).disabled).toBe(true);
    await press(COPY.save);
    expect(readReports()?.[0].report.fields).toContainEqual({ param: "what-happened", value: note });
    await press(COPY.copyText);
    expect(vi.mocked(copyText).mock.calls[0][0]).toContain(note);
  });

  it("keeps the diagnostics with words that are too long, on screen, saved and copied", async () => {
    show();
    write(COPY.note.problem, "ሰ".repeat(1000));
    await turnOnDiagnostics();
    write(COPY.diagnosticsEdit, "one line I kept");
    expect(previewed()).toContainEqual(["logs", "one line I kept"]);
    await press(COPY.save);
    expect(readReports()?.[0].report.fields).toContainEqual({ param: "logs", value: "one line I kept" });
    await press(COPY.copyText);
    expect(vi.mocked(copyText).mock.calls[0][0]).toContain("one line I kept");
  });

  it("announces that the words are too long", () => {
    show();
    const regions = screen.getAllByRole("status");
    write(COPY.note.problem, "ሰ".repeat(1000));
    expect(regions.some((region) => region.contains(screen.getByText(COPY.tooLong)))).toBe(true);
  });
});

describe("a draft that was not sent", () => {
  it("is still there, diagnostics edits included, after leaving the screen", async () => {
    show();
    fireEvent.click(button(COPY.kinds.idea));
    write(COPY.note.idea, NOTE);
    await turnOnDiagnostics();
    write(COPY.diagnosticsEdit, "one line I kept");
    const shown = previewed();
    cleanup();
    show();
    expect(previewed()).toEqual(shown);
    expect(screen.getByLabelText<HTMLTextAreaElement>(COPY.diagnosticsEdit).value).toBe("one line I kept");
  });

  it("keeps the words when the screen is replaced while diagnostics are collected", async () => {
    vi.mocked(collectDiagnostics).mockReturnValue(new Promise(() => {}));
    show();
    write(COPY.note.problem, NOTE);
    await turnOnDiagnostics();
    cleanup();
    show();
    expect(screen.getByLabelText<HTMLTextAreaElement>(COPY.note.problem).value).toBe(NOTE);
    expect(screen.getByRole("switch").getAttribute("aria-checked")).toBe("false");
  });

  it("is forgotten once the report is saved", async () => {
    show();
    write(COPY.note.problem, NOTE);
    await press(COPY.save);
    cleanup();
    show();
    expect(screen.getByLabelText<HTMLTextAreaElement>(COPY.note.problem).value).toBe("");
  });

  it("says so when the browser cannot keep it", () => {
    vi.stubGlobal("sessionStorage", { getItem: () => null, removeItem: () => {}, setItem: () => { throw new Error("full"); } });
    show();
    expect(screen.queryByText(COPY.draftNotKept)).toBeNull();
    write(COPY.note.problem, NOTE);
    expect(screen.getByText(COPY.draftNotKept)).toBeTruthy();
  });
});

describe("saved reports", () => {
  async function saveOne() {
    show();
    write(COPY.note.problem, NOTE);
    await press(COPY.save);
    return screen.getByRole("listitem");
  }

  it("saves without opening anything, holding only what the preview showed", async () => {
    show();
    write(COPY.note.problem, NOTE);
    await turnOnDiagnostics();
    const shown = previewed();
    await press(COPY.save);
    expect(openExternal).not.toHaveBeenCalled();
    expect(readReports()?.[0].report.fields.map((f) => [f.param, f.value])).toEqual(shown);
    expect(screen.getByLabelText<HTMLTextAreaElement>(COPY.note.problem).value).toBe("");

    fireEvent.click(button(COPY.show));
    expect(previewed(screen.getByRole("listitem"))).toEqual(shown);
  });

  it("keeps an opened report until the person says it was sent", async () => {
    const item = await saveOne();
    await act(async () => { fireEvent.click(within(item).getByRole("button", { name: COPY.open })); });
    expect(screen.getByText(COPY.opened)).toBeTruthy();
    expect(readReports()?.[0].openedAt).toBeTruthy();
    await press(COPY.sent);
    expect(readReports()).toEqual([]);
    expect(screen.getByText(COPY.markedSent)).toBeTruthy();
  });

  it("describes each button with its report's title", async () => {
    const item = await saveOne();
    for (const each of within(item).getAllByRole("button")) {
      expect(document.getElementById(each.getAttribute("aria-describedby") ?? "")?.textContent).toBe("The clock is wrong & late.");
    }
  });

  it("says when it could not note that a report was opened", async () => {
    const item = await saveOne();
    const stored = localStorage.getItem("giap_feedback_reports");
    vi.stubGlobal("localStorage", { getItem: () => stored, setItem: () => { throw new Error("full"); } });
    await act(async () => { fireEvent.click(within(item).getByRole("button", { name: COPY.open })); });
    expect(openExternal).toHaveBeenCalledTimes(1);
    expect(screen.getByText(COPY.openedNotMarked)).toBeTruthy();
  });

  it("asks before deleting", async () => {
    await saveOne();
    await press(COPY.delete);
    const dialog = await screen.findByRole("dialog");
    expect(readReports()).toHaveLength(1);
    await act(async () => { fireEvent.click(within(dialog).getByRole("button", { name: COPY.delete })); });
    await waitFor(() => expect(readReports()).toEqual([]));
  });

  it("keeps the report and says so when GitHub cannot be opened, without logging it", async () => {
    vi.mocked(openExternal).mockRejectedValue(new Error("no browser for https://github.com/?what-happened=private"));
    show();
    write(COPY.note.problem, NOTE);
    await press(COPY.open);
    expect(screen.getByText(COPY.openFailed)).toBeTruthy();
    expect(readReports()).toHaveLength(1);
    expect(readReports()?.[0].openedAt).toBeUndefined();
    expect(JSON.stringify(vi.mocked(console.warn).mock.calls)).not.toContain("private");
  });

  it("leaves the words in the form when this device will not store them", async () => {
    vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => { throw new Error("full"); } });
    show();
    write(COPY.note.problem, NOTE);
    await press(COPY.save);
    expect(screen.getByText(COPY.saveFailed)).toBeTruthy();
    await press(COPY.open);
    expect(screen.getByText(COPY.openedNotSaved)).toBeTruthy();
    expect(screen.getByLabelText<HTMLTextAreaElement>(COPY.note.problem).value).toBe(NOTE);
  });

  it("says when stored reports cannot be read", () => {
    localStorage.setItem("giap_feedback_reports", "{broken");
    show();
    expect(screen.getByText(COPY.savedUnreadable)).toBeTruthy();
  });

  it("points at saving while the device is offline", () => {
    vi.spyOn(navigator, "onLine", "get").mockReturnValue(false);
    show();
    expect(screen.getByText(COPY.offline)).toBeTruthy();
  });
});

it("opens the reported issues and the private security page", async () => {
  show();
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: new RegExp(COPY.existing) })); });
  expect(openedLink()).toBe(ISSUES_URL);
  vi.mocked(openExternal).mockRejectedValueOnce(new Error("no browser"));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: new RegExp(COPY.security) })); });
  expect(openedLink()).toBe(SECURITY_URL);
  expect(screen.getByText(COPY.pageFailed)).toBeTruthy();
});
