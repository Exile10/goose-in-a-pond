import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import "../i18n";
import { ApiError } from "../api/types";

const shell = vi.hoisted(() => ({ desktop: false }));
vi.mock("../shell", () => ({ isDesktopShell: () => shell.desktop }));

vi.mock("../api/PondApiClient", () => ({
  api: {
    getPairingCode: vi.fn(),
    issuePairingCode: vi.fn(),
    listProfiles: vi.fn(async () => ({ profiles: [] })),
    getPairingLock: vi.fn(),
    listPairingRequests: vi.fn(async () => ({ requests: [] })),
    approvePairingRequest: vi.fn(),
    declinePairingRequest: vi.fn(),
  },
}));

const dispatch = vi.hoisted(() => vi.fn());
const appState = vi.hoisted(() => ({ requestedPlace: null as unknown }));
vi.mock("../state/useAppContext", () => ({ useAppDispatch: () => dispatch, useAppState: () => appState }));

import { api } from "../api/PondApiClient";
import { takeSettingsCategory } from "../settings/openCategory";
import { Pairing } from "./Pairing";

describe("Pairing when the Pond refuses the host credential", () => {
  beforeEach(() => {
    vi.mocked(api.getPairingCode).mockRejectedValue(new ApiError(403, "host_credential_required"));
  });
  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it("sends a browser to a new sign-in link", async () => {
    shell.desktop = false;
    render(<Pairing />);
    expect(await screen.findByText(/no longer signed in/)).toBeTruthy();
    expect(screen.getByText(/pond-server dashboard/)).toBeTruthy();
  });

  it("tells the desktop shell its credential does not match, with no link to open", async () => {
    shell.desktop = true;
    render(<Pairing />);
    expect(await screen.findByText(/does not match the Pond/)).toBeTruthy();
    expect(screen.queryByText(/pond-server dashboard/)).toBeNull();
    expect(screen.queryByText(/no longer signed in/)).toBeNull();
  });

  it("shows any other failure as it is", async () => {
    shell.desktop = true;
    vi.mocked(api.getPairingCode).mockRejectedValue(new Error("connection refused"));
    render(<Pairing />);
    expect(await screen.findByText(/connection refused/)).toBeTruthy();
    expect(screen.queryByText(/does not match the Pond/)).toBeNull();
  });
});

const MATERIAL = {
  hostname: "pond",
  lan_address: "192.168.1.7",
  tailnet_address: null,
  https_port: 8443,
  tls_spki_sha256: "pin",
};

function code(n: string, profile_id: string | null) {
  return {
    code: n,
    expires_at: new Date(Date.now() + 600_000).toISOString(),
    profile_id,
    pairing: MATERIAL,
  };
}

