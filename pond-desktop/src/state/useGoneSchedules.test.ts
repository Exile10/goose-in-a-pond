import { beforeEach, expect, it, vi } from "vitest";
import { act, renderHook, waitFor } from "@testing-library/react";

const api = vi.hoisted(() => ({ listSchedules: vi.fn(), getScheduleRuns: vi.fn() }));
vi.mock("../api/PondApiClient", () => ({ api }));

import { schedulePlaceKey, useGoneSchedules } from "./useGoneSchedules";

const place = (scheduleId: string, runId: string | null = null) => ({ kind: "schedule" as const, scheduleId, runId });

beforeEach(() => {
  vi.resetAllMocks();
  api.listSchedules.mockResolvedValue([{ id: "daily" }]);
  api.getScheduleRuns.mockImplementation(async (id: string) => (id === "once-kept" ? [{ id: "r1" }] : []));
});

it("finds gone only what has neither its schedule nor its run", async () => {
  const places = [place("daily", "r9"), place("once-kept", "r1"), place("once-kept", "r2"), place("once", "r3"), place("old")];
  const { result, rerender } = renderHook(() => useGoneSchedules([...places]));
  expect(result.current.size).toBe(0);
  await waitFor(() => expect(result.current.size).toBe(3));
  expect([...result.current].sort()).toEqual([places[2], places[3], places[4]].map(schedulePlaceKey).sort());
  // One read of each missing schedule, and none of the listed one, however often the page redraws.
  rerender();
  await act(async () => {});
  expect(api.listSchedules).toHaveBeenCalledTimes(1);
  expect(api.getScheduleRuns.mock.calls.map(([id]) => id)).toEqual(["once-kept", "once"]);
});

it("reads nothing when no notice names a schedule", async () => {
  renderHook(() => useGoneSchedules([]));
  await act(async () => {});
  expect(api.listSchedules).not.toHaveBeenCalled();
});

it("calls nothing gone when it could not look", async () => {
  const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
  api.getScheduleRuns.mockRejectedValue(new Error("offline"));
  const { result } = renderHook(() => useGoneSchedules([place("once", "r3")]));
  await waitFor(() => expect(warn).toHaveBeenCalled());
  expect(result.current.size).toBe(0);
});
