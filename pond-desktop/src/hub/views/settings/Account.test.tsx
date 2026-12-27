import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, cleanup, act, fireEvent } from "@testing-library/react";

vi.mock("../../../api/PondApiClient", () => ({
  api: {
    getSettings: vi.fn(),
    deviceSelf: vi.fn(),
    listDevices: vi.fn(),
    getSystemInfo: vi.fn(),
    updateSettings: vi.fn(),
    setToken: vi.fn(),
    resetOnboarding: vi.fn(),
  },
}));

vi.mock("../../../state/useAppContext", () => ({
  useAppDispatch: () => vi.fn(),
}));

import { AccountDetail } from "./Account";
import { api } from "../../../api/PondApiClient";
import type { DeviceSelf } from "../../../api/types";

async function renderScreen() {
  render(<AccountDetail go={() => {}} />);
  await act(async () => {});
}

function linkedAs(role: DeviceSelf["role"]) {
  vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role });
}

afterEach(cleanup);
beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(api.getSettings).mockResolvedValue({} as never);
  vi.mocked(api.listDevices).mockResolvedValue([]);
  vi.mocked(api.getSystemInfo).mockResolvedValue({ version: "1.0.0" } as never);
  linkedAs("owner");
});

describe("Account settings, About", () => {
  it("shows the version the Pond reports, and claims no update check", async () => {
    vi.mocked(api.getSystemInfo).mockResolvedValue({ version: "9.9.9" } as never);
    await renderScreen();
    expect(screen.getByText("Version 9.9.9")).toBeTruthy();
    expect(screen.queryByText("Up to date")).toBeNull();
  });

  it("shows no version when the Pond cannot be asked", async () => {
    vi.mocked(api.getSystemInfo).mockRejectedValue(new Error("offline"));
    await renderScreen();
    expect(screen.getByText("Goose In A Pond")).toBeTruthy();
    expect(screen.queryByText(/^Version /)).toBeNull();
  });
});

describe("Account settings, the main member's name", () => {
  const NOT_SHOWN = "Not shown on this device";
  const nameRow = () => screen.queryByRole("button", { name: /^Name/ });

  it.each(["guest", null] as const)("is said not to be shown to a visitor (%s), with no field to write another", async (role) => {
    linkedAs(role);
    vi.mocked(api.getSettings).mockResolvedValue({ user_name: "" } as never);
    await renderScreen();
    expect(screen.getByTestId("acct-hero-name").textContent).toBe(NOT_SHOWN);
    expect(screen.getAllByText(NOT_SHOWN)).toHaveLength(2);
    expect(screen.queryByText("Unnamed")).toBeNull();
    expect(nameRow()).toBeNull();
  });

  it("is the household's to see and to set, also when it has none", async () => {
    vi.mocked(api.getSettings).mockResolvedValue({ user_name: "" } as never);
    await renderScreen();
    expect(screen.getByTestId("acct-hero-name").textContent).toBe("Unnamed");
    fireEvent.click(nameRow()!);
    expect(screen.getByTestId("acct-name-input")).toBeTruthy();
    expect(screen.queryByText(NOT_SHOWN)).toBeNull();
  });

  it("cannot be written over while the Pond has not said who this is, and is read again once it has", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.mocked(api.deviceSelf).mockRejectedValue(new Error("offline"));
    vi.mocked(api.getSettings).mockResolvedValue({ user_name: "" } as never);
    await renderScreen();
    expect(screen.getByTestId("acct-hero-name").textContent).toMatch(/^Could not check/);
    expect(nameRow()).toBeNull();

    linkedAs("member");
    vi.mocked(api.getSettings).mockResolvedValue({ user_name: "Liz" } as never);
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(screen.getByTestId("acct-hero-name").textContent).toBe("Liz");
    expect(nameRow()).toBeTruthy();
  });
});
