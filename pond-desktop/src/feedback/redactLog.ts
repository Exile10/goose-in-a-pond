// Turns a Pond's error line into something that can go in a public issue. It works from an
// allowlist: wording the Pond's own code writes stays, and everything else is hidden.

import type { LogEntry } from "../api/types";
import { COMPOUNDS, FIXED_PHRASES, KNOWN_FAULTS, LOG_TERMS, LOG_WORDS, OPENERS } from "./logVocabulary";

/** Stands where something was taken out. */
export const HIDDEN = "[hidden]";

/** Far longer than any fixed wording; bounds the work on a line that carries a payload. */
const MAX_INPUT = 2000;

/**
 * What follows one of these is what somebody said or wrote, so not even a known fault is read from it.
 * "request" is left out: "request failed: ..." is common, and only a named fault can follow it anyway.
 */
const CONTENT_LABELS: ReadonlySet<string> = new Set([
  "answer", "arg", "ask", "asked", "body", "command", "content", "heard", "input", "instruction", "line", "message",
  "name", "prompt", "query", "question", "raw", "reply", "response", "said", "speaker", "speech", "spoken", "text",
  "title", "transcript", "transcription", "user", "utterance",
]);

/** Whether any word is a content label: also a plural, or part of a name such as `userText` or `reply_text`. */
function namesContent(text: string): boolean {
  return text
    .replace(/(\p{Ll})(\p{Lu})|(\p{Lu})(?=\p{Lu}\p{Ll})/gu, "$1$3 $2")
    .toLowerCase()
    .split(/[^a-z]+/)
    .some((word) => [word, word.replace(/s$/, ""), word.replace(/es$/, ""), word.replace(/ies$/, "y")].some((w) => CONTENT_LABELS.has(w)));
}

const CLOSERS: Record<string, string> = {
  '"': '"', "`": "`", "'": "'", "\u201c": "\u201d", "\u2018": "\u2019", "\u00ab": "\u00bb", "\u201e": "\u201c",
};
const BRACKETS: Record<string, string> = { "{": "}", "[": "]", "<": ">" };
const isLetterOrDigit = (c: string | undefined) => c !== undefined && /[\p{L}\p{M}\p{N}]/u.test(c);

/**
 * Where the span opened at `start` ends: after the last `closer` in the text, or at its end when there is none.
 * The first one is not enough, because the value itself can hold one ("the kids' room lights", a brace in JSON).
 */
function spanEnd(text: string, start: number, closer: string, quoted: boolean): number {
  for (let i = text.length - 1; i > start; i--) {
    if (text[i] !== closer) continue;
    // An escaped quotation mark, or an apostrophe inside a word, does not close a quotation.
    if (!quoted || (text[i - 1] !== "\\" && !isLetterOrDigit(text[i + 1]))) return i + 1;
  }
  return text.length;
}

/** Quotations, JSON and bracketed values become one marker each. */
function hideSpans(text: string): string {
  let out = "";
  for (let i = 0; i < text.length; ) {
    const quoted = text[i] in CLOSERS && !isLetterOrDigit(text[i - 1]);
    if (quoted || text[i] in BRACKETS) {
      i = spanEnd(text, i, quoted ? CLOSERS[text[i]] : BRACKETS[text[i]], quoted);
      out += ` ${HIDDEN} `;
    } else {
      out += text[i++];
    }
  }
  return out;
}

