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
    listProfiles: vi.fn(),
    getProfilePicture: vi.fn(),
  },
}));

vi.mock("../../../state/useAppContext", () => ({
  useAppDispatch: () => vi.fn(),
}));

import { AccountDetail } from "./Account";
import { api } from "../../../api/PondApiClient";
import { __resetViewerForTests } from "../../../hooks/useViewer";
import type { DeviceSelf, HouseholdProfile } from "../../../api/types";

async function renderScreen() {
  render(<AccountDetail go={() => {}} />);
  await act(async () => {});
}

function linkedAs(role: DeviceSelf["role"]) {
  vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role });
}

afterEach(cleanup);
beforeEach(() => {
  __resetViewerForTests();
  vi.clearAllMocks();
  vi.mocked(api.getSettings).mockResolvedValue({} as never);
  vi.mocked(api.listDevices).mockResolvedValue([]);
  vi.mocked(api.getSystemInfo).mockResolvedValue({ version: "1.0.0" } as never);
  vi.mocked(api.listProfiles).mockResolvedValue({ profiles: [] });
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

  it("cannot be written over while the Pond has not said who this is, and is shown once it has", async () => {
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

describe("Account settings, the home's name and time zone", () => {
  const homeRow = () => screen.queryByRole("button", { name: /^Home name/ });
  const zone = () => screen.queryByTestId<HTMLSelectElement>("acct-timezone-select");

  it("cannot be changed before they are read", async () => {
    let answer: (settings: unknown) => void = () => {};
    vi.mocked(api.getSettings).mockReturnValue(new Promise((resolve) => { answer = resolve; }) as never);
    await renderScreen();
    expect(homeRow()).toBeNull();
    expect(zone()).toBeNull();

    await act(async () => answer({ home_name: "The Beach House", timezone: "Africa/Nairobi" }));
    fireEvent.click(homeRow()!);
    expect(screen.getByTestId<HTMLInputElement>("acct-home-input").value).toBe("The Beach House");
    expect(zone()!.value).toBe("Africa/Nairobi");
  });

  describe("once read, when the Pond could not say at first who this is", () => {
    const learn = async () => {
      linkedAs("member");
      await act(async () => {
        window.dispatchEvent(new Event("focus"));
      });
    };
    beforeEach(() => {
      vi.spyOn(console, "warn").mockImplementation(() => {});
      vi.mocked(api.deviceSelf).mockRejectedValue(new Error("offline"));
    });

    it("keep the draft and the list open while all is read again, also when that fails", async () => {
      vi.mocked(api.getSettings).mockResolvedValue({ home_name: "The Beach House", timezone: "Africa/Nairobi" } as never);
      await renderScreen();
      fireEvent.click(homeRow()!);
      const box = screen.getByTestId<HTMLInputElement>("acct-home-input");
      fireEvent.change(box, { target: { value: "The Pond" } });
      const list = zone();
      vi.mocked(api.getSettings).mockClear().mockRejectedValue(new Error("offline"));
      await learn();
      expect(api.getSettings).toHaveBeenCalled();
      expect(screen.getByTestId("acct-home-input")).toBe(box);
      expect(box.value).toBe("The Pond");
      expect(zone()).toBe(list);
    });

    it("still cannot be changed if they were not among what was read", async () => {
      vi.mocked(api.getSettings).mockResolvedValue({ user_name: "Liz" } as never);
      await renderScreen();
      expect(homeRow()).toBeTruthy();
      vi.mocked(api.getSettings).mockRejectedValue(new Error("offline"));
      await learn();
      expect(homeRow()).toBeNull();
      expect(zone()).toBeNull();
    });
  });

  it("cannot be changed when they could not be read", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.mocked(api.getSettings).mockRejectedValue(new Error("offline"));
    await renderScreen();
    expect(screen.getAllByText(/^Could not check/).length).toBeGreaterThanOrEqual(3);
    expect(homeRow()).toBeNull();
    expect(zone()).toBeNull();
  });
});

describe("Account settings, the main member's picture", () => {
  const face = () => document.querySelector(".acct-hero__avatar img");

  beforeEach(() => {
    vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:ada");
    vi.mocked(api.getSettings).mockResolvedValue({ primary_profile_id: "ada" } as never);
    vi.mocked(api.listProfiles).mockResolvedValue({
      profiles: [{ id: "ada", display_name: "Ada", picture: "v1" } as HouseholdProfile],
    });
    vi.mocked(api.getProfilePicture).mockResolvedValue(new Blob(["x"]));
  });

  it("is the household's to see and to change", async () => {
    await renderScreen();
    expect(face()).toBeTruthy();
    expect(screen.getByRole("button", { name: "Change the picture for Ada" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Remove the picture for Ada" })).toBeTruthy();
  });

  it.each(["guest", null] as const)("is neither shown nor offered to a visitor (%s)", async (role) => {
    linkedAs(role);
    await renderScreen();
    expect(api.listProfiles).toHaveBeenCalled();
    expect(face()).toBeNull();
    expect(screen.queryByRole("button", { name: /the picture for Ada/ })).toBeNull();
  });
});
