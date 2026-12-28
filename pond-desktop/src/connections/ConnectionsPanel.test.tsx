import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";

vi.mock("../api/PondApiClient", () => ({
  api: { listContextSources: vi.fn(), syncContextSources: vi.fn() },
}));

import { ConnectionsPanel } from "./ConnectionsPanel";
import { api } from "../api/PondApiClient";

afterEach(cleanup);

it("says none are connected only once the accounts were read", async () => {
  vi.mocked(api.listContextSources).mockRejectedValue(new Error("the pond is asleep"));
  vi.mocked(api.syncContextSources).mockResolvedValue({
    sources: 1, ingested: 0, failed: 0, needs_reauth: 0, paused: 0, per_source: [],
  } as never);
  render(<ConnectionsPanel sessionId={null} />);
  expect(await screen.findByText("the pond is asleep")).toBeTruthy();
  expect(screen.queryByText("No accounts connected yet.")).toBeNull();

  vi.mocked(api.listContextSources).mockResolvedValue({ sources: [] } as never);
  fireEvent.click(screen.getByRole("button", { name: "Check now" }));
  expect(await screen.findByText("No accounts connected yet.")).toBeTruthy();
  expect(screen.queryByText("the pond is asleep")).toBeNull();
});
