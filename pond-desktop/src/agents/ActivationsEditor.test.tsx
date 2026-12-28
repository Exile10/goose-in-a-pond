import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";

vi.mock("../api/PondApiClient", () => ({ api: { getCamerasStatus: vi.fn(), deviceSelf: vi.fn() } }));

import { api } from "../api/PondApiClient";
import type { CameraStatus, Device } from "../api/types";
import { __resetViewerForTests } from "../hooks/useViewer";
import { ActivationsEditor } from "./ActivationsEditor";
import { ErrorIndex } from "./agentErrors";
import { newEvent, type AgentDraft, type EventDraft } from "./agentModel";
import { fakePrefills } from "./prefillFixtures";
import type { AgentEnvironment } from "./useAgentEnvironment";

const ENV: AgentEnvironment = {
  extensions: [],
  members: [],
  devices: [{ id: "reg-1", name: "Registered camera", device_type: "camera", is_online: true } as Device],
  gate: null,
  timezone: null,
  enableDelegation: async () => {},
  prefills: fakePrefills(),
};

const camera = (id: string, connected: boolean): CameraStatus => ({
  id, main: false, connected, state: connected ? "running" : "disconnected",
  last_frame_at: null, last_error: null, restarts: 0,
});

function pondHas(cameras: CameraStatus[]) {
  vi.mocked(api.getCamerasStatus).mockResolvedValue({ cameras_enabled: true, vision_enabled: true, cameras });
}

function show(edit = vi.fn(), chosen = "any") {
  const event: EventDraft = { ...newEvent(), on: "camera.person", camera: chosen };
  const draft = { activations: [event] } as unknown as AgentDraft;
  render(
    <ActivationsEditor
      draft={draft} edit={edit} errors={new ErrorIndex([])} env={ENV} others={[]}
      owner={{ line: "", runs: null, notify: null }} names={{}}
    />,
  );
  return { draft, edit };
}

const choices = () =>
  Array.from((screen.getByLabelText("Which camera") as HTMLSelectElement).options ?? []).map((o) => o.textContent);

beforeEach(() => {
  vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role: "owner" } as never);
});

afterEach(() => {
  cleanup();
  __resetViewerForTests();
  vi.resetAllMocks();
});

describe("the camera an agent waits on", () => {
  it("is one the pond sees with, unplugged ones too, and not a registered device", async () => {
    pondHas([camera("c920", false), camera("camera-1", true)]);
    const { draft, edit } = show();
    await waitFor(() => expect(choices()).toEqual(["Any camera", "c920", "camera-1"]));
    fireEvent.change(screen.getByLabelText("Which camera"), { target: { value: "camera-1" } });
    const next = (edit.mock.calls[0][0] as (d: AgentDraft) => AgentDraft)(draft);
    expect((next.activations[0] as EventDraft).camera).toBe("camera-1");
  });

  it("says why there is none to choose", async () => {
    pondHas([]);
    show();
    await screen.findByText(/^No camera is set up\./);
    expect(choices()).toEqual(["Any camera"]);
  });

  it("keeps the choice while the pond cannot be reached", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.mocked(api.getCamerasStatus).mockRejectedValue(new TypeError("Failed to fetch"));
    show(vi.fn(), "c920");
    await screen.findByText(/^Could not reach/);
    expect((screen.getByLabelText("Which camera") as HTMLInputElement).value).toBe("c920");
  });
});