describe("Pairing for a household member", () => {
  beforeEach(() => {
    const base = {
      avatar_emoji: "*",
      preferences: {},
      role: "member" as const,
      guest_until: null,
      created_at: "2024-01-01T00:00:00Z",
      updated_at: "2024-01-01T00:00:00Z",
    };
    vi.mocked(api.listProfiles).mockResolvedValue({
      profiles: [
        { ...base, id: "emmanuel", display_name: "Emmanuel Charles Oyugi" },
        { ...base, id: "jerry", display_name: "Jerry" },
      ],
    });
  });
  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it("says a code bound to nobody makes the device nobody's", async () => {
    vi.mocked(api.getPairingCode).mockResolvedValue(code("111111", null));
    render(<Pairing />);
    expect(await screen.findByText(/belongs to nobody/)).toBeTruthy();
  });

  it("issues a fresh code for the member chosen, and says whose it makes the device", async () => {
    vi.mocked(api.getPairingCode).mockResolvedValue(code("111111", null));
    vi.mocked(api.issuePairingCode).mockResolvedValue(code("222222", "emmanuel"));
    render(<Pairing />);
    const picker = (await screen.findByLabelText("Who will use this device?")) as HTMLSelectElement;
    await waitFor(() => expect(picker.disabled).toBe(false));

    fireEvent.change(picker, { target: { value: "emmanuel" } });

    await waitFor(() =>
      expect(api.issuePairingCode).toHaveBeenCalledWith({ profile_id: "emmanuel" }),
    );
    expect(await screen.findByText(/becomes Emmanuel Charles Oyugi's/)).toBeTruthy();
    expect(screen.getByText("222222")).toBeTruthy();
  });

  it("asks for nobody explicitly, so a household of one can still pair a guest", async () => {
    vi.mocked(api.getPairingCode).mockResolvedValue(code("111111", "emmanuel"));
    vi.mocked(api.issuePairingCode).mockResolvedValue(code("333333", null));
    render(<Pairing />);
    const picker = (await screen.findByLabelText("Who will use this device?")) as HTMLSelectElement;
    await waitFor(() => expect(picker.value).toBe("emmanuel"));

    fireEvent.change(picker, { target: { value: "" } });

    await waitFor(() => expect(api.issuePairingCode).toHaveBeenCalledWith({ unattributed: true }));
  });

  it("says so when the members cannot be read", async () => {
    vi.mocked(api.getPairingCode).mockResolvedValue(code("111111", null));
    vi.mocked(api.listProfiles).mockRejectedValue(new Error("offline"));
    vi.spyOn(console, "warn").mockImplementation(() => {});
    render(<Pairing />);
    expect(await screen.findByText(/household members could not be read/)).toBeTruthy();
  });

  it("keeps only pairing here, and opens Settings at Connections for the lock and remote access", async () => {
    vi.mocked(api.getPairingCode).mockResolvedValue(code("111111", null));
    vi.mocked(api.getPairingLock).mockResolvedValue({
      locked: true, enforced: true, owner_profile_id: null, has_recovery_pin: true, owner_has_a_phone: true,
      min_pin_digits: 6, can_change: false,
    } as never);
    render(<Pairing />);
    expect(await screen.findByText(/A new phone waits for the main member/)).toBeTruthy();
    // The lock's controls and the remote-access choice are no longer on this page.
    expect(screen.queryByRole("button", { name: "Unlock pairing" })).toBeNull();
    expect(screen.queryByText("How phones reach this Pond away from home")).toBeNull();
    expect(api.ngrokTunnel).toBeUndefined();

    fireEvent.click(screen.getByRole("button", { name: /remote access settings/ }));
    expect(takeSettingsCategory()).toBe("connections");
    expect(dispatch).toHaveBeenCalledWith({ type: "SET_SECTION", payload: "settings" });
  });

  it("puts the phone a notice is about above the code, once", async () => {
    vi.mocked(api.getPairingCode).mockResolvedValue(code("111111", null));
    vi.mocked(api.getPairingLock).mockResolvedValue({
      locked: true, enforced: true, owner_profile_id: "e", has_recovery_pin: false, owner_has_a_phone: true,
      min_pin_digits: 6, can_change: true,
    } as never);
    vi.mocked(api.listPairingRequests).mockResolvedValue({ requests: [{ id: "r1", device_name: "Arlene's S22", client_type: "gotg" }] } as never);
    appState.requestedPlace = { kind: "pairing_requests", requestId: "r1" };
    render(<Pairing />);
    appState.requestedPlace = null;
    const waiting = await screen.findByText("Arlene's S22");
    const qr = document.querySelector("canvas")!;
    expect(waiting.compareDocumentPosition(qr) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(dispatch).toHaveBeenCalledWith({ type: "TAKE_PLACE_REQUEST" });
    expect(screen.queryByText(/no longer waiting/)).toBeNull();
  });

  const LOCK = {
    locked: true, enforced: true, owner_profile_id: "e", has_recovery_pin: false, owner_has_a_phone: true,
    min_pin_digits: 6, can_change: true,
  };

  /** Opens the page from a notice about request `r1`. */
  function openedFromNotice() {
    vi.mocked(api.getPairingCode).mockResolvedValue(code("111111", null));
    appState.requestedPlace = { kind: "pairing_requests", requestId: "r1" };
    render(<Pairing />);
    appState.requestedPlace = null;
  }

  it("says the request a notice is about is no longer waiting, another phone's aside", async () => {
    vi.mocked(api.getPairingLock).mockResolvedValue(LOCK as never);
    vi.mocked(api.listPairingRequests).mockResolvedValue({ requests: [{ id: "r2", device_name: "Tablet", client_type: "gotg" }] } as never);
    openedFromNotice();
    expect(await screen.findByText(/That request is no longer waiting/)).toBeTruthy();
    expect(screen.getByText("Tablet")).toBeTruthy();
  });

  it("says who can answer when this screen cannot", async () => {
    vi.mocked(api.getPairingLock).mockResolvedValue({ ...LOCK, can_change: false } as never);
    openedFromNotice();
    expect(await screen.findByText(/The main member can do it on their own phone/)).toBeTruthy();
    expect(screen.queryByText(/no longer waiting/)).toBeNull();
  });

  it.each(["getPairingLock", "listPairingRequests"] as const)(
    "says the request could not be read when %s fails, not that it is gone",
    async (read) => {
      vi.mocked(api.getPairingLock).mockResolvedValue(LOCK as never);
      vi.mocked(api[read]).mockRejectedValue(new Error("offline"));
      openedFromNotice();
      expect(await screen.findByText(/could not be read from the Pond/)).toBeTruthy();
      expect(screen.queryByText(/no longer waiting/)).toBeNull();
    },
  );

  it("lists phones waiting to pair only on the main member's device, with Accept and Decline", async () => {
    vi.mocked(api.getPairingCode).mockResolvedValue(code("111111", null));
    vi.mocked(api.getPairingLock).mockResolvedValue({
      locked: true, enforced: true, owner_profile_id: "e", has_recovery_pin: false, owner_has_a_phone: true,
      min_pin_digits: 6, can_change: true,
    } as never);
    vi.mocked(api.listPairingRequests).mockResolvedValue({ requests: [{ id: "r1", device_name: "Arlene's S22", client_type: "gotg" }] } as never);
    vi.mocked(api.approvePairingRequest).mockResolvedValue(undefined as never);
    render(<Pairing />);
    expect(await screen.findByText("Arlene's S22")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /Accept/ }));
    await waitFor(() => expect(api.approvePairingRequest).toHaveBeenCalledWith("r1"));
  });

  it("shows no waiting list when nobody is asking", async () => {
    vi.mocked(api.getPairingCode).mockResolvedValue(code("111111", null));
    vi.mocked(api.getPairingLock).mockResolvedValue({
      locked: true, enforced: true, owner_profile_id: "e", has_recovery_pin: false, owner_has_a_phone: true,
      min_pin_digits: 6, can_change: true,
    } as never);
    render(<Pairing />);
    await screen.findByText(/A new phone waits/);
    expect(screen.queryByText("Phones asking to pair")).toBeNull();
  });
});
