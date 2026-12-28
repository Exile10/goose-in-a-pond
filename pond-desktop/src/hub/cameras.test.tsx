import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";

vi.mock("../api/PondApiClient", () => ({
  api: { getCamerasStatus: vi.fn(), cameraStreamUrl: vi.fn(), deviceSelf: vi.fn() },
}));

import { api } from "../api/PondApiClient";
import { ApiError, type CameraStatus } from "../api/types";
import { __resetViewerForTests } from "../hooks/useViewer";
import { HubOverlay } from "./overlays/HubOverlay";
import { SETTINGS } from "./data/settingsConfig";
import { CamerasDetail } from "./views/settings/Cameras";

function camera(id: string, over: Partial<CameraStatus> = {}): CameraStatus {
  return {
    id, main: false, connected: true, state: "running",
    last_frame_at: new Date().toISOString(), last_error: null, restarts: 0, ...over,
  };
}

const unplugged = (id: string) =>
  camera(id, {
    connected: false,
    state: "disconnected",
    last_frame_at: new Date(Date.now() - 16 * 3_600_000).toISOString(),
    last_error: "the camera is not plugged in",
  });

function pondHas(cameras: CameraStatus[], on = true) {
  vi.mocked(api.getCamerasStatus).mockResolvedValue({ cameras_enabled: on, vision_enabled: true, cameras });
}

/** Lets answers land, and with `ms` the timers of that long too. */
const pass = (ms = 0) => act(() => vi.advanceTimersByTimeAsync(ms));

async function openSettings() {
  render(<><CamerasDetail go={() => {}} /><HubOverlay /></>);
  await pass();
}

async function openCamera(id: string) {
  render(<HubOverlay />);
  act(() => void window.dispatchEvent(new CustomEvent("hub:camera", { detail: id })));
  await pass();
}

const row = (id: string) => within(screen.getByText(id).closest<HTMLElement>(".srow")!);
const picture = () => screen.queryByRole("img", { name: /^Live picture/ });

beforeEach(() => {
  vi.useFakeTimers();
  vi.spyOn(console, "warn").mockImplementation(() => {});
  vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role: "owner" } as never);
  vi.mocked(api.cameraStreamUrl).mockImplementation(async (id) => `http://pond/${id}/stream`);
});

afterEach(() => {
  cleanup();
  __resetViewerForTests();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.resetAllMocks();
});

describe("the cameras page", () => {
  it("gives each camera its own state, and offers only a connected one for viewing", async () => {
    pondHas([{ ...unplugged("c920"), main: true }, camera("camera-1")]);
    await openSettings();
    expect(row("c920").getByText("Main camera · Disconnected · last picture 16h ago · the camera is not plugged in")).toBeTruthy();
    expect(row("camera-1").getByText("Live")).toBeTruthy();
    expect(screen.getAllByRole("button", { name: /^View / }).map((b) => b.getAttribute("aria-label"))).toEqual(["View camera-1"]);
    expect(screen.getByText("1 camera connected")).toBeTruthy();
    // It holds no control that does nothing.
    expect(screen.queryByRole("switch")).toBeNull();
    expect(screen.queryByRole("button", { name: /add camera/i })).toBeNull();
  });

  it("opens the camera's real picture", async () => {
    pondHas([camera("camera-1")]);
    await openSettings();
    fireEvent.click(screen.getByRole("button", { name: "View camera-1" }));
    await pass();
    expect(picture()?.getAttribute("src")).toBe("http://pond/camera-1/stream");
  });

  it("shows a camera plugged in or pulled out within seconds", async () => {
    pondHas([unplugged("c920")]);
    await openSettings();
    expect(screen.queryByRole("button", { name: "View c920" })).toBeNull();
    pondHas([camera("c920")]);
    await pass(3_000);
    expect(screen.getByRole("button", { name: "View c920" })).toBeTruthy();
    pondHas([unplugged("c920")]);
    await pass(3_000);
    expect(screen.queryByRole("button", { name: "View c920" })).toBeNull();
  });

  it("stops asking once it is closed", async () => {
    pondHas([]);
    await openSettings();
    cleanup();
    await pass(10_000);
    expect(api.getCamerasStatus).toHaveBeenCalledTimes(1);
  });

  it("invents no camera for a home without one", async () => {
    pondHas([]);
    await openSettings();
    expect(screen.getByRole("status").textContent).toMatch(/^No camera is set up\. One plugged in/);
    expect(screen.queryByText("Front Door")).toBeNull();
  });

  it("does not promise to find a camera while cameras are off", async () => {
    pondHas([], false);
    await openSettings();
    expect(screen.getByRole("status").textContent).toMatch(/only while cameras are turned on/);
  });

  it("lists nothing while the pond cannot be reached, and comes back by itself", async () => {
    pondHas([camera("camera-1")]);
    await openSettings();
    vi.mocked(api.getCamerasStatus).mockRejectedValue(new TypeError("Failed to fetch"));
    await pass(3_000);
    expect(screen.getByRole("status").textContent).toMatch(/^Could not reach/);
    expect(screen.queryByText("camera-1")).toBeNull();
    pondHas([camera("camera-1")]);
    await pass(3_000);
    expect(screen.getByText("camera-1")).toBeTruthy();
  });

  it("tells a guest the cameras are not theirs to see", async () => {
    vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role: "guest" } as never);
    vi.mocked(api.getCamerasStatus).mockRejectedValue(new ApiError(403, "Forbidden"));
    await openSettings();
    expect(screen.getByRole("status").textContent).toBe("The home's cameras are shown only to its members.");
    const asked = vi.mocked(api.getCamerasStatus).mock.calls.length;
    await pass(10_000);
    expect(api.getCamerasStatus).toHaveBeenCalledTimes(asked);
  });

  it("takes the pond's refusal for the same thing when it could not say who this is", async () => {
    vi.mocked(api.deviceSelf).mockRejectedValue(new ApiError(500, "down"));
    vi.mocked(api.getCamerasStatus).mockRejectedValue(new ApiError(403, "Forbidden"));
    await openSettings();
    expect(screen.getByRole("status").textContent).toBe("The home's cameras are shown only to its members.");
  });

  it("claims no number of feeds in the settings list", () => {
    const listed = SETTINGS.flatMap((g) => g.rows).find((r) => r.id === "cameras");
    expect(listed?.sub).not.toMatch(/\d/);
  });
});

