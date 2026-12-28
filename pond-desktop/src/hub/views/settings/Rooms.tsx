import { useState, useEffect, useCallback, useRef } from "react";
import { Plus, RefreshCw } from "lucide-react";
import { Switch } from "../../../components/Switch";
import { HubIco } from "../../primitives/HubIco";
import { HP_PATHS } from "../../primitives/icons";
import { DetailShell } from "./DetailShell";
import { Card, Row } from "./controls";
import { api } from "../../../api/PondApiClient";
import type { Device, Room } from "../../../api/types";
import { openStateLabel } from "../../../sections/clientPresence";
import { lastHeard } from "../../../sections/timeSince";
import i18n from "../../../i18n";

// ─── Room → icon key mapping ───────────────────────────────────
function roomIconKey(name: string): keyof typeof HP_PATHS | null {
  const n = name.toLowerCase();
  if (n.includes("living"))  return "sofa";
  if (n.includes("kitchen")) return "utensils";
  if (n.includes("bed"))     return "bed";
  if (n.includes("office"))  return "list";
  if (n.includes("outdoor") || n.includes("garden") || n.includes("yard")) return "tree";
  if (n.includes("bath"))    return "droplet";
  if (n.includes("hall"))    return "home";
  if (n.includes("garage"))  return "plug";
  return "home";
}

// ─── Group devices by room ─────────────────────────────────────
interface RoomGroup {
  key: string;
  name: string;
  devices: Device[];
}

// A device carries only its room's id, which is never shown: the card is labelled by name.
function groupByRoom(devices: Device[], rooms: Room[]): RoomGroup[] {
  const nameById = new Map(rooms.map((r) => [r.id, r.name] as const));
  const groups = new Map<string, RoomGroup>();
  for (const d of devices) {
    const name = d.room_id ? nameById.get(d.room_id) : undefined;
    const key = d.room_id && name ? d.room_id : "unassigned";
    const group = groups.get(key) ?? { key, name: name ?? "Unassigned", devices: [] };
    group.devices.push(d);
    groups.set(key, group);
  }
  return Array.from(groups.values()).sort((a, b) => a.name.localeCompare(b.name));
}

// ─── Device sub-label ─────────────────────────────────────────
function deviceSubLabel(d: Device): string {
  const type = d.device_type ?? "device";
  const open = openStateLabel(d);
  if (!d.is_online) {
    return [type, open ?? "offline", lastHeard(d)?.words].filter(Boolean).join(" · ");
  }
  if (open !== null) return `${type} · ${open}`;
  if (d.last_seen) {
    const diff = Date.now() - new Date(d.last_seen).getTime();
    const mins = Math.floor(diff / 60_000);
    if (mins < 1) return `${type} · online`;
    if (mins < 60) return `${type} · ${mins}m ago`;
    const hrs = Math.floor(mins / 60);
    return `${type} · ${hrs}h ago`;
  }
  return `${type} · online`;
}

// ─── Skeleton room card ────────────────────────────────────────
function SkeletonRoom() {
  return (
    <div className="setcard" style={{ opacity: 0.5 }}>
      <div className="setcard__head">
        <span style={{ display: "flex", alignItems: "center", gap: 8 }}>
          <span style={{ width: 16, height: 16, background: "#e2e8f0", borderRadius: 4, display: "inline-block" }} />
          <span style={{ display: "inline-block", height: 12, width: 100, background: "#e2e8f0", borderRadius: 4 }} />
          <span style={{ display: "inline-block", height: 10, width: 50, background: "#f1f5f9", borderRadius: 4 }} />
        </span>
        <span style={{ display: "inline-block", height: 22, width: 60, background: "#f1f5f9", borderRadius: 6 }} />
      </div>
      {[0, 1].map((i) => (
        <div key={i} className="srow" style={{ gap: 8 }}>
          <span className="srow__text">
            <span style={{ display: "block", height: 11, width: 120, background: "#e2e8f0", borderRadius: 4, marginBottom: 4 }} />
            <span style={{ display: "block", height: 9, width: 80, background: "#f1f5f9", borderRadius: 4 }} />
          </span>
          <span style={{ width: 36, height: 20, background: "#f1f5f9", borderRadius: 10, display: "inline-block" }} />
        </div>
      ))}
    </div>
  );
}

// ─── Per-device toggle — controlled + optimistic ─────────────
interface DeviceToggleProps {
  device: Device;
  onFlash: (text: string, ok: boolean) => void;
}

function DeviceToggle({ device, onFlash }: DeviceToggleProps) {
  const [on, setOn] = useState(device.is_online);
  const [busy, setBusy] = useState(false);

  async function handleChange() {
    const next = !on;
    setOn(next);   // optimistic
    setBusy(true);
    try {
      await api.invokeTool({
        server: "giap-device-control",
        tool: "set_device_state",
        args: { device_id: device.id, power: next },
      });
      onFlash(`${device.name} turned ${next ? "on" : "off"}.`, true);
    } catch (e) {
      setOn(!next);  // revert on failure
      onFlash(`Failed to update ${device.name}: ${String(e)}`, false);
    } finally {
      setBusy(false);
    }
  }

  return (
    <Switch
      checked={on}
      onChange={() => void handleChange()}
      disabled={busy}
      aria-busy={busy || undefined}
      label={`${on ? "Turn off" : "Turn on"} ${device.name}`}
    />
  );
}

// ─── Component ───────────────────────────────────────────────
interface RoomsDetailProps {
  go: (route: string) => void;
}

