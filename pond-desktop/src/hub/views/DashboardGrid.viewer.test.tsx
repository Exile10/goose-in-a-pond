// Whose face Home's corner shows: the main member's, but never to a visitor, who is not them.

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { api } from "../../api/PondApiClient";
import type { DeviceSelf, HouseholdProfile } from "../../api/types";
import { __resetViewerForTests } from "../../hooks/useViewer";
import { __resetHubDataForTests, refreshHomeData } from "../state/hubDataStore";
import { __resetLayoutCache } from "../state/dashboardLayout";
import { DashboardGrid } from "./DashboardGrid";

beforeEach(() => {
  __resetViewerForTests();
  localStorage.clear();
  __resetLayoutCache();
  __resetHubDataForTests();
  vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:ada");
  vi.spyOn(api, "listProfiles").mockResolvedValue({
    profiles: [{ id: "ada", display_name: "Ada", picture: "v1" } as HouseholdProfile],
  });
  vi.spyOn(api, "listRecipes").mockResolvedValue([]);
  vi.spyOn(api, "getProfilePicture").mockResolvedValue(new Blob(["x"]));
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  __resetHubDataForTests();
});

async function openAs(role: DeviceSelf["role"], userName: string) {
  vi.spyOn(api, "deviceSelf").mockResolvedValue({ device_id: "d1", profile: null, role });
  vi.spyOn(api, "getSettings").mockResolvedValue({ user_name: userName, primary_profile_id: "ada" } as never);
  await refreshHomeData();
  render(<DashboardGrid sessionId="s1" onNavigate={() => {}} onTalk={() => {}} />);
  await act(async () => {});
  await act(async () => {});
}

it("shows the household the main member", async () => {
  await openAs("member", "Ada");
  expect(screen.getByLabelText("Signed in as Ada").querySelector("img")).toBeTruthy();
});

it.each(["guest", null] as const)("does not show a visitor (%s) as the main member", async (role) => {
  await openAs(role, "");
  expect(api.listProfiles).toHaveBeenCalled();
  expect(document.querySelector(".hbar__avatar img")).toBeNull();
  expect(screen.queryByLabelText(/^Signed in as/)).toBeNull();
  // The name is kept back, not missing.
  expect(screen.getByRole("img", { name: "Name not shown on this device" })).toBeTruthy();
  expect(screen.queryByLabelText("No name set")).toBeNull();
});

it("says no name is set only to the household", async () => {
  await openAs("member", "");
  expect(screen.getByLabelText("No name set")).toBeTruthy();
});

it("keeps the picture when a later read of the role fails", async () => {
  vi.spyOn(console, "warn").mockImplementation(() => {});
  await openAs("member", "Ada");
  vi.mocked(api.deviceSelf).mockRejectedValue(new Error("offline"));
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
  await act(async () => {});
  expect(api.deviceSelf).toHaveBeenCalled();
  expect(screen.getByLabelText("Signed in as Ada").querySelector("img")).toBeTruthy();
});

it("keeps the picture when Home is opened again while the role cannot be read", async () => {
  vi.spyOn(console, "warn").mockImplementation(() => {});
  await openAs("member", "Ada");
  cleanup();
  vi.mocked(api.deviceSelf).mockRejectedValue(new Error("offline"));
  render(<DashboardGrid sessionId="s1" onNavigate={() => {}} onTalk={() => {}} />);
  await act(async () => {});
  await act(async () => {});
  expect(screen.getByLabelText("Signed in as Ada").querySelector("img")).toBeTruthy();
});

it("reads whose picture it is again once a visitor is a member", async () => {
  await openAs("guest", "");
  vi.mocked(api.getSettings).mockResolvedValue({ user_name: "Bo", primary_profile_id: "bo" } as never);
  vi.mocked(api.listProfiles).mockResolvedValue({
    profiles: [{ id: "ada", display_name: "Ada" }, { id: "bo", display_name: "Bo", picture: "v1" }] as HouseholdProfile[],
  });
  vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role: "member" });
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
  await act(async () => {});
  expect(api.getProfilePicture).toHaveBeenLastCalledWith("bo", "v1");
  expect(document.querySelector(".hbar__avatar img")).toBeTruthy();
});
