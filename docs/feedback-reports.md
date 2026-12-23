# What a feedback report contains

**Settings > This app > Send feedback** in the dashboard turns a note into a GitHub issue. There is no server of
ours in between: the app makes a link to this repository's bug or feature form with the fields filled
in, and the person submits it on GitHub, in their browser, from their own account. The issue is public.
Nothing leaves the device until the person presses **Open on GitHub**, and nothing is posted until they
submit the form there.

## The fields

| Kind | Form | Filled in |
|---|---|---|
| A problem | `bug.yml` | title, area, what happened, steps, and the diagnostics under Logs |
| An idea | `feature.yml` | title, area, who needs it, what should happen, with the diagnostics below it |

The title is the note's first line. The screen shows every field before the button, and the preview and
the link are made from the same value (`FeedbackReport.fields`), so they cannot differ.

## Diagnostics

Off by default. When switched on, the text appears in full and can be changed or deleted. It holds:

- the dashboard's version, whether it is the desktop app or a browser, and the operating system family;
- the Pond's version and platform, from `GET /api/v1/system/info`;
- the conversation model's name, without the folder, owner or address it was loaded from;
- up to ten recent errors, from `GET /api/v1/logs`. If the Pond refuses or fails to give them, they are
  left out and the report says so.

### How errors are cleaned

The rule is an allowlist (`pond-desktop/src/feedback/redactLog.ts`). An error keeps its source module, the
words in `logVocabulary.ts` that the Pond's own messages are written with, product names, lone numbers of
up to three digits, and faults with fixed names such as "connection refused". Everything else becomes
`[hidden]`: quoted text, `key=value` values, JSON, names in any script, speech, ids, tokens, codes, phone
numbers, coordinates, addresses, hosts, paths and URLs. From an entry's metadata only a named fault in its
`error` field is used.

What follows a colon is a value, so ordinary words are not enough there: only a named fault stays, or one of
the phrases the Pond's own errors are known to say after a colon (`FIXED_PHRASES`). After a label such as
"transcript" or "command", in any form, not even a fault is kept. Quoted text is hidden up to the last
matching quotation mark in the line, since a name inside it can hold one. Joined words such as
`camera-room` are hidden unless they are in `COMPOUNDS`, because a device or a host can be named that way.

Two limits to know. A new error message that uses a word, a joined word or a phrase after a colon that is
missing from the lists shows `[hidden]` there until it is added; a word that is also a person's name must
never be added. And ordinary words from the vocabulary can survive in the first part of an error, before any
colon, if it repeats what somebody said without quoting it, which is why the person reads the text before it
goes.

The person's own note is never changed, so anything private they type is in the report.

## Length

GitHub refuses links a little over 8,000 characters, and a letter outside the Latin alphabet can take nine.
When a report is too long, lines are cut from the end of the diagnostics and the screen says so. The
person's words are never cut: if they do not fit alone, the link is not offered and the full text can be
copied instead. The diagnostics are then left whole, on the screen and in a saved copy. A report whose
diagnostics were cut is saved as shown, cut.

## Drafts

What is being written, with any diagnostics on the screen, stays in the tab's session storage until it is
saved or cleared. Leaving the screen or signing in again does not lose it; closing the tab does.

## Saved reports

**Save for later** keeps a report in the browser's or the app's local storage on that device, for example
when there is no connection. Opening a report also saves it first, because the app cannot tell whether it
was submitted: it stays in the list until the person says it was sent or deletes it. A saved report holds
only the fields the preview showed. Anyone who can use that browser can read it.

If the stored list, or an entry in it, has a shape this version cannot read, it is moved to its own
`giap_feedback_reports_unreadable_...` key before anything is written, so it is not erased.
