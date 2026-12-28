// A dashboard or desktop app nobody has open is not a device that failed to check in.

import { act, render, screen, cleanup, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";

const listDevices = vi.fn();
const listSchedules = vi.fn();

vi.mock("../../api/PondApiClient", () => ({
  api: {
    listDevices: (...args: unknown[]) => listDevices(...args),
    listSchedules: () => listSchedules(),
  },
}));

// hubDataStore is mocked: importing the real one fires a full dashboard load.
vi.mock("../state/hubDataStore", () => ({ useHomeData: () => ({ devicesAreReal: true }) }));

import { HomeAlerts } from "./HomeAlerts";

const LAST_SEEN = new Date(Date.now() - 3_600_000).toISOString();

beforeEach(() => {
  cleanup();
  listDevices.mockReset();
  listSchedules.mockReset();
  listSchedules.mockResolvedValue([]);
});

it("asks again for the routines and the devices when they could not be read", async () => {
  vi.useFakeTimers({ now: new Date(2026, 11, 28, 12) });
  onTestFinished(() => {
    vi.useRealTimers();
  });
  vi.spyOn(console, "warn").mockImplementation(() => {});
  listSchedules.mockRejectedValueOnce(new Error("429")).mockResolvedValue([
    { id: "s", name: "Bins", enabled: true, next_run: new Date(2026, 11, 28, 20).toISOString() },
  ]);
  listDevices.mockRejectedValueOnce(new Error("429")).mockResolvedValue([
    { id: "phone", name: "Ada's phone", device_type: "gotg", is_online: false, last_seen: LAST_SEEN },
  ]);
  render(<HomeAlerts onNavigate={() => {}} />);
  await act(() => vi.advanceTimersByTimeAsync(2_000));
  expect(screen.getByText(/Bins/)).toBeTruthy();
  expect(screen.getByText(/Ada's phone hasn't checked in/)).toBeTruthy();
});

describe("the offline device alert", () => {
  it("stays quiet when the only quiet device is a closed dashboard or app", async () => {
    listDevices.mockResolvedValue([
      { id: "web", name: "Pond dashboard", device_type: "desktop", is_online: false, last_seen: LAST_SEEN },
      { id: "term", name: "Pond CLI", device_type: "cli", is_online: false, last_seen: LAST_SEEN },
    ]);
    const { container } = render(<HomeAlerts onNavigate={() => {}} />);

    await waitFor(() => expect(listDevices).toHaveBeenCalled());
    expect(container.querySelector(".halerts")).toBeNull();
    expect(screen.queryByText(/hasn't checked in/)).toBeNull();
  });

  it("still alerts for a phone that has gone quiet", async () => {
    listDevices.mockResolvedValue([
      { id: "web", name: "Pond dashboard", device_type: "desktop", is_online: false, last_seen: LAST_SEEN },
      { id: "phone", name: "Jerry's phone", device_type: "gotg", is_online: false, last_seen: LAST_SEEN },
    ]);
    render(<HomeAlerts onNavigate={() => {}} />);

    expect(await screen.findByText(/Jerry's phone hasn't checked in/)).toBeTruthy();
    expect(screen.queryByText(/Pond dashboard/)).toBeNull();
  });
});
