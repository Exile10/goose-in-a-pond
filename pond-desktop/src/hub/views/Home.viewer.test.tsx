// Both ways into Home start over when this browser becomes someone else's; when the pond only says who is
// looking, what is open stays and each card reads again.

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DeviceSelf } from "../../api/types";

/** Every route refuses unless a test answers it. */
const answers = vi.hoisted(() => new Map<string, unknown>());
vi.mock("../../api/PondApiClient", () => ({
  api: new Proxy({}, {
    get: (_api, route: string) => async () => {
      if (!answers.has(route)) throw new Error(`no answer to ${route}`);
      return answers.get(route);
    },
  }),
}));
vi.mock("../../state/useAppContext", () => ({
  useAppState: () => ({ serverOnline: true, sessionId: "s1" }),
  useAppDispatch: () => vi.fn(),
}));

import { reportOf } from "../../agents/prefillFixtures";
import { __resetViewerForTests, readViewer, viewerTurn } from "../../hooks/useViewer";
import { ideaCard } from "../../mygoose/myGooseFixtures";
import { Dashboard } from "../../sections/Dashboard";
import { __resetLayoutCache } from "../state/dashboardLayout";
import { __resetHubDataForTests, refreshHomeData } from "../state/hubDataStore";
import { HomeView } from "./Home";

const seenAs = async (role: DeviceSelf["role"]) => {
  answers.set("deviceSelf", { device_id: "d1", profile: null, role });
  await act(readViewer);
  await act(async () => {});
};

/** By an element's whole text, which may be in parts. */
const matches = (text: RegExp) => (_own: string, el: Element | null) =>
  !!el && text.test(el.textContent ?? "") && ![...el.children].some((child) => text.test(child.textContent ?? ""));

beforeEach(() => {
  // Noon, so that something is still due before midnight.
  vi.useFakeTimers({ toFake: ["Date"], now: new Date(2026, 11, 28, 12) });
  vi.spyOn(console, "warn").mockImplementation(() => {});
  localStorage.clear();
  answers.clear();
  __resetViewerForTests();
  __resetHubDataForTests();
  __resetLayoutCache();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it.each([["the dashboard", <Dashboard />], ["the hub", <HomeView />]])(
  "takes a member's routine off Home in %s once they are made a guest, and keeps what is being typed",
  async (_where, home) => {
    answers.set("listSchedules", [
      { id: "s", name: "Ring the clinic", enabled: true, next_run: new Date(2026, 11, 28, 20).toISOString() },
    ]);
    await seenAs("member");
    render(home);
    expect(await screen.findAllByText(/Ring the clinic/)).not.toHaveLength(0);
    const box = () => screen.getByLabelText<HTMLTextAreaElement>("Ask me, or tell me what to run");
    fireEvent.change(box(), { target: { value: "half a thought" } });

    answers.set("listSchedules", []);
    await seenAs("guest");
    expect(screen.queryByText(/Ring the clinic/)).toBeNull();
    expect(box().value).toBe("half a thought");
  },
);

describe("once the pond says who is looking, after it could not at first", () => {
  beforeEach(async () => {
    answers.delete("deviceSelf");
    await readViewer();
    answers.set("listRooms", []);
    answers.set("getSettings", {});
  });

  it.each([["the dashboard", <Dashboard />], ["the hub", <HomeView />]])(
    "keeps the focus and the arranging in %s",
    async (_where, home) => {
      render(home);
      const box = screen.getByLabelText<HTMLTextAreaElement>("Ask me, or tell me what to run");
      fireEvent.click(screen.getByRole("button", { name: "Arrange" }));
      expect(screen.getByRole("dialog", { name: "Arrange Home" })).toBeTruthy();
      box.focus();
      await seenAs("member");
      expect(viewerTurn()).toBe(1);
      expect(screen.getByLabelText("Ask me, or tell me what to run")).toBe(box);
      expect(document.activeElement).toBe(box);
      expect(screen.getByRole("button", { name: "Done arranging" })).toBeTruthy();
      expect(screen.getByRole("dialog", { name: "Arrange Home" })).toBeTruthy();
    },
  );

  const device = { id: "d", name: "Porch Lamp", device_type: "light", capabilities: ["power"], is_online: true };
  it.each<[string, string, unknown, unknown, RegExp]>([
    ["the rest of the day", "listSchedules", [], [
      { id: "s", name: "Ring the clinic", enabled: true, next_run: new Date(2026, 11, 28, 20).toISOString() },
    ], /^Ring the clinic$/],
    ["the routine alert", "listSchedules", [], [
      { id: "s", name: "Ring the clinic", enabled: true, next_run: new Date(2026, 11, 28, 20).toISOString() },
    ], /^Ring the clinic runs at/],
    ["the device alert", "listDevices", [], [{ ...device, is_online: false, last_seen: "2026-12-28T06:00:00Z" }], /^Porch Lamp hasn't checked in/],
    ["the devices", "listDevices", [], [device], /^Porch Lamp$/],
    ["what a device says of itself", "invokeTool", undefined, { content: "power: on" }, /^On$/],
    ["remote access", "remoteStatus", undefined, { state: "Running" }, /^Reachable away from home$/],
    ["the recovery requests", "remoteRecoveryRequests", [], [{ approved: false }], /^1 recovery request waiting$/],
    ["the prompts under the box", "listSuggestions", { suggestions: [] }, {
      suggestions: [{ id: "q", prompt: "Any post today?", because: "Mail is connected" }],
    }, /^Try: Any post today\?$/],
    ["the prompts to ask", "listSuggestions", { suggestions: [] }, {
      suggestions: [{ id: "q", prompt: "Any post today?", because: "Mail is connected" }],
    }, /^Any post today\?$/],
    ["the suggestions waiting", "listProposals", { proposals: [] }, {
      proposals: [{ id: "p", summary: "Water the plants", rationale: "", created_at: "" }],
    }, /^Water the plants$/],
    ["the idea cards", "listIdeaCards", { cards: [], set: { state: "ready", made_at: null } }, {
      cards: [ideaCard({ title: "Walk in Karura" })], set: { state: "ready", made_at: null },
    }, /^Walk in Karura$/],
    ["the questions", "listQuestionBatches", [], [
      { id: "b", purpose: "chat", anchor_id: null, title: "About the trip", questions: [
        { id: "q", header: "Food", text: "What do you eat?", options: [{ label: "Fish", description: "" }], multi: false },
      ] },
    ], /About the trip/],
    ["the agents to turn on", "listAgentSuggestions", [], [
      { template: "t", title: "Bin day", description: "", why: "", needs: [], activations_summary: "" },
    ], /^Bin day$/],
    ["the agents being built", "getAgentPrefills", undefined, reportOf([], { active: true, current: "bins", total: 1 }), /[Bb]ins/],
  ])("reads %s again", async (what, route, before, after, shown) => {
    localStorage.setItem("giap-dashboard-layout", JSON.stringify({
      version: 2, pages: [[{ id: "devices", size: "l" }, { id: "tonight", size: "s" }, { id: "remoteAccess", size: "s" }]],
    }));
    __resetLayoutCache();
    answers.set("listAnchors", []);
    if (route === "remoteRecoveryRequests") answers.set("remoteStatus", { state: "Running" });
    if (route === "invokeTool") answers.set("listDevices", [device]);
    if (before !== undefined) answers.set(route, before);
    await refreshHomeData();
    render(<HomeView />);
    await act(async () => {});
    expect(screen.queryByText(matches(shown)), what).toBeNull();
    answers.set(route, after);
    await seenAs("member");
    expect(await screen.findByText(matches(shown)), what).toBeTruthy();
  });
});
