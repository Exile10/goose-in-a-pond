import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import { DeviceCard } from "./DeviceCard";

afterEach(cleanup);

describe("the devices card in chat", () => {
  it("does not count a closed dashboard as offline, and says it is not open", () => {
    const { container } = render(
      <DeviceCard
        toolName="giap-device__list_devices"
        variant="normal"
        data={{
          devices: [
            { name: "Pond dashboard", is_online: false, device_type: "desktop" },
            { name: "Smart TV", is_online: false, device_type: "tv" },
            { name: "Emmanuel's A57", is_online: true, device_type: "gotg" },
          ],
        }}
      />,
    );

    expect(screen.getByText("1 offline")).toBeTruthy();
    const titles = Array.from(container.querySelectorAll(".ui-device__dot")).map((d) => d.getAttribute("title"));
    expect(titles).toEqual(["Not open", "Offline", "Online"]);
    // A card from before the pond sent times shows the state alone.
    expect(container.textContent).not.toMatch(/Last|Never/);
  });

  it("says when each offline device was last heard from, and nothing of one that is online", () => {
    const seen = new Date(Date.now() - 3 * 3_600_000 - 60_000).toISOString();
    const registered_at = "2026-12-01T12:00:00Z";
    render(
      <DeviceCard
        toolName="giap-device__list_registered_devices"
        variant="compact"
        data={{
          devices: [
            { name: "Pond dashboard", is_online: false, device_type: "desktop", last_seen: seen, registered_at },
            { name: "Front door", is_online: false, device_type: "lock", last_seen: seen, registered_at },
            { name: "Lamp", is_online: true, device_type: "light", last_seen: seen, registered_at },
          ],
        }}
      />,
    );

    expect(screen.getByText("Last open 3h ago")).toBeTruthy();
    expect(screen.getByText("Last seen 3h ago").getAttribute("title")).toBe(
      new Date(seen).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" }),
    );
    expect(screen.getAllByText(/^Last /)).toHaveLength(2);
  });
});
