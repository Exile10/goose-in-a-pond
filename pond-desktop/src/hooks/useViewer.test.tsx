import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, renderHook, waitFor } from "@testing-library/react";
import { api } from "../api/PondApiClient";
import { ApiError, type DeviceSelf } from "../api/types";
import { keptLine, useViewer } from "./useViewer";

const LIZ = { id: "liz", display_name: "Liz" };
const UNKNOWN = { visitor: true, known: false, memberId: null };

let warn: ReturnType<typeof vi.spyOn>;
beforeEach(() => {
  warn = vi.spyOn(console, "warn").mockImplementation(() => {});
});
afterEach(() => vi.restoreAllMocks());

function answers(answer: Partial<DeviceSelf> | Error) {
  const asked = vi.spyOn(api, "deviceSelf");
  if (answer instanceof Error) asked.mockRejectedValue(answer);
  else asked.mockResolvedValue({ device_id: "d1", profile: null, ...answer });
}

async function open(answer: Partial<DeviceSelf> | Error) {
  answers(answer);
  const { result } = renderHook(() => useViewer());
  expect(result.current.viewer).toBeNull();
  await waitFor(() => expect(result.current.viewer).not.toBeNull());
  expect(result.current.turn).toBe(0);
  return result;
}

const viewerFor = async (answer: Partial<DeviceSelf> | Error) => (await open(answer)).current.viewer;

async function focusWith(answer: Partial<DeviceSelf> | Error) {
  answers(answer);
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
}

describe("useViewer", () => {
  it("takes a guest and a browser linked to nobody in a home of several for visitors", async () => {
    expect(await viewerFor({ profile: LIZ, role: "guest" })).toEqual({ visitor: true, known: true, memberId: "liz" });
    expect(await viewerFor({ role: null })).toEqual({ visitor: true, known: true, memberId: null });
  });

  it("takes nobody else for one: not a member, a home of one, an older pond", async () => {
    expect(await viewerFor({ profile: LIZ, role: "member" })).toEqual({ visitor: false, known: true, memberId: "liz" });
    expect(await viewerFor({ role: "owner" })).toEqual({ visitor: false, known: true, memberId: null });
    expect(await viewerFor({})).toEqual({ visitor: false, known: true, memberId: null });
  });

  it("takes the pond's own screen, which is no paired device, for one of the household without a word", async () => {
    expect(await viewerFor(new ApiError(404, "not a paired device"))).toEqual({ visitor: false, known: true, memberId: null });
    expect(warn).not.toHaveBeenCalled();
  });

  it("takes a failed read for neither, and asks again on focus", async () => {
    const result = await open(new ApiError(503, "could not read"));
    expect(result.current.viewer).toEqual(UNKNOWN);
    expect(warn).toHaveBeenCalledTimes(1);

    await focusWith({ profile: LIZ, role: "member" });
    expect(result.current).toEqual({ viewer: { visitor: false, known: true, memberId: "liz" }, turn: 1 });
  });

  it("shows a role that changed on the next focus, and starts nothing over when none did", async () => {
    const result = await open({ profile: LIZ, role: "guest" });
    await focusWith({ profile: LIZ, role: "guest" });
    expect(result.current.turn).toBe(0);
    await focusWith({ profile: LIZ, role: "member" });
    expect(result.current).toEqual({ viewer: { visitor: false, known: true, memberId: "liz" }, turn: 1 });
  });

  it("keeps what the pond has said when a later read fails", async () => {
    const result = await open({ profile: LIZ, role: "member" });
    await focusWith(new Error("offline"));
    expect(result.current).toEqual({ viewer: { visitor: false, known: true, memberId: "liz" }, turn: 0 });
  });
});

describe("keptLine", () => {
  it("claims something was kept back only when the pond said who this is", () => {
    expect(keptLine({ visitor: true, known: true, memberId: null })).toBe("Not shown on this device");
    expect(keptLine(UNKNOWN)).toMatch(/^Could not check/);
    expect(keptLine({ visitor: false, known: true, memberId: null })).toBeNull();
    expect(keptLine(null)).toBeNull();
  });
});
