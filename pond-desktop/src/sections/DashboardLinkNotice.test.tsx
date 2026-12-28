import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError, type DashboardLink, type DashboardLinkTold } from "../api/types";
import { api as pond } from "../api/PondApiClient";
import { __resetViewerForTests, followViewer } from "../hooks/useViewer";
import { DashboardLinkNotice, type DashboardLinkApi } from "./DashboardLinkNotice";

afterEach(cleanup);

const nobodys: DashboardLink = {
  device_id: "pond-desktop-c6fb8577",
  name: "Pond dashboard",
  device_type: "desktop",
  linked_to: null,
  pending: null,
  main_member: { id: "emmanuel", name: "Emmanuel" },
  has_recovery_pin: true,
  members: [
    { id: "emmanuel", name: "Emmanuel" },
    { id: "amina", name: "Amina" },
  ],
};
const waitingOn = (id: string, name: string): DashboardLink => ({
  ...nobodys,
  pending: { request_id: "r1", profile_id: id, name, expires_at: "x" },
});
const linkedTo = (id: string, name: string): DashboardLink => ({ ...nobodys, linked_to: { id, name }, members: [] });

const told = (delivery: DashboardLinkTold["delivery"] = "reached"): DashboardLinkTold[] => [
  { profile_id: "amina", name: "Amina", delivery },
  { profile_id: "emmanuel", name: "Emmanuel", delivery: "reached" },
];

/** Answers with each of `states` in turn, then the last one for good. */
function fakeApi(states: DashboardLink[], heard = told()) {
  let i = 0;
  return {
    dashboardLink: vi.fn(() => Promise.resolve(states[Math.min(i++, states.length - 1)])),
    requestDashboardLink: vi.fn((_id: string) =>
      Promise.resolve({ request_id: "r1", expires_at: "2026-12-17T01:10:00Z", told: heard }),
    ),
    linkDashboardWithPin: vi.fn((_id: string, _pin: string) => Promise.resolve()),
  } satisfies DashboardLinkApi;
}

const refusal = (status: number, body: { error: string } & Record<string, unknown>) =>
  new ApiError(status, body.error, undefined, body);

/** Ask to become Amina's, open the PIN field and type `pin` into it. */
async function askThenType(pin: string) {
  fireEvent.click(await screen.findByRole("button", { name: "Amina" }));
  fireEvent.click(await screen.findByRole("button", { name: "Use the pairing PIN instead" }));
  const field = screen.getByLabelText<HTMLInputElement>("This Pond's pairing PIN");
  fireEvent.change(field, { target: { value: pin } });
  return field;
}
const submit = () => fireEvent.click(screen.getByRole("button", { name: "Link this dashboard" }));

