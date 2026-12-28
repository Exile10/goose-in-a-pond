import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { api } from "../api/PondApiClient";
import type { DeviceSelf, UserSkill } from "../api/types";
import { __resetViewerForTests } from "../hooks/useViewer";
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

beforeEach(() => {
  __resetViewerForTests();
  vi.restoreAllMocks();
});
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

  it("says the skills could not be read, not that there are none, and reads them again when asked", async () => {
    vi.spyOn(api, "deviceSelf").mockResolvedValue({ device_id: "d1", profile: null, role: "member" });
    vi.spyOn(api, "listSkills").mockRejectedValue(new Error("offline"));
    render(<ConfirmProvider><Skills /></ConfirmProvider>);
    const again = await screen.findByRole("button", { name: "Try again" });
    expect(screen.queryByText(/No skills yet/)).toBeNull();

    vi.spyOn(api, "listSkills").mockResolvedValue([BINS]);
    fireEvent.click(again);
    expect(await screen.findByText("Bins")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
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

  it("leaves a new skill being written alone when a slow save of another ends", async () => {
    let end: (saved: UserSkill) => void = () => {};
    const update = vi.spyOn(api, "updateSkill").mockReturnValue(new Promise((resolve) => { end = resolve; }) as never);
    await editBins("member", "Green bin on Mondays.");
    fireEvent.click(screen.getByRole("button", { name: /Update skill/ }));
    expect(update).toHaveBeenCalled();
    fireEvent.click(screen.getAllByRole("button", { name: "Cancel" })[0]);
    fireEvent.click(screen.getByRole("button", { name: /Add Skill/ }));
    fireEvent.change(screen.getByLabelText("Skill name"), { target: { value: "Rubbish" } });
    await act(async () => end(BINS));
    expect(screen.getByLabelText<HTMLInputElement>("Skill name").value).toBe("Rubbish");
  });

  it("closes the form a save was sent from", async () => {
    vi.spyOn(api, "updateSkill").mockResolvedValue(BINS as never);
    await editBins("member", "Green bin on Mondays.");
    fireEvent.click(screen.getByRole("button", { name: /Update skill/ }));
    await act(async () => {});
    expect(screen.queryByLabelText("Skill name")).toBeNull();
  });
});
