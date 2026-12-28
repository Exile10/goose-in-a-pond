// The home's cameras as the pond has them now, read again while a screen shows them, so one plugged
// in or pulled out shows within seconds.

import { useEffect, useState } from "react";
import { api } from "../api/PondApiClient";
import { ApiError, type CameraStatus } from "../api/types";
import i18n from "../i18n";
import { useViewer } from "./useViewer";

const POLL_MS = 3_000;

export interface Cameras {
  /** The last the pond said, null before it has. Kept through a failed read, which `problem` tells. */
  cameras: CameraStatus[] | null;
  /** Cameras are switched off, so the pond looks for no new one. */
  off: boolean;
  problem: "guest" | "unreachable" | null;
}

const NOT_READ: Cameras = { cameras: null, off: false, problem: null };
const GUEST: Cameras = { ...NOT_READ, problem: "guest" };

export function useCameras(): Cameras {
  const { viewer, turn } = useViewer();
  const guest = !!viewer?.known && viewer.visitor;
  const [read, setRead] = useState<Cameras>(NOT_READ);

  useEffect(() => {
    // What the last viewer was shown is not the next one's.
    setRead(NOT_READ);
    if (guest) return;
    let stopped = false;
    let failing = false;
    let timer: ReturnType<typeof setTimeout> | undefined;

    async function look() {
      if (document.visibilityState !== "hidden") {
        try {
          const status = await api.getCamerasStatus();
          if (stopped) return;
          failing = false;
          setRead({
            cameras: status.cameras,
            off: !status.cameras_enabled || !status.vision_enabled,
            problem: null,
          });
        } catch (e) {
          if (stopped) return;
          if (!failing) console.warn("[cameras] could not read the cameras", e);
          failing = true;
          const refused = e instanceof ApiError && e.status === 403;
          setRead((last) => (refused ? GUEST : { ...last, problem: "unreachable" }));
        }
      }
      timer = setTimeout(() => void look(), POLL_MS);
    }

    void look();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [guest, turn]);

  return guest ? GUEST : read;
}

/** What to say in place of the list; null when there are cameras to list. */
export function camerasLine({ cameras, off, problem }: Cameras): string | null {
  if (problem) return i18n.t(`cameras.${problem}`);
  if (!cameras) return i18n.t("cameras.loading");
  if (cameras.length === 0) return i18n.t(off ? "cameras.noneOff" : "cameras.none");
  return null;
}

/** A camera's state in words, also one a newer pond has and this app does not know. */
export function cameraState(camera: CameraStatus): string {
  return i18n.t([`cameras.state.${camera.state}`, "cameras.state.unknown"]);
}
