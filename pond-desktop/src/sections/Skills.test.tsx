import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { api } from "../api/PondApiClient";
import type { DeviceSelf, UserSkill } from "../api/types";
import { ConfirmProvider } from "../components/shared";
import { Skills } from "./Skills";

const NOT_SHOWN = "Not shown on this device";
const BINS = { id: "s1", name: "Bins", description: "When asked about the bins", icon: "home", content: "", active: true } as UserSkill;

async function editBins(role: DeviceSelf["role"], content: string) {
  vi.spyOn(api, "deviceSelf").mockResolvedValue({ device_id: "d1", profile: null, role });
  vi.spyOn(api, "listSkills").mockResolvedValue([{ ...BINS, content }]);
  render(<ConfirmProvider><Skills /></ConfirmProvider>);
  fireEvent.click(await screen.findByRole("button", { name: "Edit Bins" }));
}

beforeEach(() => vi.restoreAllMocks());
afterEach(cleanup);

describe("Skills", () => {
  it.each(["guest", null] as const)("says a skill's instructions are not shown to a visitor (%s), not that there are none", async (role) => {
    await editBins(role, "");
    expect(screen.getAllByText(NOT_SHOWN)).toHaveLength(1);
    expect(screen.queryByLabelText("Instructions")).toBeNull();
  });

  it.each(["member", "owner"] as const)("shows them to the household (%s)", async (role) => {
    await editBins(role, "Green bin on Mondays.");
    expect(screen.getByLabelText<HTMLTextAreaElement>("Instructions").value).toBe("Green bin on Mondays.");
    expect(screen.queryByText(NOT_SHOWN)).toBeNull();
  });

  it("never leaves the blank a visitor was sent to be filled in once the browser is a member's", async () => {
    await editBins("guest", "");
    vi.spyOn(api, "deviceSelf").mockResolvedValue({ device_id: "d1", profile: null, role: "member" });
    vi.spyOn(api, "listSkills").mockResolvedValue([{ ...BINS, content: "Green bin on Mondays." }]);
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(screen.queryByLabelText("Instructions")).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: "Edit Bins" }));
    expect(screen.getByLabelText<HTMLTextAreaElement>("Instructions").value).toBe("Green bin on Mondays.");
  });

  it("offers no editor for a blank while the pond has not said who this is", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.spyOn(api, "deviceSelf").mockRejectedValue(new Error("offline"));
    vi.spyOn(api, "listSkills").mockResolvedValue([BINS]);
    render(<ConfirmProvider><Skills /></ConfirmProvider>);
    fireEvent.click(await screen.findByRole("button", { name: "Edit Bins" }));
    expect(screen.getByText(/^Could not check/)).toBeTruthy();
    expect(screen.queryByLabelText("Instructions")).toBeNull();
  });
});
