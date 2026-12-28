// What picture a notification carries: what it is about, else where it opens, else its category's.
import { afterEach, describe, expect, it, vi } from "vitest";
import { groupNotifications, noticeIcon, type Notification } from "./notifications";

describe("noticeIcon", () => {
  it("shows what a notice is about when the Pond names its kind", () => {
    expect(noticeIcon({ kind: "model_downloaded", open: "models", category: "info" })).toBe("download");
    expect(noticeIcon({ kind: "remote_access_down", open: "remote_access", category: "alert" })).toBe("offline");
    expect(noticeIcon({ kind: "disk_low", category: "alert" })).toBe("diskLow");
  });

  it("falls back to the screen it opens, so My Pond unlocked is a padlock and not a warning sign", () => {
    expect(noticeIcon({ open: "my_pond", category: "alert" })).toBe("unlocked");
    expect(noticeIcon({ kind: "something_new", open: "watch", category: "info" })).toBe("watch");
  });

  it("falls back to its category last", () => {
    expect(noticeIcon({ category: "alert" })).toBe("alert");
    expect(noticeIcon({ open: "nowhere", category: "action_required" })).toBe("request");
    expect(noticeIcon({ category: "schedule" })).toBe("schedule");
  });
});

describe("groupNotifications", () => {
  afterEach(() => vi.unstubAllEnvs());

  it("groups by the reader's own day, not UTC's", () => {
    vi.stubEnv("TZ", "Africa/Nairobi");
    const at = (id: string, timestamp: string): Notification => ({
      id,
      source: "notice",
      category: "info",
      title: id,
      body: "",
      timestamp,
      read: false,
    });
    const groups = groupNotifications(
      [at("two in the morning", "2026-12-23T23:08:00Z"), at("last evening", "2026-12-23T18:00:00Z")],
      new Date("2026-12-24T05:00:00Z"),
    );
    expect(groups.map((g) => [g.label, g.items.map((n) => n.id)])).toEqual([
      ["Today", ["two in the morning"]],
      ["Yesterday", ["last evening"]],
    ]);
  });
});
