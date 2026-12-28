import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, render, screen } from "@testing-library/react";
import { api } from "../../api/PondApiClient";
import type { AgentRecipe, DeviceSelf } from "../../api/types";
import { Schedules } from "../../sections/Schedules";
import { __resetHubDataForTests, refreshHomeData } from "../state/hubDataStore";
import { __resetViewerForTests } from "../../hooks/useViewer";
import { RoutinesView } from "./Routines";

vi.mock("../../api/PondApiClient", () => ({
  api: {
    deviceSelf: vi.fn(),
    listRecipes: vi.fn(),
    getSettings: vi.fn(),
    listDevices: vi.fn(),
    listRooms: vi.fn(),
    listSchedules: vi.fn(),
    listProfiles: vi.fn(),
    getWeather: vi.fn(),
    getNowPlaying: vi.fn(),
  },
}));
vi.mock("../../state/useAppContext", () => ({
  useAppState: () => ({ serverOnline: true, sessionToken: "test-token" }),
  useAppDispatch: () => () => undefined,
}));
vi.mock("../../components/shared", async () => {
  const actual = (await vi.importActual("../../components/shared")) as Record<string, unknown>;
  return { ...actual, useConfirm: () => async () => true };
});

const KEPT = "Not shown on this device: any routines other people here made";
const recipe = (name: string) => ({ name, description: "Run tub", yaml: "" }) as AgentRecipe;

function answer(role: DeviceSelf["role"], recipes: AgentRecipe[]) {
  vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role });
  vi.mocked(api.listRecipes).mockResolvedValue(recipes);
}

beforeEach(() => {
  __resetViewerForTests();
  __resetHubDataForTests();
  vi.mocked(api.getSettings).mockResolvedValue({} as never);
  vi.mocked(api.listDevices).mockResolvedValue([]);
  vi.mocked(api.listRooms).mockResolvedValue([]);
  vi.mocked(api.listSchedules).mockResolvedValue([]);
  vi.mocked(api.listProfiles).mockResolvedValue({ profiles: [] });
  vi.mocked(api.getWeather).mockResolvedValue({ enabled: false } as never);
  vi.mocked(api.getNowPlaying).mockResolvedValue({ connected: false } as never);
});
afterEach(cleanup);

describe.each([
  { page: "the hub's Routines", ui: <RoutinesView /> },
  { page: "the Schedules page", ui: <Schedules /> },
])("the routines on $page", ({ ui }) => {
  async function show() {
    await refreshHomeData();
    render(ui);
    await act(async () => {});
  }

  it.each(["guest", null] as const)("say other people's are not shown to a visitor (%s), with or without some of their own", async (role) => {
    answer(role, []);
    await show();
    expect(screen.getByText(KEPT)).toBeTruthy();
    cleanup();

    answer(role, [recipe("Sunset Bath")]);
    await show();
    expect(screen.getByText(KEPT)).toBeTruthy();
    expect(screen.getByText("Sunset Bath")).toBeTruthy();
  });

  it("say nothing of the kind to the household", async () => {
    answer("member", [recipe("Sunset Bath")]);
    await show();
    expect(screen.getByText("Sunset Bath")).toBeTruthy();
    expect(screen.queryByText(KEPT)).toBeNull();
  });

  it("are read again on focus, so the line goes only with the full list", async () => {
    answer("guest", []);
    await show();

    vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role: "member" });
    vi.mocked(api.listRecipes).mockRejectedValue(new Error("offline"));
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(screen.getByText(KEPT)).toBeTruthy();

    answer("member", [recipe("Sunset Bath")]);
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(screen.queryByText(KEPT)).toBeNull();
    expect(screen.getByText("Sunset Bath")).toBeTruthy();
  });
});
