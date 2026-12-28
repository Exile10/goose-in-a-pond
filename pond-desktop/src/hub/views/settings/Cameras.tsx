import { useTranslation } from "react-i18next";
import { Video } from "lucide-react";
import type { CameraStatus } from "../../../api/types";
import { EmptyState } from "../../../components/shared";
import { cameraState, camerasLine, useCameras } from "../../../hooks/useCameras";
import { timeSince } from "../../../sections/timeSince";
import { DetailShell } from "./DetailShell";
import { Card, Row } from "./controls";

interface CamerasDetailProps {
  go: (route: string) => void;
}

export function CamerasDetail({ go }: CamerasDetailProps) {
  const { t } = useTranslation();
  const read = useCameras();
  const line = camerasLine(read);
  const cameras = line === null ? (read.cameras ?? []) : [];

  function describe(camera: CameraStatus): string {
    const parts = [cameraState(camera)];
    if (camera.main) parts.unshift(t("cameras.main"));
    if (camera.state !== "running") {
      parts.push(
        camera.last_frame_at
          ? t("cameras.lastPicture", { when: timeSince(camera.last_frame_at) })
          : t("cameras.noPicture"),
      );
      if (camera.last_error) parts.push(camera.last_error);
    }
    return parts.join(" · ");
  }

  return (
    <DetailShell
      title="Cameras"
      subtitle={
        line === null
          ? t("cameras.connected", { count: cameras.filter((c) => c.connected).length })
          : t("cameras.listLine")
      }
      accent="#0EA5E9"
      onBack={() => go("settings")}
    >
      <Card>
        {line !== null ? (
          <div role="status">
            <EmptyState icon={<Video size={28} aria-hidden="true" />}>{line}</EmptyState>
          </div>
        ) : (
          <div className="devlist">
            {cameras.map((camera) => (
              <Row
                key={camera.id}
                label={camera.id}
                sub={describe(camera)}
                control={
                  camera.connected && (
                    <button
                      className="mrow__btn"
                      type="button"
                      aria-label={t("cameras.viewNamed", { name: camera.id })}
                      onClick={() => window.dispatchEvent(new CustomEvent("hub:camera", { detail: camera.id }))}
                    >
                      {t("cameras.view")}
                    </button>
                  )
                }
              />
            ))}
          </div>
        )}
      </Card>
    </DetailShell>
  );
}
