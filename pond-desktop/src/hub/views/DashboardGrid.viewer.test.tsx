// What Home's corner says of the main member's name, which the pond keeps from a visitor.

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { api } from "../../api/PondApiClient";
import type { DeviceSelf } from "../../api/types";
import { __resetViewerForTests } from "../../hooks/useViewer";
import { __resetHubDataForTests, refreshHomeData } from "../state/hubDataStore";
import { __resetLayoutCache } from "../state/dashboardLayout";
import { DashboardGrid } from "./DashboardGrid";

beforeEach(() => {
  __resetViewerForTests();
  localStorage.clear();
  __resetLayoutCache();
  __resetHubDataForTests();
  vi.spyOn(console, "warn").mockImplementation(() => {});
  vi.spyOn(api, "listRecipes").mockResolvedValue([]);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  __resetHubDataForTests();
});

async function openAs(role: DeviceSelf["role"], userName: string) {
  vi.spyOn(api, "deviceSelf").mockResolvedValue({ device_id: "d1", profile: null, role });
  vi.spyOn(api, "getSettings").mockResolvedValue({ user_name: userName } as never);
  await refreshHomeData();
  render(<DashboardGrid sessionId="s1" onNavigate={() => {}} onTalk={() => {}} />);
  await act(async () => {});
}

it("shows the household the main member's name", async () => {
  await openAs("member", "Ada");
  expect(screen.getByRole("img", { name: "Signed in as Ada" })).toBeTruthy();
});

it.each(["guest", null] as const)("tells a visitor (%s) the name is kept back, not missing", async (role) => {
  await openAs(role, "");
  expect(screen.getByRole("img", { name: "Name not shown on this device" })).toBeTruthy();
  expect(screen.queryByLabelText("No name set")).toBeNull();
});

it("says no name is set only to the household", async () => {
  await openAs("member", "");
  expect(screen.getByRole("img", { name: "No name set" })).toBeTruthy();
});

it("does not say no name is set before it knows who is looking", async () => {
  vi.spyOn(api, "deviceSelf").mockReturnValue(new Promise(() => {}));
  render(<DashboardGrid sessionId="s1" onNavigate={() => {}} onTalk={() => {}} />);
  await act(async () => {});
  expect(screen.getByRole("img", { name: /^Checking what this device may be shown/ })).toBeTruthy();
  expect(screen.queryByLabelText("No name set")).toBeNull();
});