describe("the camera view", () => {
  it("offers the connected cameras alone, and none of the old invented events or buttons", async () => {
    pondHas([unplugged("c920"), camera("camera-1"), camera("yard")]);
    await openCamera("camera-1");
    const choices = within(screen.getByRole("group", { name: "Choose a camera" })).getAllByRole("button");
    expect(choices.map((b) => b.textContent)).toEqual(["camera-1", "yard"]);
    expect(screen.queryByText("Recent events")).toBeNull();
    expect(screen.getAllByRole("button").map((b) => b.getAttribute("aria-label") ?? b.textContent))
      .toEqual(["Close", "camera-1", "yard"]);
    fireEvent.click(choices[1]);
    await pass();
    expect(picture()?.getAttribute("src")).toBe("http://pond/yard/stream");
  });

  it("moves to a connected camera when the one shown goes, and back when it returns", async () => {
    pondHas([camera("c920"), camera("camera-1")]);
    await openCamera("c920");
    pondHas([unplugged("c920"), camera("camera-1")]);
    await pass(3_000);
    expect(screen.getByRole("dialog", { name: "Camera: camera-1" })).toBeTruthy();
    expect(screen.queryByText("c920")).toBeNull();
    pondHas([camera("c920"), camera("camera-1")]);
    await pass(3_000);
    expect(screen.getByRole("dialog", { name: "Camera: c920" })).toBeTruthy();
  });

  it("says so when no camera is connected", async () => {
    pondHas([unplugged("c920")]);
    await openCamera("c920");
    expect(screen.getByRole("status").textContent).toBe("No camera is connected.");
    expect(picture()).toBeNull();
  });

  it("never says Live of a camera that is not", async () => {
    pondHas([camera("yard", { state: "reconnecting" })]);
    await openCamera("yard");
    expect(picture()).toBeNull();
    expect(screen.queryByText("Live")).toBeNull();
    expect(screen.getByRole("status").textContent).toBe("Reconnecting");
  });

  it("says a picture failed, then asks for it again", async () => {
    pondHas([camera("yard")]);
    await openCamera("yard");
    fireEvent.error(picture()!);
    expect(screen.getByRole("status").textContent).toMatch(/did not come through/);
    expect(document.querySelector(".cam__live")).toBeNull();
    await pass(3_000);
    expect(document.querySelector(".cam__live")).not.toBeNull();
    expect(api.cameraStreamUrl).toHaveBeenCalledTimes(2);
  });

  it("opens the picture again when the camera began again between two looks", async () => {
    pondHas([camera("yard")]);
    await openCamera("yard");
    pondHas([camera("yard", { restarts: 1 })]);
    await pass(3_000);
    expect(api.cameraStreamUrl).toHaveBeenCalledTimes(2);
  });

  it("lets go of the stream when it is closed", async () => {
    pondHas([camera("yard")]);
    await openCamera("yard");
    const img = picture()!;
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(img.hasAttribute("src")).toBe(false);
  });
});