describe("DashboardLinkNotice", () => {
  it("says nothing on a dashboard that is already someone's", async () => {
    const api = fakeApi([linkedTo("emmanuel", "Emmanuel")]);
    const { container } = render(<DashboardLinkNotice api={api} onLinked={() => {}} />);
    await waitFor(() => expect(api.dashboardLink).toHaveBeenCalled());
    expect(container.innerHTML).toBe("");
  });

  it("asks the member chosen, names both who may accept, and reloads once one does", async () => {
    const onLinked = vi.fn();
    const api = fakeApi([nobodys, waitingOn("amina", "Amina"), linkedTo("amina", "Amina")]);
    render(<DashboardLinkNotice api={api} onLinked={onLinked} pollMs={10} />);
    fireEvent.click(await screen.findByRole("button", { name: "Amina" }));
    expect(await screen.findByText("Waiting for Emmanuel or Amina to accept, in Devices on their phone.")).toBeTruthy();
    expect(api.requestDashboardLink).toHaveBeenCalledWith("amina");
    await waitFor(() => expect(onLinked).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.queryByText(/Waiting for/)).toBeNull());
  });

  it("names the main member once when the dashboard would be theirs", async () => {
    render(<DashboardLinkNotice api={fakeApi([nobodys], [told()[1]])} onLinked={() => {}} />);
    fireEvent.click(await screen.findByRole("button", { name: "Emmanuel" }));
    expect(await screen.findByText("Waiting for Emmanuel to accept, in Devices on their phone.")).toBeTruthy();
  });

  it("says whose phone was not told, and why", async () => {
    render(<DashboardLinkNotice api={fakeApi([nobodys], told("failed"))} onLinked={() => {}} />);
    fireEvent.click(await screen.findByRole("button", { name: "Amina" }));
    expect(await screen.findByText(/^Amina's phone could not be told\./)).toBeTruthy();
    expect(screen.queryByText(/^Emmanuel's phone could not be told\./)).toBeNull();
    cleanup();
    render(<DashboardLinkNotice api={fakeApi([nobodys], told("no_phone"))} onLinked={() => {}} />);
    fireEvent.click(await screen.findByRole("button", { name: "Amina" }));
    expect(await screen.findByText("Amina has no phone paired with this Pond to accept on.")).toBeTruthy();
  });

  it("offers the members again when the request is declined or lapses", async () => {
    const api = fakeApi([nobodys]);
    render(<DashboardLinkNotice api={api} onLinked={() => {}} pollMs={10} />);
    const emmanuel = await screen.findByRole("button", { name: "Emmanuel" });
    await act(async () => {
      fireEvent.click(emmanuel);
    });
    expect(await screen.findByText(/^That was declined, or nobody answered/)).toBeTruthy();
  });

  it("after a reload still waits, and notices the answer", async () => {
    const onLinked = vi.fn();
    const api = fakeApi([waitingOn("amina", "Amina"), linkedTo("amina", "Amina")]);
    render(<DashboardLinkNotice api={api} onLinked={onLinked} pollMs={10} />);
    await waitFor(() => expect(onLinked).toHaveBeenCalledTimes(1));
  });
});

describe("what was read as a visitor", () => {
  const changed = vi.fn();
  let stop = () => {};
  beforeEach(() => {
    __resetViewerForTests();
    changed.mockClear();
    vi.spyOn(pond, "deviceSelf").mockResolvedValue({ device_id: "d1", profile: null, role: "member" });
    stop = followViewer(changed);
  });
  afterEach(() => {
    stop();
    vi.restoreAllMocks();
  });

  it("is read again once a phone accepts", async () => {
    render(<DashboardLinkNotice api={fakeApi([nobodys, linkedTo("amina", "Amina")])} onLinked={() => {}} pollMs={10} />);
    fireEvent.click(await screen.findByRole("button", { name: "Amina" }));
    await waitFor(() => expect(changed).toHaveBeenCalledTimes(1));
  });

  it("is read again once the PIN is taken", async () => {
    render(<DashboardLinkNotice api={fakeApi([nobodys, linkedTo("amina", "Amina")])} onLinked={() => {}} />);
    await askThenType("246810");
    expect(changed).not.toHaveBeenCalled();
    submit();
    await waitFor(() => expect(changed).toHaveBeenCalledTimes(1));
  });

  it("is read again when the answer came while another page was up, and only that once", async () => {
    render(<DashboardLinkNotice api={fakeApi([waitingOn("amina", "Amina")])} onLinked={() => {}} />);
    await screen.findByText(/^Waiting for/);
    cleanup();
    for (let visit = 0; visit < 2; visit += 1) {
      const api = fakeApi([linkedTo("amina", "Amina")]);
      render(<DashboardLinkNotice api={api} onLinked={() => {}} />);
      await act(async () => {});
      expect(api.dashboardLink).toHaveBeenCalledTimes(1);
      cleanup();
    }
    expect(pond.deviceSelf).toHaveBeenCalledTimes(1);
    expect(changed).toHaveBeenCalledTimes(1);
  });
});

describe("the pairing PIN instead of an answer", () => {
  it("links the dashboard to the member chosen", async () => {
    const onLinked = vi.fn();
    const api = fakeApi([nobodys, linkedTo("amina", "Amina")]);
    render(<DashboardLinkNotice api={api} onLinked={onLinked} />);
    const field = await askThenType("24 68-10");
    expect(field.type).toBe("password");
    expect(field.inputMode).toBe("numeric");
    expect(field.autocomplete).toBe("off");
    submit();
    await waitFor(() => expect(onLinked).toHaveBeenCalledTimes(1));
    expect(api.linkDashboardWithPin).toHaveBeenCalledWith("amina", "246810");
  });

  it("is not sent while too short", async () => {
    const api = fakeApi([nobodys]);
    render(<DashboardLinkNotice api={api} onLinked={() => {}} />);
    const field = await askThenType("24681");
    fireEvent.submit(field.form!);
    expect(api.linkDashboardWithPin).not.toHaveBeenCalled();
  });

  it("says how many tries are left, clears the field, and never logs what was typed", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const api = fakeApi([nobodys]);
    api.linkDashboardWithPin.mockRejectedValue(refusal(403, { error: "wrong_pin", tries_left: 3 }));
    render(<DashboardLinkNotice api={api} onLinked={() => {}} />);
    const field = await askThenType("135790");
    submit();
    expect((await screen.findByRole("alert")).textContent).toBe("That PIN did not match. 3 tries left.");
    expect(field.value).toBe("");
    expect(JSON.stringify(warn.mock.calls)).not.toContain("135790");
    warn.mockRestore();
  });

  it("holds the button through the pond's wait, then lets the PIN be typed again", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const api = fakeApi([nobodys]);
    api.linkDashboardWithPin.mockRejectedValue(refusal(429, { error: "pin_cooling", retry_after_secs: 1 }));
    render(<DashboardLinkNotice api={api} onLinked={() => {}} />);
    const field = await askThenType("135790");
    submit();
    expect(await screen.findByText("Too many wrong PINs. Try again in 1 second.")).toBeTruthy();
    fireEvent.change(field, { target: { value: "246810" } });
    const button = screen.getByRole<HTMLButtonElement>("button", { name: "Link this dashboard" });
    expect(button.disabled).toBe(true);
    await waitFor(() => expect(button.disabled).toBe(false), { timeout: 3000 });
    expect(screen.queryByText(/Too many wrong PINs/)).toBeNull();
    vi.restoreAllMocks();
  });

  it("says who can set one, and where, when the pond has none", async () => {
    render(<DashboardLinkNotice api={fakeApi([{ ...nobodys, has_recovery_pin: false }])} onLinked={() => {}} />);
    fireEvent.click(await screen.findByRole("button", { name: "Amina" }));
    expect(await screen.findByText(/^No pairing PIN is set on this Pond\. Emmanuel can set one on their phone/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Use the pairing PIN instead" })).toBeNull();
  });

  it("reads the link again when the PIN was removed meanwhile", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const api = fakeApi([nobodys, { ...waitingOn("amina", "Amina"), has_recovery_pin: false }]);
    api.linkDashboardWithPin.mockRejectedValue(refusal(409, { error: "no_recovery_pin" }));
    render(<DashboardLinkNotice api={api} onLinked={() => {}} />);
    await askThenType("246810");
    submit();
    expect(await screen.findByText(/^No pairing PIN is set on this Pond\./)).toBeTruthy();
    vi.restoreAllMocks();
  });

  it("is not offered on a pond with no main member for it to speak for", async () => {
    render(<DashboardLinkNotice api={fakeApi([{ ...nobodys, main_member: null }], [told()[0]])} onLinked={() => {}} />);
    fireEvent.click(await screen.findByRole("button", { name: "Amina" }));
    expect(await screen.findByText("Waiting for Amina to accept, in Devices on their phone.")).toBeTruthy();
    expect(screen.queryByText(/pairing PIN/)).toBeNull();
  });
});
