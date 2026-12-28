// The household's profile pictures. Each is fetched with the token, which an `<img>` cannot send,
// and kept by its version, so every place that draws a person shares one fetch.

import { useCallback, useEffect, useState } from "react";
import { api } from "../api/PondApiClient";
import type { HouseholdProfile } from "../api/types";
import { forThisViewer, useViewerTurn } from "../hooks/useViewer";

/** Object URLs by member and version. A home has a few people, so none is let go. */
const kept = new Map<string, Promise<string>>();

function pictureUrl(id: string, version: string): Promise<string> {
  const key = `${id}/${version}`;
  const known = kept.get(key);
  if (known) return known;
  // A partial api mock may lack the method; a sync throw reads as a failed fetch.
  const made = Promise.resolve()
    .then(() => api.getProfilePicture(id, version))
    .then((blob) => URL.createObjectURL(blob));
  kept.set(key, made);
  made.catch((e: unknown) => {
    // Forgotten, so the next screen to draw this person asks again.
    kept.delete(key);
    console.warn("[household] a profile picture did not load", e);
  });
  return made;
}

/** How long after a failed read the next one waits: doubling from the first to the last. */
const RETRY_FIRST_MS = 30_000;
const RETRY_LAST_MS = 10 * 60_000;

/** The picture's local address; null when there is none, or until it has loaded. */
export function useMemberPicture(id: string, version: string | null | undefined): string | null {
  const [drawn, setDrawn] = useState<{ key: string; url: string } | null>(null);
  const key = `${id}/${version}`;
  useEffect(() => {
    if (!version) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // A panel stays on Home for days, so a read that failed once is asked for again.
    const ask = (wait: number) =>
      pictureUrl(id, version).then(
        (url) => {
          if (alive) setDrawn({ key, url });
        },
        () => {
          if (alive) timer = setTimeout(() => void ask(Math.min(wait * 2, RETRY_LAST_MS)), wait);
        },
      );
    void ask(RETRY_FIRST_MS);
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [id, version, key]);
  return version && drawn?.key === key ? drawn.url : null;
}

/** A panel is left on Home for days, so a picture changed on a phone has to reach it. */
const MAIN_MEMBER_MS = 5 * 60_000;

/** The person this Pond belongs to: the one its settings name, or the only one. */
export function useMainMember(): { member: HouseholdProfile | null; reload: () => Promise<void> } {
  const [member, setMember] = useState<HouseholdProfile | null>(null);
  const turn = useViewerTurn();
  const reload = useCallback(async () => {
    try {
      const [settings, { profiles }] = await forThisViewer(Promise.all([api.getSettings(), api.listProfiles()]));
      const main = profiles.find((p) => p.id === settings.primary_profile_id);
      setMember(main ?? (profiles.length === 1 ? profiles[0] : null));
    } catch (e) {
      // The screen still has the person's letter, and the next read may answer.
      console.warn("[household] could not read who this Pond belongs to", e);
    }
  }, []);
  useEffect(() => {
    void reload();
    const timer = setInterval(() => void reload(), MAIN_MEMBER_MS);
    return () => clearInterval(timer);
  }, [reload, turn]);
  return { member, reload };
}