export function RoomsDetail({ go }: RoomsDetailProps) {
  /** Null until the pond has answered once: a list never read is not an empty one. */
  const [devices, setDevices] = useState<Device[] | null>(null);
  const [rooms, setRooms] = useState<Room[]>([]);
  const [loading, setLoading] = useState(true);
  const [failed, setFailed] = useState(false);
  const [flash, setFlash] = useState<{ text: string; ok: boolean } | null>(null);
  const flashTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  function showFlash(text: string, ok = true) {
    if (flashTimer.current) clearTimeout(flashTimer.current);
    setFlash({ text, ok });
    flashTimer.current = setTimeout(() => setFlash(null), 3_000);
  }

  const loadData = useCallback(async () => {
    setLoading(true);
    setFailed(false);
    try {
      const [fetched, named] = await Promise.all([
        api.listDevices(),
        api.listRooms().catch(() => [] as Room[]),
      ]);
      setDevices(fetched);
      setRooms(named);
    } catch (e) {
      console.warn("[RoomsDetail] could not read the devices:", e);
      setFailed(true);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    loadData();
    return () => {
      if (flashTimer.current) clearTimeout(flashTimer.current);
    };
  }, [loadData]);

  // ── Derived ──────────────────────────────────────────────────
  const groups = groupByRoom(devices ?? [], rooms);
  const totalCount = devices?.length ?? 0;
  const roomCount = groups.length;

  return (
    <DetailShell
      title="Rooms & Devices"
      subtitle={
        loading
          ? "Loading devices..."
          : devices === null
          ? i18n.t("unread.devicesLine")
          : `${roomCount} room${roomCount !== 1 ? "s" : ""} · ${totalCount} device${totalCount !== 1 ? "s" : ""} connected.`
      }
      accent="#7C3AED"
      onBack={() => go("settings")}
      headRight={
        <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
          <button
            className="mrow__btn"
            type="button"
            onClick={loadData}
            aria-label="Refresh devices"
            style={{ minWidth: 32, display: "flex", alignItems: "center", justifyContent: "center" }}
          >
            <RefreshCw size={13} strokeWidth={2} style={{ opacity: loading ? 0.4 : 1 }} />
          </button>
          {/* TODO Phase 8 wave 5: open add-device wizard — api.registerDevice(...) */}
          <button
            className="primary-btn"
            type="button"
            onClick={() => { /* TODO: open add-device wizard */ }}
          >
            <Plus size={15} color="#fff" strokeWidth={2.2} /> Add device
          </button>
        </div>
      }
    >
      {/* Flash feedback */}
      {flash && (
        <div
          style={{
            padding: "8px 12px",
            borderRadius: 6,
            fontSize: 13,
            background: flash.ok ? "#f0fdf4" : "#fef2f2",
            color: flash.ok ? "#16a34a" : "#dc2626",
            border: `1px solid ${flash.ok ? "#bbf7d0" : "#fecaca"}`,
          }}
          role="status"
          aria-live="polite"
        >
          {flash.text}
        </div>
      )}

      {/* The devices could not be read */}
      {failed && (
        <div
          role="alert"
          style={{
            padding: "8px 12px",
            borderRadius: 6,
            fontSize: 13,
            background: "#fffbeb",
            color: "#92400e",
            border: "1px solid #fde68a",
          }}
        >
          {i18n.t(devices === null ? "unread.devices" : "unread.devicesAgain")}
        </div>
      )}

      {/* Skeleton while loading */}
      {loading && (
        <>
          <SkeletonRoom />
          <SkeletonRoom />
          <SkeletonRoom />
        </>
      )}

      {/* Empty state */}
      {!loading && devices?.length === 0 && (
        <div className="memempty" style={{ textAlign: "center", padding: "32px 16px" }}>
          No devices registered yet. Add one to get started.
        </div>
      )}

      {/* Room cards */}
      {!loading &&
        groups.map(({ key, name: roomName, devices: devs }) => {
          const iconKey = roomIconKey(roomName);
          const iconPath = iconKey ? HP_PATHS[iconKey] : null;

          return (
            <Card
              key={key}
              title={
                <span style={{ display: "inline-flex", alignItems: "center", gap: 8 }}>
                  {iconPath && (
                    <HubIco d={iconPath} size={16} color="#7C3AED" />
                  )}
                  {roomName}
                  <span className="room-count">
                    {devs.length} device{devs.length !== 1 ? "s" : ""}
                  </span>
                </span>
              }
              right={
                /* TODO: open a room-editor modal once there is an edit-room API. */
                <button
                  className="mrow__btn"
                  type="button"
                  disabled
                  title="Room editing coming soon"
                >
                  Edit room
                </button>
              }
            >
              {devs.length > 0 ? (
                <div className="devlist">
                  {devs.map((d) => (
                    <Row
                      key={d.id}
                      label={d.name}
                      sub={deviceSubLabel(d)}
                      control={
                        <span style={{ display: "flex", alignItems: "center", gap: 6 }}>
                          <span
                            style={{
                              width: 6,
                              height: 6,
                              borderRadius: "50%",
                              background: d.is_online ? "#22c55e" : "var(--color-text-tertiary)",
                              display: "inline-block",
                              flexShrink: 0,
                            }}
                            title={openStateLabel(d) ?? (d.is_online ? "Online" : "Offline")}
                          />
                          <DeviceToggle device={d} onFlash={showFlash} />
                        </span>
                      }
                    />
                  ))}
                </div>
              ) : (
                <div className="memempty">No devices in this room yet.</div>
              )}
            </Card>
          );
        })}
    </DetailShell>
  );
}
