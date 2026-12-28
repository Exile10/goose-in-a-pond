import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { api } from "../../api/PondApiClient";
import type { CameraStatus } from "../../api/types";
import { cameraState } from "../../hooks/useCameras";

const RETRY_MS = 3_000;

/**
 * One camera's moving picture, or its state when it gives none. Each holds a connection open and a
 * browser allows few to one address, so show one at a time.
 */
export function CameraFeed({ cam }: { cam: CameraStatus }) {
  const { t } = useTranslation();
  const picture = useRef<HTMLImageElement>(null);
  const [attempt, setAttempt] = useState(0);
  const [failed, setFailed] = useState(false);
  const running = cam.state === "running";

  // The address is set here and not in the markup: a removed <img> can keep its stream open until
  // its address is taken away.
  useEffect(() => {
    const img = picture.current;
    if (!running || !img) return;
    let stopped = false;
    void api.cameraStreamUrl(cam.id).then((url) => {
      if (!stopped) img.src = url;
    });
    return () => {
      stopped = true;
      img.removeAttribute("src");
    };
  }, [running, cam.id, cam.restarts, attempt]);

  useEffect(() => {
    if (!failed) return;
    const timer = setTimeout(() => {
      setFailed(false);
      setAttempt((n) => n + 1);
    }, RETRY_MS);
    return () => clearTimeout(timer);
  }, [failed]);

  return (
    <div className="cam">
      {running && (
        <img
          ref={picture}
          className="cam__img"
          alt={t("cameras.picture", { name: cam.id })}
          hidden={failed}
          onError={() => setFailed(true)}
        />
      )}
      {running && !failed ? (
        <span className="cam__live">
          <span className="cam__live-dot" />
          {cameraState(cam)}
        </span>
      ) : (
        <p className="cam__note" role="status">
          {running ? t("cameras.pictureFailed") : cameraState(cam)}
        </p>
      )}
    </div>
  );
}
