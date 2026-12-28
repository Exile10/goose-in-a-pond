import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { act, render, renderHook, screen, fireEvent, cleanup, waitFor } from "@testing-library/react";

vi.mock("../../../api/PondApiClient", () => ({
  api: {
    getSettings: vi.fn(),
    updateSettings: vi.fn(),
    listSessions: vi.fn(),
    deleteSession: vi.fn(),
    deviceSelf: vi.fn(),
    answerFeedback: vi.fn(),
    deleteAnswerFeedback: vi.fn(),
    getSessionMessages: vi.fn(),
  },
}));

import { PrivacyDetail } from "./Privacy";
import { api } from "../../../api/PondApiClient";
import { ApiError } from "../../../api/types";
import { __resetChatRunForTests, getChatRun, openSession } from "../../../state/chatRunStore";
import { assistantRow, userRow } from "../../../test-support/keptRows";
import { __resetViewerForTests, useViewer, viewerMayHaveChanged } from "../../../hooks/useViewer";

async function renderPrivacy(go: (route: string) => void = () => {}) {
  render(<PrivacyDetail go={go} />);
  await waitFor(() => expect(api.listSessions).toHaveBeenCalled());
  await screen.findByText("Bluetooth and pairing");
}

afterEach(cleanup);
beforeEach(() => {
  vi.clearAllMocks();
  __resetViewerForTests();
  __resetChatRunForTests();
  vi.mocked(api.listSessions).mockResolvedValue([] as never);
  vi.mocked(api.getSettings).mockResolvedValue({} as never);
  vi.mocked(api.answerFeedback).mockResolvedValue({ votes: 0, tool_outcomes: 0 });
  vi.mocked(api.updateSettings).mockImplementation(async (patch) => patch as never);
});

describe("Hub privacy: Bluetooth and pairing", () => {
  it("points to Connections instead of holding the two switches", async () => {
    await renderPrivacy();
    expect(screen.queryByRole("button", { name: "Say pairing codes aloud" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Set up over Bluetooth" })).toBeNull();
    expect(screen.getByText(/are under Connections/)).toBeTruthy();
  });

  it("opens Connections from the pointer", async () => {
    const go = vi.fn();
    await renderPrivacy(go);
    fireEvent.click(screen.getByRole("button", { name: "Open Connections" }));
    expect(go).toHaveBeenCalledWith("network");
  });
});

describe("Hub privacy: ratings and tool results", () => {
  const TITLE = "Your ratings and tool results";
  const deleteButton = () => screen.getByRole<HTMLButtonElement>("button", { name: "Delete your ratings and tool results" });

  it("counts them, and deletes them only once confirmed", async () => {
    vi.mocked(api.answerFeedback).mockResolvedValue({ votes: 1, tool_outcomes: 12 });
    await renderPrivacy();
    expect(await screen.findByText(/^1 rating · 12 tool results\./)).toBeTruthy();

    fireEvent.click(deleteButton());
    expect(api.deleteAnswerFeedback).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(api.deleteAnswerFeedback).not.toHaveBeenCalled();

    vi.mocked(api.deleteAnswerFeedback).mockResolvedValue({ votes: 1, tool_outcomes: 12 });
    vi.mocked(api.answerFeedback).mockResolvedValue({ votes: 0, tool_outcomes: 0 });
    fireEvent.click(deleteButton());
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Confirm delete ratings and tool results" }));
    });
    expect(api.deleteAnswerFeedback).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("status").textContent).toBe("Deleted 1 rating and 12 tool results.");
    expect(screen.getByText(/^0 ratings · 0 tool results\./)).toBeTruthy();
    expect(deleteButton().disabled).toBe(true);
  });

  it("says when they were not deleted, and keeps the counts", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    vi.mocked(api.answerFeedback).mockResolvedValue({ votes: 2, tool_outcomes: 0 });
    vi.mocked(api.deleteAnswerFeedback).mockRejectedValue(new ApiError(500, "down"));
    await renderPrivacy();
    await screen.findByText(/^2 ratings/);
    fireEvent.click(deleteButton());
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Confirm delete ratings and tool results" }));
    });
    expect(screen.getByRole("status").textContent).toMatch(/were not deleted/);
    expect(screen.getByText(/^2 ratings/)).toBeTruthy();
  });

  it.each([
    ["clears the thumbs in the open conversation once they are deleted", true, null],
    ["leaves the thumbs as they were when they could not be deleted", false, true],
  ])("%s", async (_, deleted, liked) => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    vi.mocked(api.getSessionMessages).mockResolvedValue([userRow(), assistantRow({ liked: true })]);
    await openSession("sess-1");
    vi.mocked(api.answerFeedback).mockResolvedValue({ votes: 1, tool_outcomes: 0 });
    if (deleted) vi.mocked(api.deleteAnswerFeedback).mockResolvedValue({ votes: 1, tool_outcomes: 0 });
    else vi.mocked(api.deleteAnswerFeedback).mockRejectedValue(new ApiError(500, "down"));
    await renderPrivacy();
    await screen.findByText(/^1 rating/);
    fireEvent.click(deleteButton());
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Confirm delete ratings and tool results" }));
    });
    expect(api.deleteAnswerFeedback).toHaveBeenCalledTimes(1);
    expect(getChatRun().messages[1].liked).toBe(liked);
  });

  it.each([[404, "an older pond"], [409, "a screen linked to no member"]])("hides the row on %i, from %s", async (status) => {
    vi.mocked(api.answerFeedback).mockRejectedValue(new ApiError(status, "no"));
    await renderPrivacy();
    await waitFor(() => expect(screen.queryByText(TITLE)).toBeNull());
  });

  it("keeps the row, and says so, when the counts could not be read", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.mocked(api.answerFeedback).mockRejectedValue(new ApiError(500, "down"));
    await renderPrivacy();
    expect(await screen.findByText(/could not be read/)).toBeTruthy();
    expect(screen.getByText(TITLE)).toBeTruthy();
    expect(deleteButton().disabled).toBe(true);
  });

  it("counts again after the conversations are cleared, since ratings go with them", async () => {
    vi.mocked(api.listSessions).mockResolvedValue([{ id: "s1" }] as never);
    vi.mocked(api.answerFeedback).mockResolvedValueOnce({ votes: 3, tool_outcomes: 0 });
    await renderPrivacy();
    await screen.findByText(/^3 ratings/);
    fireEvent.click(await screen.findByRole("button", { name: "Clear all conversation history" }));
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Confirm clear conversations" })); });
    expect(await screen.findByText(/^0 ratings/)).toBeTruthy();
  });

  it("drops one member's counts when this browser becomes someone else's", async () => {
    vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: { id: "ada" }, role: "owner" } as never);
    vi.mocked(api.answerFeedback).mockResolvedValue({ votes: 7, tool_outcomes: 0 });
    // As AppContext does.
    renderHook(() => useViewer());
    await renderPrivacy();
    await screen.findByText(/^7 ratings/);
    vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: { id: "grace" }, role: "member" } as never);
    vi.mocked(api.answerFeedback).mockReturnValue(new Promise(() => {}));
    await act(async () => viewerMayHaveChanged());
    expect(screen.queryByText(/^7 ratings/)).toBeNull();
  });
});
