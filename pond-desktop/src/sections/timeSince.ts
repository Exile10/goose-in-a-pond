import i18n from "../i18n";
import type { Device } from "../api/types";
import { openStateLabel } from "./clientPresence";

export function timeSince(iso: string | null | undefined): string {
  if (!iso) return "—";
  const diff = Date.now() - new Date(iso).getTime();
  const mins = Math.floor(diff / 60000);
  if (mins < 1) return "now";
  if (mins < 60) return `${mins} min ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  return `${Math.floor(hours / 24)}d ago`;
}

function readTime(iso: string | null | undefined): Date | null {
  const at = iso ? new Date(iso) : null;
  return at && !Number.isNaN(at.getTime()) ? at : null;
}

/**
 * When an offline device was last heard from, in words, with the exact local time. Null for one that
 * is online, and for one whose times are missing or unreadable: then its state is all there is to say.
 */
export function lastHeard(
  device: Pick<Device, "device_type" | "is_online" | "last_seen" | "registered_at">,
): { words: string; exact: string } | null {
  if (device.is_online) return null;
  const seen = readTime(device.last_seen);
  // Only a pond that sent a null has said it never heard from the device.
  const at = seen ?? (device.last_seen === null ? readTime(device.registered_at) : null);
  if (!at) return null;
  const exact = at.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
  if (!seen) {
    const date = at.toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
    return { words: i18n.t("devices.neverSeen", { date }), exact };
  }
  const since = timeSince(device.last_seen);
  const when = since === "now" ? i18n.t("devices.justNow") : since;
  // A dashboard is open or not, never offline.
  const key = openStateLabel(device) === null ? "devices.lastSeen" : "devices.lastOpen";
  return { words: i18n.t(key, { when }), exact };
}
