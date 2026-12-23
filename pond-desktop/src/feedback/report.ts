// A report as the fields of a GitHub issue form. The preview and the link are both made from
// `FeedbackReport.fields`, so what a person reads is what the link carries.

import { DIAGNOSTICS_TEXT } from "./feedbackCopy";

const REPOSITORY_URL = "https://github.com/jarida-io/goose-in-a-pond";
export const ISSUES_URL = `${REPOSITORY_URL}/issues`;
export const SECURITY_URL = `${REPOSITORY_URL}/security/policy`;

/** GitHub answers 414 a little above 8,000 characters. */
export const MAX_LINK_LENGTH = 8000;

const TITLE_LENGTH = 72;

export type FeedbackKind = "problem" | "idea";

/** The forms' Area options, spelled as in .github/ISSUE_TEMPLATE; report.test.ts compares them. */
export const AREAS = [
  "Dashboard (pond-desktop)",
  "Pond (server, voice, devices)",
  "Phone app (Goose on the Go)",
  "Docs",
  "Swahili",
  "Not sure",
] as const;
export type FeedbackArea = (typeof AREAS)[number];

export interface FeedbackDraft {
  kind: FeedbackKind;
  area: FeedbackArea;
  note: string;
  /** Steps for a problem, who needs it for an idea. */
  detail: string;
  /** Empty when the person did not add any. */
  diagnostics: string;
}

export interface ReportField {
  /** The query parameter: `template`, `title`, or a field id of the form. */
  param: string;
  value: string;
}

export interface FeedbackReport {
  fields: ReportField[];
}

export interface FittedReport {
  report: FeedbackReport;
  /** Diagnostics were cut to make the link fit. */
  shortened: boolean;
  /** The person's own words do not fit, so there is no link and the report is whole. */
  tooLong: boolean;
}

/** The note's first line, cut at a whole character. */
function titleFrom(note: string): string {
  const characters = [...(note.trim().split("\n")[0] ?? "").trim()];
  return characters.length <= TITLE_LENGTH
    ? characters.join("")
    : `${characters.slice(0, TITLE_LENGTH).join("").trimEnd()}...`;
}

export function buildReport({ kind, area, note, detail, diagnostics }: FeedbackDraft): FeedbackReport {
  const words = note.trim();
  const extra = diagnostics.trim();
  const fields: ReportField[] =
    kind === "problem"
      ? [
          { param: "template", value: "bug.yml" },
          { param: "title", value: titleFrom(note) },
          { param: "area", value: area },
          { param: "what-happened", value: words },
          { param: "steps", value: detail.trim() },
          { param: "logs", value: extra },
        ]
      : [
          { param: "template", value: "feature.yml" },
          { param: "title", value: titleFrom(note) },
          { param: "area", value: area },
          { param: "who-and-why", value: detail.trim() },
          // The feature form has no field for logs.
          { param: "what", value: extra ? `${words}\n\n${DIAGNOSTICS_TEXT.heading}\n\`\`\`text\n${extra}\n\`\`\`` : words },
        ];
  return {
    fields: fields
      .filter((field) => field.value !== "")
      // Half a surrogate pair would become another character in the link than in the preview.
      .map((field) => ({ ...field, value: field.value.replace(/\p{Surrogate}/gu, "\ufffd") })),
  };
}

export function buildLink(report: FeedbackReport): string {
  return `${ISSUES_URL}/new?${new URLSearchParams(report.fields.map((f) => [f.param, f.value]))}`;
}

export function linkFits(report: FeedbackReport): boolean {
  return buildLink(report).length <= MAX_LINK_LENGTH;
}

/** Fits the report in a link by cutting lines from the end of the diagnostics, never the person's words. */
export function fitReport(draft: FeedbackDraft): FittedReport {
  const whole = buildReport(draft);
  if (linkFits(whole)) return { report: whole, shortened: false, tooLong: false };

  const lines = draft.diagnostics.trim().split("\n");
  const withLines = (count: number) =>
    buildReport({
      ...draft,
      diagnostics: count === 0 ? "" : [...lines.slice(0, count), DIAGNOSTICS_TEXT.cut].join("\n"),
    });
  // The largest count that fits: a link only grows with each line.
  let low = 0;
  let high = lines.length - 1;
  while (low < high) {
    const middle = Math.ceil((low + high) / 2);
    if (linkFits(withLines(middle))) low = middle;
    else high = middle - 1;
  }
  const report = withLines(low);
  // Cutting diagnostics gains nothing when there is no link: the report is copied or saved whole instead.
  if (!linkFits(report)) return { report: whole, shortened: false, tooLong: true };
  return { report, shortened: true, tooLong: false };
}

/** A report as plain text, for pasting where a link does not fit. */
export function reportText(report: FeedbackReport, labels: Record<string, string>): string {
  return report.fields
    .filter((field) => field.param !== "template")
    .map((field) => `${labels[field.param] ?? field.param}\n${field.value}`)
    .join("\n\n");
}
