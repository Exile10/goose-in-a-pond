import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";

vi.mock("../api/PondApiClient", () => ({
  api: {
    listMemories: vi.fn(), getSettings: vi.fn(), getExtractionStatus: vi.fn(), getContextIndexHealth: vi.fn(),
  },
}));

import { Memory } from "./Memory";
import { api } from "../api/PondApiClient";
import { ConfirmProvider } from "../components/shared";

afterEach(cleanup);

it("says there are no memories only once the list was read", async () => {
  vi.mocked(api.getSettings).mockResolvedValue({} as never);
  vi.mocked(api.getExtractionStatus).mockRejectedValue(new Error("no such route"));
  vi.mocked(api.getContextIndexHealth).mockRejectedValue(new Error("offline"));
  vi.mocked(api.listMemories).mockRejectedValue(new Error("the pond is asleep"));
  render(<ConfirmProvider><Memory /></ConfirmProvider>);
  expect(await screen.findByText(/the pond is asleep/)).toBeTruthy();
  expect(screen.queryByText("No memories yet")).toBeNull();
  expect(screen.queryByText("0 memories")).toBeNull();

  vi.mocked(api.listMemories).mockResolvedValue([]);
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  expect(await screen.findByText("No memories yet")).toBeTruthy();
  expect(screen.getByText("0 memories")).toBeTruthy();
});
