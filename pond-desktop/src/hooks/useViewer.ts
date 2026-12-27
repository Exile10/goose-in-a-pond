// Who the pond takes this browser for. It keeps what the household wrote from a visitor: a guest's
// device, or one linked to nobody in a home of several. Those values come blank and nothing in the
// answer says so, so a screen asks here before it draws a blank as the truth.

import { useEffect, useState } from "react";
import { api } from "../api/PondApiClient";
import { ApiError } from "../api/types";
import i18n from "../i18n";

export interface Viewer {
  /** Whether a blank may be something the pond kept back; so too while it could not say (`known`). */
  visitor: boolean;
  /** False when the pond could not say who this is. Asked again when the window gets focus. */
  known: boolean;
  /** The member this browser is linked to, if any. */
  memberId: string | null;
}

/** The pond's own screen is no paired device (404), and an older pond gives no role: neither is a visitor. */
const LIVES_HERE: Viewer = { visitor: false, known: true, memberId: null };
const UNKNOWN: Viewer = { visitor: true, known: false, memberId: null };

/** Asks the pond once. Never rejects: a failed read is `known: false`. */
export async function readViewer(): Promise<Viewer> {
  try {
    const self = await api.deviceSelf();
    return {
      visitor: self?.role === null || self?.role === "guest",
      known: true,
      memberId: self?.profile?.id ?? null,
    };
  } catch (e) {
    if (e instanceof ApiError && e.status === 404) return LIVES_HERE;
    console.warn("[viewer] could not read who this browser is", e);
    return UNKNOWN;
  }
}

/**
 * Null until the pond has answered, and asked again on window focus. `turn` rises each time the
 * answer changes: a screen keyed on it starts over, so neither what was read for one viewer nor a
 * draft of it is left for the next.
 */
export function useViewer(): { viewer: Viewer | null; turn: number } {
  const [answer, setAnswer] = useState<{ viewer: Viewer | null; turn: number }>({ viewer: null, turn: 0 });

  useEffect(() => {
    let latest = 0;
    async function ask() {
      const mine = ++latest;
      const next = await readViewer();
      if (mine !== latest) return;
      setAnswer(({ viewer: was, turn }) => {
        if (!was) return { viewer: next, turn };
        // A failed read takes nothing back that the pond has already said.
        const same = was.visitor === next.visitor && was.known === next.known && was.memberId === next.memberId;
        return same || !next.known ? { viewer: was, turn } : { viewer: next, turn: turn + 1 };
      });
    }
    void ask();
    window.addEventListener("focus", ask);
    return () => {
      latest += 1;
      window.removeEventListener("focus", ask);
    };
  }, []);

  return answer;
}

/** What to say of a blank, or of a list, that the pond may have kept something back from; null when it did not. */
export function keptLine(
  viewer: Viewer | null,
  what: "notShown" | "agentsNotShown" | "recipesNotShown" | "routinesNotShown" = "notShown",
): string | null {
  if (!viewer?.visitor) return null;
  return i18n.t(viewer.known ? `viewer.${what}` : "viewer.notSure");
}
