import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { DIAGNOSTICS_TEXT, FEEDBACK_COPY } from "./feedbackCopy";
import { AREAS, MAX_LINK_LENGTH, buildLink, buildReport, fitReport, reportText, type FeedbackDraft } from "./report";

const TEMPLATES = resolve(dirname(fileURLToPath(import.meta.url)), "../../../.github/ISSUE_TEMPLATE");

const DRAFT: FeedbackDraft = {
  kind: "problem",
  area: "Dashboard (pond-desktop)",
  note: "The clock is wrong.\nI expected Nairobi time.",
  detail: "1. Open Home",
  diagnostics: "Dashboard: 0.2.0 (browser, macOS)\nModel: gemma",
};

function linkFields(link: string): Array<[string, string]> {
  return [...new URL(link).searchParams];
}

describe("the issue forms", () => {
  it.each([
    ["problem", "bug.yml"],
    ["idea", "feature.yml"],
  ] as const)("a %s fills only fields %s has, with an area it offers", (kind, file) => {
    const form = readFileSync(resolve(TEMPLATES, file), "utf8");
    const ids = [...form.matchAll(/^ {4}id: (\S+)$/gm)].map((m) => m[1]);
    const params = buildReport({ ...DRAFT, kind }).fields.map((f) => f.param);
    expect(params.slice(0, 2)).toEqual(["template", "title"]);
    expect(ids).toEqual(expect.arrayContaining(params.slice(2)));
    for (const param of params) expect(FEEDBACK_COPY.fields[param], param).toBeTruthy();

    const options = [...form.split("id: area")[1].split("validations:")[0].matchAll(/^ {8}- (.+)$/gm)].map((m) => m[1]);
    expect([...options].sort()).toEqual([...AREAS].sort());
  });
});

describe("the link", () => {
  it("opens the form on the project's repository", () => {
    const url = new URL(buildLink(buildReport(DRAFT)));
    expect(url.origin + url.pathname).toBe("https://github.com/jarida-io/goose-in-a-pond/issues/new");
    expect(url.searchParams.get("template")).toBe("bug.yml");
    expect(url.searchParams.get("title")).toBe("The clock is wrong.");
  });

  it("carries every field exactly, in any script and with characters a link reserves", () => {
    const report = buildReport({
      ...DRAFT,
      note: "Saa si sahihi & 100% #1 + a=b?\nالساعة خاطئة\nሰዓቱ ተሳስቷል",
      diagnostics: "a: b\n- c",
    });
    expect(linkFields(buildLink(report))).toEqual(report.fields.map((f) => [f.param, f.value]));
  });

  it("carries a broken character as the preview shows it", () => {
    const report = buildReport({ ...DRAFT, note: "half \ud83d pair" });
    expect(linkFields(buildLink(report))).toEqual(report.fields.map((f) => [f.param, f.value]));
  });

  it("leaves out what was not filled in", () => {
    const params = buildReport({ ...DRAFT, detail: "  ", diagnostics: "" }).fields.map((f) => f.param);
    expect(params).toEqual(["template", "title", "area", "what-happened"]);
  });

  it("puts an idea's diagnostics in the field the feature form has", () => {
    const what = buildReport({ ...DRAFT, kind: "idea" }).fields.find((f) => f.param === "what")?.value;
    expect(what).toContain(DRAFT.note);
    expect(what).toContain(DRAFT.diagnostics);
  });

  it("cuts a long first line for the title at a whole character", () => {
    const title = buildReport({ ...DRAFT, note: "\u{1F9A2}".repeat(100) }).fields[1].value;
    expect(title).toBe(`${"\u{1F9A2}".repeat(72)}...`);
  });
});

describe("fitting a link", () => {
  it("changes nothing when it fits", () => {
    expect(fitReport(DRAFT)).toEqual({ report: buildReport(DRAFT), shortened: false, tooLong: false });
  });

  it("cuts the diagnostics from the end, keeps the person's words and says so", () => {
    const lines = Array.from({ length: 400 }, (_, i) => `- pond_server: could not save ${i}`);
    const { report, shortened, tooLong } = fitReport({ ...DRAFT, diagnostics: lines.join("\n") });
    const value = (param: string) => report.fields.find((f) => f.param === param)?.value ?? "";
    expect({ shortened, tooLong }).toEqual({ shortened: true, tooLong: false });
    expect(value("what-happened")).toBe(DRAFT.note);
    expect(value("steps")).toBe(DRAFT.detail);

    const kept = value("logs").split("\n");
    expect(kept.at(-1)).toBe(DIAGNOSTICS_TEXT.cut);
    expect(kept.slice(0, -1)).toEqual(lines.slice(0, kept.length - 1));
    // One more line would not have fitted.
    expect(buildLink(report).length).toBeLessThanOrEqual(MAX_LINK_LENGTH);
    const more = buildReport({ ...DRAFT, diagnostics: [...lines.slice(0, kept.length), DIAGNOSTICS_TEXT.cut].join("\n") });
    expect(buildLink(more).length).toBeGreaterThan(MAX_LINK_LENGTH);
  });

  it("drops one line too long to cut", () => {
    const { report, shortened } = fitReport({ ...DRAFT, diagnostics: "x".repeat(9000) });
    expect(shortened).toBe(true);
    expect(report.fields.some((f) => f.param === "logs")).toBe(false);
  });

  it("never cuts the person's words, and says when they do not fit", () => {
    // Each Amharic letter is nine characters in a link.
    const note = "ሰ".repeat(1000);
    const draft = { ...DRAFT, note };
    // The diagnostics stay too: there is no link to cut them for.
    expect(fitReport(draft)).toEqual({ report: buildReport(draft), shortened: false, tooLong: true });
    expect(buildReport(draft).fields).toContainEqual({ param: "what-happened", value: note });
    expect(buildReport(draft).fields).toContainEqual({ param: "logs", value: DRAFT.diagnostics });
  });
});

it("gives the whole report as text to copy", () => {
  const text = reportText(buildReport(DRAFT), FEEDBACK_COPY.fields);
  expect(text).toContain(DRAFT.note);
  expect(text).toContain(DRAFT.diagnostics);
  expect(text).not.toContain("bug.yml");
});
