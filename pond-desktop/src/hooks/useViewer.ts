// Who the pond takes this browser for. It keeps what the household wrote from a visitor: a guest's
// device, or one linked to nobody in a home of several. Those values come blank and nothing in the
// answer says so, so a screen asks here before it draws a blank as the truth.

import { useEffect, useSyncExternalStore } from "react";
import { api } from "../api/PondApiClient";
import { ApiError } from "../api/types";
import i18n from "../i18n";

export interface Viewer {
  /** Whether a blank may be something the pond kept back; so too while it could not say (`known`). */
  visitor: boolean;
  /** False when the pond could not say who this is. Asked again soon, and on focus. */
  known: boolean;
  /** The member this browser is linked to, if any. */
  memberId: string | null;
}

/** The pond's own screen is no paired device (404), and an older pond gives no role: neither is a visitor. */
const LIVES_HERE: Viewer = { visitor: false, known: true, memberId: null };
const UNKNOWN: Viewer = { visitor: true, known: false, memberId: null };

/** What the pond last said, for every screen, so a screen opened later starts from it. */
let seen: { viewer: Viewer | null; turn: number } = { viewer: null, turn: 0 };
/** How often what was open turned out to be the previous viewer's own. */
let restarts = 0;
const listeners = new Set<() => void>();
/** Reads are numbered as they are asked: one that answers after a later read says nothing. */
let asked = 0;
let heard = 0;

function listen(hear: () => void): () => void {
  listeners.add(hear);
  return () => void listeners.delete(hear);
}

function sameViewer(a: Viewer | null, b: Viewer | null): boolean {
  return a?.visitor === b?.visitor && a?.known === b?.known && a?.memberId === b?.memberId;
}

/** Whether this browser became someone else's. Learning who it is after a failed read is no such change. */
export function isAnotherViewer(was: Viewer | null, now: Viewer | null): boolean {
  return !!was?.known && !!now?.known && !sameViewer(was, now);
}

/** `unheard`: an earlier read has not been answered, so the viewer may have changed since it was asked. */
function show(viewer: Viewer, unheard = false): void {
  if (sameViewer(seen.viewer, viewer)) return;
  const was = seen.viewer;
  const another = isAnotherViewer(was, viewer);
  if (was && another && leavesTheirsBehind(was, viewer)) restarts += 1;
  // Blanks read before the pond could say may have been held back from a visitor.
  const learned = (was ? !was.known : unheard) && viewer.known && !viewer.visitor;
  seen = { viewer, turn: another || learned ? seen.turn + 1 : seen.turn };
  listeners.forEach((hear) => hear());
}

/** One read, which every screen hears. False when the pond could not say. */
async function askPond(): Promise<boolean> {
  const mine = ++asked;
  let viewer = LIVES_HERE;
  try {
    const self = await api.deviceSelf();
    viewer = {
      visitor: self?.role === null || self?.role === "guest",
      known: true,
      memberId: self?.profile?.id ?? null,
    };
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 404)) {
      console.warn("[viewer] could not read who this browser is", e);
      // A failed read takes nothing back that the pond has already said.
      if (!seen.viewer) show(UNKNOWN);
      return false;
    }
  }
  if (mine > heard) {
    const unheard = mine > heard + 1;
    heard = mine;
    show(viewer, unheard);
  }
  return true;
}

/** Asks the pond once. Never rejects: a failed read is asked again soon. */
export async function readViewer(): Promise<void> {
  if (!(await askPond()) && !asking) void askForAll(ASK_AGAIN_MS);
}

/** Who the pond last said this is; null before it has answered at all. */
export function currentViewer(): Viewer | null {
  return seen.viewer;
}

/** `useViewer`'s `turn`, for work that outlives the screen that began it. */
export function viewerTurn(): number {
  return seen.turn;
}

/** Rises only with a `turn` that leaves behind what the next viewer may not have (`leavesTheirsBehind`). */
export function viewerRestarts(): number {
  return restarts;
}

/** Pauses before a failed read is tried again; then it waits for the next minute's. */
const ASK_AGAIN_MS = [2_000, 5_000, 15_000];
/** A link accepted on a phone, or a role changed there, brings a wall panel no focus. */
const REPEAT_MS = 60_000;

/**
 * What `read` answers. While it fails it is asked again after the same pauses, then each minute,
 * until `stopped`; from then on there is no answer, and this is null.
 */
