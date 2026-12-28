import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";

vi.mock("../api/PondApiClient", () => ({
  api: { listMemories: vi.fn(), getContextIndexHealth: vi.fn() },
}));
vi.mock("../state/useAppContext", () => ({ useAppState: () => ({ sessionId: null }) }));

import { Context } from "./Context";
import { api } from "../api/PondApiClient";

afterEach(cleanup);

it("says nothing is kept only once the memories were read", async () => {
  vi.mocked(api.getContextIndexHealth).mockRejectedValue(new Error("offline"));
  vi.mocked(api.listMemories).mockRejectedValue(new Error("the pond is asleep"));
  render(<Context />);
  expect(await screen.findByText("the pond is asleep")).toBeTruthy();
  expect(screen.getByText("What Goose remembers could not be read.")).toBeTruthy();
  expect(screen.queryByText(/Nothing kept yet/)).toBeNull();

  vi.mocked(api.listMemories).mockResolvedValue([]);
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  expect(await screen.findByText("Nothing kept yet.")).toBeTruthy();
});
