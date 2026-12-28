import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { api } from "../api/PondApiClient";
import { ApiError, type DeviceSelf } from "../api/types";
import {
  __resetViewerForTests, followViewer, keptLine, leavesTheirsBehind, useViewer, useViewerRestarts, useViewerTurn,
  viewerMayHaveChanged, viewerRestarts,
} from "./useViewer";

const LIZ = { id: "liz", display_name: "Liz" };
const UNKNOWN = { visitor: true, known: false, memberId: null };

let warn: ReturnType<typeof vi.spyOn>;
beforeEach(() => {
  __resetViewerForTests();
  warn = vi.spyOn(console, "warn").mockImplementation(() => {});
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function answers(answer: Partial<DeviceSelf> | Error) {
  const asked = vi.spyOn(api, "deviceSelf");
  if (answer instanceof Error) asked.mockRejectedValue(answer);
  else asked.mockResolvedValue({ device_id: "d1", profile: null, ...answer });
}

async function open(answer: Partial<DeviceSelf> | Error) {
  answers(answer);
  __resetViewerForTests();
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

  it("takes a failed read for neither, and has all read again once it learns this is no visitor", async () => {
    const result = await open(new ApiError(503, "could not read"));
    expect(result.current.viewer).toEqual(UNKNOWN);
    expect(warn).toHaveBeenCalledTimes(1);

    await focusWith({ profile: LIZ, role: "member" });
    expect(result.current).toEqual({ viewer: { visitor: false, known: true, memberId: "liz" }, turn: 1 });
    expect(viewerRestarts()).toBe(0);
  });

  it("has nothing read again once it learns this is a visitor", async () => {
    const result = await open(new ApiError(503, "could not read"));
    await focusWith({ role: null });
    expect(result.current).toEqual({ viewer: { visitor: true, known: true, memberId: null }, turn: 0 });
  });

  it("has all read again when a first read goes unanswered and a later one says who lives here", async () => {
    vi.spyOn(api, "deviceSelf").mockReturnValueOnce(new Promise(() => {}));
    const { result } = renderHook(() => useViewer());
    await focusWith({ profile: LIZ, role: "member" });
    expect(result.current).toEqual({ viewer: { visitor: false, known: true, memberId: "liz" }, turn: 1 });
    expect(viewerRestarts()).toBe(0);
  });

  it("shows a role that changed on the next focus, and starts nothing over when none did", async () => {
    const result = await open({ profile: LIZ, role: "guest" });
    await focusWith({ profile: LIZ, role: "guest" });
    expect(result.current.turn).toBe(0);
    await focusWith({ profile: LIZ, role: "member" });
    expect(result.current).toEqual({ viewer: { visitor: false, known: true, memberId: "liz" }, turn: 1 });
  });

  it("asks again when a link was made here, which brings no focus", async () => {
    const result = await open({ role: null });
    answers({ profile: LIZ, role: "member" });
    await act(async () => viewerMayHaveChanged());
    expect(result.current).toEqual({ viewer: { visitor: false, known: true, memberId: "liz" }, turn: 1 });
  });

  it("asks nothing until it is told the pond can answer", async () => {
    answers({ profile: LIZ, role: "member" });
    const { result, rerender } = renderHook(({ ready }) => useViewer(ready), { initialProps: { ready: false } });
    await act(async () => {});
    expect(api.deviceSelf).not.toHaveBeenCalled();
    rerender({ ready: true });
    await waitFor(() => expect(result.current.viewer?.memberId).toBe("liz"));
    expect(result.current.turn).toBe(0);
  });

  it("keeps what the pond has said when a later read fails", async () => {
    const result = await open({ profile: LIZ, role: "member" });
    await focusWith(new Error("offline"));
    expect(result.current).toEqual({ viewer: { visitor: false, known: true, memberId: "liz" }, turn: 0 });
  });

  it("starts a screen opened later from what the pond said to another, though its own read fails", async () => {
    await open({ profile: LIZ, role: "member" });
    cleanup();
    answers(new Error("offline"));
    const { result } = renderHook(() => useViewer());
    const liz = { visitor: false, known: true, memberId: "liz" };
    expect(result.current).toEqual({ viewer: liz, turn: 0 });
    await act(async () => {});
    expect(api.deviceSelf).toHaveBeenCalled();
    expect(result.current).toEqual({ viewer: liz, turn: 0 });
  });

  it("starts over across a failed read, once the pond says it is someone else", async () => {
    const result = await open({ profile: LIZ, role: "member" });
    const { result: shell } = renderHook(() => useViewerTurn());
    await focusWith(new Error("offline"));
    await focusWith({ profile: LIZ, role: "guest" });
    expect(result.current).toEqual({ viewer: { visitor: true, known: true, memberId: "liz" }, turn: 1 });
    expect(shell.current).toBe(1);
  });

  it("does not go back to an answer that was asked for first and comes last", async () => {
    let late: (self: DeviceSelf) => void = () => {};
    vi.spyOn(api, "deviceSelf").mockReturnValueOnce(new Promise((resolve) => { late = resolve; }));
    const { result } = renderHook(() => useViewer());
    await focusWith({ profile: LIZ, role: "guest" });
    await act(async () => late({ device_id: "d1", profile: LIZ, role: "member" }));
    expect(result.current).toEqual({ viewer: { visitor: true, known: true, memberId: "liz" }, turn: 0 });
  });

  it("tells a follower only when the answer is another one", async () => {
    const hear = vi.fn();
    const stop = followViewer(hear);
    await focusWith({ profile: LIZ, role: "member" });
    await focusWith({ profile: LIZ, role: "member" });
    expect(hear).toHaveBeenCalledTimes(1);
    await focusWith({ profile: LIZ, role: "guest" });
    expect(hear).toHaveBeenCalledTimes(2);
    stop();
  });
});

it("starts what is open over for someone who may not have it, not for a visitor who becomes a member", async () => {
  await open({ role: null });
  const { result: shell } = renderHook(() => useViewerRestarts());
  await focusWith({ profile: LIZ, role: "member" });
  expect(viewerRestarts()).toBe(0);
  await focusWith(new Error("offline"));
  expect(viewerRestarts()).toBe(0);
  await focusWith({ profile: LIZ, role: "guest" });
  expect(viewerRestarts()).toBe(1);
  expect(shell.current).toBe(1);
});

describe("useViewer, with nobody touching the screen", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });
  const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
  const asked = () => vi.mocked(api.deviceSelf).mock.calls.length;

  it("asks again soon after a failed read, and hears the answer", async () => {
    answers(new Error("offline"));
    const { result } = renderHook(() => useViewer());
    await pass(0);
    expect(result.current.viewer).toEqual(UNKNOWN);
    answers({ profile: LIZ, role: "member" });
    await pass(2_000);
    expect(result.current.viewer).toEqual({ visitor: false, known: true, memberId: "liz" });
  });

  it("asks again when the read after a link fails", async () => {
    answers({ role: null });
    const { result } = renderHook(() => useViewer());
    await pass(0);
    answers(new Error("offline"));
    await act(async () => viewerMayHaveChanged());
    expect(result.current.viewer?.visitor).toBe(true);
    answers({ profile: LIZ, role: "member" });
    await pass(2_000);
    expect(result.current.viewer).toEqual({ visitor: false, known: true, memberId: "liz" });
  });

  it("stops asking after a few failures, however many screens are waiting", async () => {
    answers(new Error("offline"));
    renderHook(() => [useViewer(), useViewer(), useViewer()]);
    await pass(0);
    expect(asked()).toBe(3);
    await pass(50_000);
    expect(asked()).toBe(3 + 3);
  });

  it("notices a change within a minute, with one read for all the screens", async () => {
    answers({ profile: LIZ, role: "member" });
    const { result } = renderHook(() => [useViewer(), useViewer(), useViewer()]);
    await pass(0);
    answers({ profile: LIZ, role: "guest" });
    const before = asked();
    await pass(60_000);
    expect(asked()).toBe(before + 1);
    expect(result.current.map((r) => r.viewer?.visitor)).toEqual([true, true, true]);
  });

  it("asks nothing while the page is hidden, or once no screen is left", async () => {
    answers({ profile: LIZ, role: "member" });
    const { unmount } = renderHook(() => useViewer());
    await pass(0);
    const shown = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    await pass(120_000);
    expect(asked()).toBe(1);
    shown.mockReturnValue("visible");
    await pass(60_000);
    expect(asked()).toBe(2);
    unmount();
    await pass(120_000);
    expect(asked()).toBe(2);
  });
});

describe("leavesTheirsBehind", () => {
  const member = { visitor: false, known: true, memberId: "liz" };
  const nobody = { visitor: true, known: true, memberId: null };
  const pondsOwn = { visitor: false, known: true, memberId: null };

  it("is so once a member is made a guest, unlinked, or followed by someone else", () => {
    expect(leavesTheirsBehind(member, { ...member, visitor: true })).toBe(true);
    expect(leavesTheirsBehind(member, nobody)).toBe(true);
    expect(leavesTheirsBehind(member, { ...member, memberId: "ada" })).toBe(true);
    expect(leavesTheirsBehind(pondsOwn, nobody)).toBe(true);
  });

  it("is not so when the person at the screen gains their own name or role", () => {
    expect(leavesTheirsBehind(nobody, member)).toBe(false);
    expect(leavesTheirsBehind({ ...member, visitor: true }, member)).toBe(false);
    expect(leavesTheirsBehind(pondsOwn, member)).toBe(false);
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