export async function untilRead<T>(read: () => Promise<T>, stopped: () => boolean): Promise<T | null> {
  for (let failures = 0; !stopped(); failures += 1) {
    try {
      const answer = await read();
      return stopped() ? null : answer;
    } catch (e) {
      console.warn("[viewer] a read failed and will be asked again", e);
    }
    await new Promise((resolve) => setTimeout(resolve, ASK_AGAIN_MS[failures] ?? REPEAT_MS));
  }
  return null;
}

/**
 * `read`, but never settling once this browser is someone else's: what the last viewer was sent
 * must not land on what `turn` had read for the next.
 */
export function forThisViewer<T>(read: Promise<T>): Promise<T> {
  const { turn } = seen;
  return new Promise((resolve, reject) => {
    read.then(
      (answer) => { if (seen.turn === turn) resolve(answer); },
      (e) => { if (seen.turn === turn) reject(e); },
    );
  });
}

/** How many are following; nothing is asked again for nobody. */
let following = 0;
let stopWatching = () => {};
/** Which round of reads is the newest: an older one asks nothing more. */
let round = 0;
let asking = false;

/** One read for every follower, after each pause in turn until the pond answers. */
async function askForAll(pauses: readonly number[]): Promise<void> {
  if (following === 0) return;
  const mine = ++round;
  asking = true;
  for (const pause of pauses) {
    if (pause > 0) await new Promise((resolve) => setTimeout(resolve, pause));
    if (mine !== round) return;
    const answered = await askPond();
    if (mine !== round) return;
    if (answered) break;
  }
  asking = false;
}

/** Has everything read for one viewer check who this is now, after a change that brings no window focus. */
export function viewerMayHaveChanged(): void {
  void askForAll([0, ...ASK_AGAIN_MS]);
}

function watch(): () => void {
  const timer = setInterval(() => {
    if (document.visibilityState === "visible") viewerMayHaveChanged();
  }, REPEAT_MS);
  window.addEventListener("focus", viewerMayHaveChanged);
  return () => {
    clearInterval(timer);
    window.removeEventListener("focus", viewerMayHaveChanged);
    round += 1;
    asking = false;
  };
}

/** Asks again on focus and every minute the page is visible, until the last follower stops. */
function keepAsking(): () => void {
  if (following === 0) stopWatching = watch();
  following += 1;
  return () => {
    following -= 1;
    if (following === 0) stopWatching();
  };
}

/** Calls `hear` when the pond says something else of who this is than before. Returns how to stop. */
export function followViewer(hear: () => void): () => void {
  const stopListening = listen(hear);
  const stopAsking = keepAsking();
  return () => {
    stopListening();
    stopAsking();
  };
}

/**
 * The last the pond said, null until it has answered, and asked again when that may have changed.
 * `turn` rises when one known viewer replaces another, and when one who lives here is first known
 * after a read that failed or went unanswered: what was read before is then read again. Nothing is
 * asked until `ready`.
 */
export function useViewer(ready = true): { viewer: Viewer | null; turn: number } {
  useEffect(() => {
    if (!ready) return;
    const stop = keepAsking();
    void readViewer();
    return stop;
  }, [ready]);
  return useSyncExternalStore(listen, () => seen);
}

/** `turn` alone. It asks nothing: the app's own `useViewer` does. */
export function useViewerTurn(): number {
  return useSyncExternalStore(listen, viewerTurn);
}

/** For a shell to key its pages on: a visitor who becomes a member keeps what they had open. */
export function useViewerRestarts(): number {
  return useSyncExternalStore(listen, viewerRestarts);
}

/** Module state outlives a test's cleanup, and so may a read still under way. */
export function __resetViewerForTests(): void {
  seen = { viewer: null, turn: 0 };
  restarts = 0;
  heard = asked;
}

/** Whether what is open here was `was`'s own, and `now` is someone who may not read it. */
export function leavesTheirsBehind(was: Viewer, now: Viewer): boolean {
  return (now.visitor && !was.visitor) || (was.memberId !== null && was.memberId !== now.memberId);
}

/** What to say of a blank, or of a list, that the pond may have kept something back from; null when it did not. */
export function keptLine(
  viewer: Viewer | null,
  what:
    | "notShown"
    | "nameNotShown"
    | "agentsNotShown"
    | "recipesNotShown"
    | "routinesNotShown"
    | "noticesNotShown" = "notShown",
): string | null {
  if (!viewer?.visitor) return null;
  return i18n.t(viewer.known ? `viewer.${what}` : "viewer.notSure");
}
