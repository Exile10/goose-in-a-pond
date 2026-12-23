// Every word the Send feedback screen shows, and the fixed lines a report carries.

import type { FeedbackKind } from "./report";

export const FEEDBACK_COPY = {
  title: "Send feedback",
  subtitle: "Report a problem or suggest an idea.",
  accountRow: "Help & feedback",

  kindTitle: "What kind of feedback is it?",
  kinds: { problem: "A problem", idea: "An idea" } satisfies Record<FeedbackKind, string>,
  area: "What is it about?",

  note: { problem: "What happened, and what you expected", idea: "What should happen" } satisfies Record<FeedbackKind, string>,
  detail: { problem: "Steps to reproduce", idea: "Who needs it, and why" } satisfies Record<FeedbackKind, string>,
  detailHint: "Optional here, but GitHub asks for it before you can submit.",

  diagnosticsTitle: "Diagnostics",
  diagnosticsLabel: "Add diagnostics",
  diagnosticsSub: "App and Pond versions, platform, model and recent errors. Off unless you turn it on.",
  collecting: "Collecting diagnostics...",
  diagnosticsEdit: "Diagnostics, which you can change or delete",
  diagnosticsNote:
    "Names, addresses, quoted text and other details in the errors are replaced with [hidden]. Read it through before you send it.",
  errorsRefused: "Recent errors were left out: only the Pond's owner can read them.",
  errorsFailed: "Recent errors were left out: they could not be read from the Pond.",
  detailsFailed: "Some details could not be read from the Pond, so they say unknown.",

  diagnosticsFailed: "Diagnostics could not be collected. You can still send your note without them.",

  previewTitle: "Everything that will be sent",
  previewEmpty: "Write your note above to see the report.",
  fields: {
    template: "Form",
    title: "Title",
    area: "Area",
    "what-happened": "What happened, and what you expected",
    steps: "Steps to reproduce",
    logs: "Logs",
    "who-and-why": "Who needs it, and why",
    what: "What should happen",
  } as Record<string, string>,

  publicNotice:
    "Your report becomes a public issue on GitHub that anyone can read. It opens in your browser and needs a GitHub account. Opening it gives GitHub this text to fill in the form, and nothing is posted until you submit it there.",
  offline: "This device looks offline. Save the report and open it when you are back online.",
  shortened:
    "The diagnostics were cut to fit in a link. Your own words are all there. A saved report keeps only what is shown here, so copy the full text first if you want the rest.",
  tooLong:
    "Your words are too long to fit in a link. Shorten them, or copy the full text and paste it into a new issue on GitHub.",

  open: "Open on GitHub",
  save: "Save for later",
  copyFull: "Copy the full text",
  copyLink: "Copy the link",
  copyText: "Copy the text",

  savedTitle: "Saved reports",
  savedNote:
    "Kept in this browser or app on this device. The app cannot tell whether you submitted a report, so each one stays until you say it was sent or delete it.",
  savedUnreadable:
    "The saved reports could not be read on this device. They are not erased: saving a new report sets them aside.",
  savedOn: (when: string) => `Saved ${when}`,
  openedOn: (when: string) => `Opened on GitHub ${when}`,
  show: "Show",
  hide: "Hide",
  sent: "I sent it",
  delete: "Delete",
  deleteConfirm: "Delete this report? It cannot be brought back.",

  opened:
    "Your browser was asked to open the report. It is kept below until you say it was sent. If no page opened, allow pop-ups or copy the link. If GitHub asks you to sign in and the form comes back empty, open the report again.",
  openedNotMarked:
    "Your browser was asked to open the report, but this device could not note that, so the list below does not show it as opened. Take care not to submit it twice.",
  openedNotSaved:
    "Your browser was asked to open the report, but it could not be saved on this device. Keep this page open until you have submitted it.",
  openFailed: "GitHub could not be opened. The report is kept below; try again, or copy the link.",
  openFailedNotSaved: "GitHub could not be opened, and the report could not be saved on this device. Your words are still above.",
  draftNotKept: "This browser cannot keep what you write here. Save or send the report before you leave this screen.",
  saved: "Report saved below.",
  saveFailed: "The report could not be saved on this device. Your words are still above.",
  updateFailed: "The saved reports could not be changed on this device.",
  markedSent: "Thank you. The report was removed from this device.",
  deleted: "Report deleted.",
  copied: "Copied.",
  copyFailed: "Could not copy. Select the text and copy it by hand.",
  pageFailed: "The page could not be opened in your browser.",

  existing: "See reported issues",
  existingSub: "Opens the project's page on GitHub.",
  security: "Report a security problem",
  securitySub: "Goes to the maintainers privately, not in a public issue.",
} as const;

/** The lines a report's diagnostics are made of. They are read by maintainers, so they stay in English. */
export const DIAGNOSTICS_TEXT = {
  heading: "Diagnostics",
  unknown: "unknown",
  desktopApp: "desktop app",
  browser: "browser",
  dashboard: (version: string, shell: string, platform: string) => `Dashboard: ${version} (${shell}, ${platform})`,
  pond: (version: string, platform: string) => `Pond: ${version} (${platform})`,
  model: (model: string) => `Model: ${model}`,
  errors: "Recent errors, newest first:",
  noErrors: "Recent errors: none",
  errorsRefused: "Recent errors: left out, the Pond did not allow it",
  errorsFailed: "Recent errors: left out, they could not be read",
  cut: "[cut to fit in a link]",
} as const;
