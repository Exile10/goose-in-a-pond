import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";

vi.mock("../api/PondApiClient", () => ({
  api: { listProfiles: vi.fn(), listDevices: vi.fn(), listGuestDeviceAccess: vi.fn(), listRooms: vi.fn() },
}));

import { Household } from "./Household";
import { api } from "../api/PondApiClient";

const guest = {
  id: "p-1", display_name: "Ada", avatar_emoji: "", role: "guest", guest_until: null, picture: null,
};

beforeEach(() => {
  vi.mocked(api.listProfiles).mockResolvedValue({ profiles: [guest] } as never);
  vi.mocked(api.listGuestDeviceAccess).mockResolvedValue({ device_ids: [] } as never);
  vi.mocked(api.listRooms).mockResolvedValue([]);
});
afterEach(cleanup);

describe("the household screen", () => {
  it("counts nobody while the members could not be read", async () => {
    vi.mocked(api.listProfiles).mockRejectedValue(new Error("offline"));
    render(<Household />);
    await screen.findByRole("alert");
    expect(screen.queryByText(/0 members/)).toBeNull();
  });

  it("says no devices are registered only once they were read", async () => {
    vi.mocked(api.listDevices).mockRejectedValueOnce(new Error("offline")).mockResolvedValue([]);
    render(<Household />);
    fireEvent.click(await screen.findByRole("button", { name: /devices/i }));
    const dialog = screen.getByRole("dialog");
    expect((await within(dialog).findByRole("alert")).textContent).toContain("offline");
    expect(within(dialog).queryByText("No devices registered yet.")).toBeNull();

    fireEvent.click(within(dialog).getByRole("button", { name: "Done" }));
    fireEvent.click(screen.getByRole("button", { name: /devices/i }));
    expect(await screen.findByText("No devices registered yet.")).toBeTruthy();
  });
});
