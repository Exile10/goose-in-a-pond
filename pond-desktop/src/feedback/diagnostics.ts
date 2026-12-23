// The diagnostics a person may add to a report. Every value is checked against the shape it should
// have, so an address, a path or a name in the wrong place is hidden instead of sent.

import { version as APP_VERSION } from "../../package.json";
import { api } from "../api/PondApiClient";
import { ApiError } from "../api/types";
import { isDesktopShell } from "../shell";
import { DIAGNOSTICS_TEXT } from "./feedbackCopy";
import { HIDDEN, redactErrors } from "./redactLog";

const ERRORS_READ = 100;
const ERRORS_KEPT = 10;

export interface Diagnostics {
  text: string;
  /** Why the errors are missing, if they are. */
  errors: "included" | "refused" | "failed";
  /** The Pond's versions or model could not be read. */
  incomplete: boolean;
}

function shaped(value: string | null | undefined, shape: RegExp): string {
  if (!value) return DIAGNOSTICS_TEXT.unknown;
  return shape.test(value) ? value : HIDDEN;
}

const VERSION = /^\d{1,4}(\.\d{1,4}){1,2}([-+][0-9A-Za-z.+-]{1,40})?$/;
const PLATFORM = /^[A-Za-z][A-Za-z0-9_]{0,20}$/;

/** A model's own name, without the folder, owner or address it was loaded from. */
export function modelName(model: string | null | undefined): string {
  if (!model) return DIAGNOSTICS_TEXT.unknown;
  const last = model.split(/[\\/]/).at(-1) ?? "";
  const isAddress = model.includes("://") || /\d{1,3}(\.\d{1,3}){3}|\.(local|lan|home|internal)\b/i.test(last);
  const looksLikeKey = /[A-Za-z0-9]{24,}/.test(last);
  return !isAddress && !looksLikeKey && /^[A-Za-z0-9][A-Za-z0-9._:+-]{0,80}$/.test(last) ? last : HIDDEN;
}

/** The operating system family; the rest of the user agent is never used. */
function platformName(userAgent: string): string {
  const families: ReadonlyArray<readonly [RegExp, string]> = [
    [/Android/, "Android"],
    [/iPhone|iPad/, "iOS"],
    [/Macintosh/, "macOS"],
    [/Windows/, "Windows"],
    [/Linux/, "Linux"],
  ];
  return families.find(([pattern]) => pattern.test(userAgent))?.[1] ?? DIAGNOSTICS_TEXT.unknown;
}

export async function collectDiagnostics(): Promise<Diagnostics> {
  const [info, roles, logs] = await Promise.allSettled([
    api.getSystemInfo(),
    api.getActiveRoles(),
    api.listLogs({ limit: ERRORS_READ, level: "ERROR" }),
  ]);
  const pond = info.status === "fulfilled" ? info.value : null;
  const chat = roles.status === "fulfilled" ? roles.value.chat : null;

  const lines: string[] = [
    DIAGNOSTICS_TEXT.dashboard(
      APP_VERSION,
      isDesktopShell() ? DIAGNOSTICS_TEXT.desktopApp : DIAGNOSTICS_TEXT.browser,
      platformName(navigator.userAgent),
    ),
    DIAGNOSTICS_TEXT.pond(
      shaped(pond?.version, VERSION),
      `${shaped(pond?.platform, PLATFORM)} ${shaped(pond?.arch, PLATFORM)}`,
    ),
    DIAGNOSTICS_TEXT.model(modelName(chat?.model)),
  ];

  let errors: Diagnostics["errors"] = "included";
  if (logs.status === "fulfilled" && Array.isArray(logs.value)) {
    const found = redactErrors(logs.value, ERRORS_KEPT);
    if (found.length === 0) lines.push(DIAGNOSTICS_TEXT.noErrors);
    else lines.push(DIAGNOSTICS_TEXT.errors, ...found.map((line) => `- ${line}`));
  } else {
    const status = logs.status === "rejected" && logs.reason instanceof ApiError ? logs.reason.status : null;
    errors = status === 401 || status === 403 ? "refused" : "failed";
    lines.push(errors === "refused" ? DIAGNOSTICS_TEXT.errorsRefused : DIAGNOSTICS_TEXT.errorsFailed);
    console.warn(`[Feedback] recent errors left out: ${errors}, status ${status ?? "none"}`);
  }

  // A signed-out caller gets an answer without a version, so a fulfilled call is not enough.
  const incomplete = !pond?.version || roles.status === "rejected";
  console.info(`[Feedback] diagnostics collected: errors ${errors}, details ${incomplete ? "incomplete" : "complete"}`);
  return { text: lines.join("\n"), errors, incomplete };
}