function isFixedWord(token: string, opensSentence: boolean): boolean {
  const word = token.replace(/\u2019/g, "'");
  if (LOG_TERMS.has(word)) return true;
  if (COMPOUNDS.has(word) || LOG_WORDS.has(word)) return true;
  if (opensSentence && OPENERS.has(word)) return true;
  return LOG_WORDS.has(word.replace(/'s$/, ""));
}

interface Fixed {
  text: string;
  words: number;
  hidden: number;
}

/** A sentence with every token that is not fixed wording replaced. */
function keepFixedWords(sentence: string): Fixed {
  const tokens = sentence.split(/\s+/).filter(Boolean);
  const out: string[] = [];
  let words = 0;
  let hidden = 0;
  tokens.forEach((token, i) => {
    if (/^[-\u2013\u2014]$/.test(token)) {
      out.push(token);
      return;
    }
    const [, lead, core, trail] = /^([("]*)(.*?)([).,;:!?"\u2026]*)$/su.exec(token) as RegExpExecArray;
    words++;
    // "0712 345 678" is a phone number in pieces, so a number stands only when no other is beside it.
    const alone = !/\p{N}/u.test(tokens[i - 1] ?? "") && !/\p{N}/u.test(tokens[i + 1] ?? "");
    if (core !== "" && (isFixedWord(core, i === 0) || (/^\d{1,3}$/.test(core) && alone))) {
      out.push(token);
      return;
    }
    if (core !== HIDDEN) hidden++;
    const marker = lead + HIDDEN + trail;
    if (out.at(-1) !== HIDDEN || marker !== HIDDEN) out.push(marker);
  });
  return { text: out.join(" "), words, hidden };
}

/** The faults with fixed names in a piece of text that is otherwise not repeated. */
function knownFaults(text: string): string[] {
  const found = KNOWN_FAULTS.filter(([pattern]) => pattern.test(text)).map(([, name]) => name);
  const os = /\bos error (\d{1,3})\b/i.exec(text);
  const status = /\b(?:HTTP|status(?: code)?:?) ([1-5]\d\d)\b/i.exec(text);
  if (os) found.push(`os error ${os[1]}`);
  if (status) found.push(`status ${status[1]}`);
  return [...new Set(found)];
}

/** The message with its fixed wording kept and every variable part hidden. */
export function redactMessage(message: string): string {
  const [firstLine, ...rest] = message.slice(0, MAX_INPUT).trim().split(/\r?\n/);
  const pieces = hideSpans(firstLine).split(/(:(?=\s|$)|(?<=[A-Za-z_]):(?=\p{L})|\b[A-Za-z_][\w.]*\s*=)/u);
  const out: string[] = [];
  // Once a value begins, nothing after it is known to be the Pond's own wording.
  let inValue = false;
  let inContent = false;

  const add = (text: string) => {
    if (text === HIDDEN && out.at(-1)?.endsWith(HIDDEN)) return;
    out.push(text);
  };

  for (let i = 0; i < pieces.length; i += 2) {
    const piece = pieces[i].trim();
    const separator = pieces[i + 1] ?? "";
    if (piece !== "") {
      // The first sentence may name one thing it is about. After a colon comes a value, and ordinary
      // words there can be speech, so only a phrase the Pond is known to write stands.
      const fixed = i === 0 ? keepFixedWords(piece) : null;
      const mayStand = fixed
        ? fixed.hidden <= Math.max(1, fixed.words / 4)
        : !inValue && !inContent && FIXED_PHRASES.has(piece);
      const faults = inContent ? [] : knownFaults(piece);
      add(mayStand ? (fixed?.text ?? piece) : faults.join(", ") || HIDDEN);
    }
    if (separator.endsWith("=")) inValue = true;
    if (separator !== "" && namesContent(piece + separator)) inContent = true;
  }
  if (rest.length > 0 && !inContent) {
    const faults = knownFaults(rest.join(" "));
    if (faults.length > 0) add(faults.join(", "));
  }
  return out.join(": ") || HIDDEN;
}

/** The module an error came from. The Pond's code sets it, so only its shape is checked. */
function redactSource(source: string): string {
  return /^[A-Za-z][A-Za-z_]{0,40}\d{0,2}(?:::[A-Za-z_]{1,40}\d{0,2}){0,6}$/.test(source) ? source : HIDDEN;
}

/** The named fault in an entry's `error` field; its other fields are never read. */
function metadataFaults(metadata: string | undefined | null): string[] {
  if (!metadata) return [];
  try {
    const fields = JSON.parse(metadata) as Record<string, unknown> | null;
    const error = fields?.error;
    return typeof error === "string" ? knownFaults(error.slice(0, MAX_INPUT)) : [];
  } catch {
    // Not JSON, so nothing in it is known to be safe.
    return [];
  }
}

/** The newest errors, one line each, with repeats counted. `entries` are newest first, as `GET /logs` sends them. */
export function redactErrors(entries: readonly LogEntry[], limit: number): string[] {
  const counts = new Map<string, number>();
  for (const entry of entries) {
    if (entry.level.toUpperCase() !== "ERROR") continue;
    const message = redactMessage(entry.message);
    const faults = metadataFaults(entry.metadata).filter((fault) => !message.includes(fault));
    const line = `${redactSource(entry.source)}: ${[message, ...faults].join(": ")}`;
    counts.set(line, (counts.get(line) ?? 0) + 1);
  }
  return [...counts].slice(0, limit).map(([line, count]) => (count > 1 ? `${line} (${count} times)` : line));
}
