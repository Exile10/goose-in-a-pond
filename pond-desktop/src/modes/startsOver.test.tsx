// What is on screen belongs to whoever this browser was linked to. Both shells start their pages
// over for someone who may not have it, while a visitor who becomes a member keeps what they were
// doing: these run the real pages in the real shells.

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ChatEvent, DeviceSelf, HouseholdNotice, PromptTemplate, Schedule, UserSkill } from "../api/types";

/** Every route refuses unless a test answers it; the live streams stay open and quiet. */
const answers = vi.hoisted(() => new Map<string, ReturnType<typeof vi.fn>>());
vi.mock("../api/PondApiClient", () => ({
  defaultServerUrl: () => "http://pond.test",
  api: new Proxy({}, {
    get: (_api, route: string) => {
      if (!answers.has(route)) answers.set(route, vi.fn(async () => { throw new Error(`no answer to ${route}`); }));
      return answers.get(route);
    },
  }),
}));
vi.mock("../shell", () => ({ invoke: vi.fn(), listen: vi.fn(), isDesktopShell: () => false }));

import type { GuiSection } from "../desktopState";
import { ConfirmProvider } from "../components/shared";
import { __resetViewerForTests } from "../hooks/useViewer";
import { __resetHubDataForTests, refreshHomeData } from "../hub/state/hubDataStore";
import { AppContextProvider } from "../state/AppContext";
import { __resetChatRunForTests } from "../state/chatRunStore";
import { useAppDispatch } from "../state/useAppContext";
import { GuiMode } from "./GuiMode";

function answer(route: string, value: unknown) {
  answers.set(route, vi.fn(async () => value));
}

async function* quiet(_id: unknown, signal: AbortSignal): AsyncGenerator<never> {
  await new Promise<void>((resolve) => signal.addEventListener("abort", () => resolve(), { once: true }));
}

const as = (role: DeviceSelf["role"]) => answer("deviceSelf", { device_id: "d1", profile: null, role });

let dispatch: ReturnType<typeof useAppDispatch>;
function Dispatch() {
  dispatch = useAppDispatch();
  return null;
}

async function open(section: GuiSection) {
  render(
    <ConfirmProvider>
      <AppContextProvider><Dispatch /><GuiMode /></AppContextProvider>
    </ConfirmProvider>,
  );
  // Not every section is one a reload comes back to.
  act(() => dispatch({ type: "SET_SECTION", payload: section }));
  await act(async () => {});
}

/** The pond is asked again on focus. */
async function focus() {
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
  await act(async () => {});
}

beforeEach(() => {
  localStorage.clear();
  answers.clear();
  __resetViewerForTests();
  __resetHubDataForTests();
  vi.spyOn(console, "warn").mockImplementation(() => {});
  as("member");
  answers.set("streamNotifications", vi.fn(quiet));
  answers.set("streamScheduleEvents", vi.fn((signal: AbortSignal) => quiet(null, signal)));
  answers.set("onSignInRequired", vi.fn(() => () => {}));
  answer("getOnboardingStatus", { onboarded: true });
  answer("getSettings", { user_name: "", prompt_style: "balanced" });
  for (const route of ["listSessions", "listTools", "listRecipes", "listSchedules", "listDevices", "listRooms",
    "listModels", "getAllRecentRuns"]) answer(route, []);
  answer("listProfiles", { profiles: [] });
  answer("notificationHistory", { device_id: "d1", notifications: [] });
});
afterEach(() => {
  cleanup();
  __resetChatRunForTests();
  vi.restoreAllMocks();
});

const BINS = { id: "s1", name: "Bins", description: "When asked about the bins", icon: "home", content: "", active: true } as UserSkill;

describe("a page read for a visitor, once the browser is a member's", () => {
  beforeEach(() => as("guest"));

  const refuse = (route: string) => answers.set(route, vi.fn(async () => { throw new Error("offline"); }));
  const KEPT = {
    id: "s1", name: "Morning", cron: "0 0 7 * * *", prompt: "", enabled: true, made_by: null,
    kind: { type: "agent_prompt", prompt: "" },
  } as Schedule;
  const HELD_BACK = [
    { section: "skills", route: "listSkills", kept: BINS, told: { ...BINS, content: "Green bin on Mondays." },
      edit: "Edit Bins", name: "Skill name", text: "Instructions", create: /Add Skill/ },
    { section: "schedules", route: "listSchedules", kept: KEPT, told: { ...KEPT, prompt: "Green bin on Mondays." },
      edit: "Edit schedule", name: "Schedule name", text: "Schedule prompt", create: /New Schedule/ },
  ] as const;

  it.each(HELD_BACK)("closes an edit in $section of a text that was held back, and opens it again with the text", async ({ section, route, kept, told, edit, name, text }) => {
    answer(route, [kept]);
    await open(section);
    fireEvent.click(await screen.findByRole("button", { name: edit }));
    expect(screen.getByLabelText(name)).toBeTruthy();
    as("member");
    answer(route, [told]);
    await focus();
    expect(screen.queryByLabelText(name)).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: edit }));
    expect(screen.getByLabelText<HTMLTextAreaElement>(text).value).toBe("Green bin on Mondays.");
  });

  describe("when the pond could not say at first who this was", () => {
    beforeEach(() => refuse("deviceSelf"));

    it.each(HELD_BACK)("reads $section again, so an edit opens with the text", async ({ section, route, kept, told, edit, text }) => {
      answer(route, [kept]);
      await open(section);
      await screen.findByRole("button", { name: edit });
      as("member");
      answer(route, [told]);
      await focus();
      fireEvent.click(await screen.findByRole("button", { name: edit }));
      expect(screen.getByLabelText<HTMLTextAreaElement>(text).value).toBe("Green bin on Mondays.");
    });

    it("reads the settings again", async () => {
      await open("settings");
      as("member");
      answer("getSettings", { user_name: "Liz" });
      await focus();
      fireEvent.click(screen.getByRole("button", { name: /^Account & Home/ }));
      expect(screen.getByLabelText<HTMLInputElement>("Your name").value).toBe("Liz");
    });

    it("reads the name on the hub's Account page again", async () => {
      localStorage.setItem("goosehub_route", "account");
      await open("hub");
      as("member");
      answer("getSettings", { user_name: "Liz" });
      await focus();
      expect(screen.getByTestId("acct-hero-name").textContent).toBe("Liz");
    });
  });

  it.each(HELD_BACK)("offers no blank to fill in from $section while they cannot be read again", async ({ section, route, kept, told, edit, name }) => {
    answer(route, [kept]);
    await open(section);
    fireEvent.click(await screen.findByRole("button", { name: edit }));
    as("member");
    refuse(route);
    await focus();
    expect(screen.queryByLabelText(name)).toBeNull();
    expect(screen.queryByRole("button", { name: edit })).toBeNull();
    expect(screen.queryByText(/^No (skills|schedules) yet/)).toBeNull();

    answer(route, [told]);
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("button", { name: edit })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
  });

  it.each(HELD_BACK)("does not take a visitor's late answer in $section for theirs", async ({ section, route, kept, told, edit, text }) => {
    let late: (list: unknown) => void = () => {};
    answers.set(route, vi.fn(() => new Promise((resolve) => { late = resolve; })));
    await open(section);
    as("member");
    answer(route, [told]);
    await focus();
    await act(async () => late([kept]));
    fireEvent.click(await screen.findByRole("button", { name: edit }));
    expect(screen.getByLabelText<HTMLTextAreaElement>(text).value).toBe("Green bin on Mondays.");
  });

  it.each(HELD_BACK)("keeps a new one being written in $section", async ({ section, route, name, create }) => {
    answer(route, []);
    await open(section);
    fireEvent.click(screen.getAllByRole("button", { name: create })[0]);
    fireEvent.change(screen.getByLabelText(name), { target: { value: "Rubbish" } });
    as("member");
    await focus();
    expect(screen.getByLabelText<HTMLInputElement>(name).value).toBe("Rubbish");
  });

  it("offers no setting to fill in until the settings are read again, and keeps the draft", async () => {
    answer("getSettings", { user_name: "", home_name: "" });
    await open("settings");
    fireEvent.click(screen.getByRole("button", { name: /^Account & Home/ }));
    fireEvent.change(screen.getByLabelText("Home name"), { target: { value: "The Pond" } });
    as("member");
    refuse("getSettings");
    await focus();
    expect(screen.queryByLabelText("Your name")).toBeNull();
    expect(screen.getByRole<HTMLButtonElement>("button", { name: /^Save/ }).disabled).toBe(true);

    answer("getSettings", { user_name: "Liz", home_name: "" });
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect((await screen.findByLabelText<HTMLInputElement>("Your name")).value).toBe("Liz");
    expect(screen.getByLabelText<HTMLInputElement>("Home name").value).toBe("The Pond");
    expect(screen.getByRole<HTMLButtonElement>("button", { name: /^Save/ }).disabled).toBe(false);
  });

  it("does not take the settings a visitor was sent late for theirs", async () => {
    let late: (settings: unknown) => void = () => {};
    answers.set("getSettings", vi.fn(() => new Promise((resolve) => { late = resolve; })));
    await open("settings");
    as("member");
    answer("getSettings", { user_name: "Liz" });
    await focus();
    await act(async () => late({ user_name: "" }));
    fireEvent.click(screen.getByRole("button", { name: /^Account & Home/ }));
    expect(screen.getByLabelText<HTMLInputElement>("Your name").value).toBe("Liz");
  });

  it("offers no name to fill in on the hub's Account page while it cannot be read again", async () => {
    localStorage.setItem("goosehub_route", "account");
    await open("hub");
    as("member");
    refuse("getSettings");
    await focus();
    expect(screen.getByTestId("acct-hero-name").textContent).toMatch(/^Could not check/);
    expect(screen.queryByText("Your name")).toBeNull();
  });

  it("keeps the visitor's draft of a setting, but not over a value that was held back", async () => {
    answer("getSettings", { user_name: "", home_name: "", weather_location_name: "" });
    await open("settings");
    fireEvent.click(screen.getByRole("button", { name: /^Account & Home/ }));
    fireEvent.change(screen.getByLabelText("Location"), { target: { value: "Mombasa" } });
    fireEvent.change(screen.getByLabelText("Home name"), { target: { value: "The Pond" } });
    as("member");
    answer("getSettings", { user_name: "Liz", home_name: "", weather_location_name: "Nairobi" });
    await focus();
    expect(screen.getByLabelText<HTMLInputElement>("Home name").value).toBe("The Pond");
    expect(screen.getByLabelText<HTMLInputElement>("Your name").value).toBe("Liz");
    expect(screen.getByLabelText<HTMLInputElement>("Location").value).toBe("Nairobi");
  });

  it("lists the other people's agents and recipes", async () => {
    await open("recipes");
    expect(await screen.findByText(/any recipes other people here made/)).toBeTruthy();
    as("member");
    answer("listRecipes", [{ id: "r1", name: "daily", title: "Daily summary", description: "", yaml: 'prompt: "Sum up"\n', active: true }]);
    await focus();
    expect(await screen.findByText("Daily summary")).toBeTruthy();
    expect(screen.queryByText(/other people here made/)).toBeNull();
  });

  it("keeps the agent they are building", async () => {
    await open("recipes");
    fireEvent.click(await screen.findByRole("button", { name: "New agent" }));
    fireEvent.change(await screen.findByPlaceholderText("Morning brief"), { target: { value: "Bins" } });
    as("member");
    await focus();
    expect(screen.getByPlaceholderText<HTMLInputElement>("Morning brief").value).toBe("Bins");
  });

  it("keeps a memory half typed, and reads the ones held back", async () => {
    answer("listMemories", []);
    await open("context");
    const box = () => screen.getByPlaceholderText<HTMLInputElement>("Tell the pond something worth keeping");
    fireEvent.change(box(), { target: { value: "Gran likes" } });
    as("member");
    answer("listMemories", [{ id: "m1", content: "Green bin on Mondays." }]);
    await focus();
    expect(await screen.findByText("Green bin on Mondays.")).toBeTruthy();
    expect(box().value).toBe("Gran likes");
  });

  it("keeps the conversation on Canvas", async () => {
    answers.set("chatStream", vi.fn(async function* () {
      yield { type: "text", content: "Green bin on Mondays." } as ChatEvent;
      yield { type: "done", done: true, session_id: "s1" } as ChatEvent;
    }));
    await open("canvas");
    fireEvent.change(screen.getByPlaceholderText("Ask anything…"), { target: { value: "which bin" } });
    fireEvent.click(screen.getByLabelText("Send message"));
    await screen.findByText("Green bin on Mondays.");
    as("member");
    await focus();
    expect(screen.getByText("Green bin on Mondays.")).toBeTruthy();
    expect(screen.getByText("which bin")).toBeTruthy();
  });

  it("keeps a question that is waiting for their answer", async () => {
    answer("listSkills", [BINS]);
    await open("skills");
    fireEvent.click(await screen.findByRole("button", { name: "Delete Bins" }));
    as("member");
    await focus();
    expect(screen.getByRole("dialog").textContent).toContain("Bins");
  });

  it("tells them how the routine they started ended", async () => {
    let end: () => void = () => {};
    const ran = new Promise<void>((resolve) => { end = resolve; });
    answers.set("runRecipe", vi.fn(async function* () {
      await ran;
      yield { type: "done", done: true } as ChatEvent;
    }));
    answer("listRecipes", [{ name: "Physio", yaml: "" }]);
    await refreshHomeData();
    await open("schedules");
    fireEvent.click(screen.getByRole("button", { name: /Run now/ }));
    as("member");
    await focus();
    await act(async () => end());
    expect(document.querySelector(".toast-card")?.textContent).toContain("Physio");
  });

  it("reads the main member's name on the hub's Account page", async () => {
    localStorage.setItem("goosehub_route", "account");
    await open("hub");
    as("member");
    answer("getSettings", { user_name: "Liz" });
    await focus();
    expect(screen.getByTestId("acct-hero-name").textContent).toBe("Liz");
  });
});

it.each(["prompts", "hub"] as const)("drops a visitor's draft of a prompt whose own text was held back in %s", async (section) => {
  localStorage.setItem("goosehub_route", "prompts");
  const editor = section === "hub" ? "System prompt editor" : "Prompt editor";
  const text = () => screen.getByLabelText<HTMLTextAreaElement>(editor).value;
  const balanced: PromptTemplate = {
    name: "balanced", content: "Shipped.", is_system: true, is_customized: false, factory_version: 7, updated_at: "2026-12-01",
  };
  as("guest");
  answer("listPrompts", [balanced]);
  await open(section);
  fireEvent.change(await screen.findByLabelText(editor), { target: { value: "A guest's draft." } });
  as("member");
  answer("listPrompts", [{ ...balanced, content: "Call Gran at six." }]);
  await focus();
  expect(text()).toBe("Call Gran at six.");
});

it.each(["prompts", "hub"] as const)("offers no text to write over the prompts in %s until they are read", async (section) => {
  localStorage.setItem("goosehub_route", "prompts");
  const editor = section === "hub" ? "System prompt editor" : "Prompt editor";
  as("guest");
  answers.set("listPrompts", vi.fn(async () => { throw new Error("offline"); }));
  await open(section);
  expect(screen.queryByLabelText(editor)).toBeNull();
  as("member");
  await focus();
  expect(answers.get("listPrompts")).toHaveBeenCalledTimes(2);
  expect(screen.queryByLabelText(editor)).toBeNull();
  expect(screen.queryByRole("button", { name: /^Save/ })).toBeNull();
});

it.each(["prompts", "hub"] as const)("does not put a visitor's late answer over a member's prompts in %s", async (section) => {
  localStorage.setItem("goosehub_route", "prompts");
  const editor = section === "hub" ? "System prompt editor" : "Prompt editor";
  const balanced: PromptTemplate = {
    name: "balanced", content: "Call Gran at six.", is_system: true, is_customized: true, factory_version: 7, updated_at: "2026-12-01",
  };
  let late: (list: PromptTemplate[]) => void = () => {};
  as("guest");
  answers.set("listPrompts", vi.fn(() => new Promise((resolve) => { late = resolve; })));
  await open(section);
  as("member");
  answer("listPrompts", [balanced]);
  await focus();
  await act(async () => late([{ ...balanced, content: "Shipped.", updated_at: "" }]));
  expect(screen.getByLabelText<HTMLTextAreaElement>(editor).value).toBe("Call Gran at six.");
});

it.each(["prompts", "hub"] as const)("keeps a visitor's draft of a prompt that was not held back in %s", async (section) => {
  localStorage.setItem("goosehub_route", "prompts");
  const editor = section === "hub" ? "System prompt editor" : "Prompt editor";
  const shipped = (name: string): PromptTemplate => ({
    name, content: `Shipped ${name}.`, is_system: true, is_customized: false, factory_version: 7, updated_at: "2026-12-01",
  });
  as("guest");
  answer("listPrompts", [shipped("balanced"), shipped("concise")]);
  await open(section);
  await screen.findByLabelText(editor);
  fireEvent.click(screen.getByRole(section === "hub" ? "button" : "tab", { name: /^Concise/ }));
  fireEvent.change(screen.getByLabelText(editor), { target: { value: "Fewer words." } });
  as("member");
  answers.get("listPrompts")!.mockClear();
  await focus();
  expect(answers.get("listPrompts")).toHaveBeenCalled();
  expect(screen.getByLabelText<HTMLTextAreaElement>(editor).value).toBe("Fewer words.");
});

it("keeps a form being typed when a failed first read is followed by the answer", async () => {
  answer("listSkills", []);
  answers.set("deviceSelf", vi.fn(async () => { throw new Error("offline"); }));
  await open("skills");
  fireEvent.click(screen.getByRole("button", { name: /Add Skill/ }));
  const typed = screen.getAllByRole<HTMLInputElement>("textbox")[0];
  fireEvent.change(typed, { target: { value: "Bins" } });
  as("member");
  await focus();
  expect(answers.get("deviceSelf")).toHaveBeenCalled();
  expect(screen.getAllByRole<HTMLInputElement>("textbox")[0].value).toBe("Bins");
});

const theirs: HouseholdNotice = {
  id: "n1", category: "info", title: "Your report is ready", body: "", timestamp: new Date().toISOString(),
  data: {}, read: true,
};

describe("a member's words, once they are made a guest", () => {
  const madeAGuest = async () => {
    as("guest");
    answer("notificationHistory", { device_id: "d1", notifications: [] });
    await focus();
  };

  it("go from Canvas, but for what is still being typed", async () => {
    answers.set("chatStream", vi.fn(async function* () {
      yield { type: "text", content: "The doctor said to rest." } as ChatEvent;
      yield { type: "done", done: true, session_id: "s1" } as ChatEvent;
    }));
    await open("canvas");
    const box = () => screen.getByPlaceholderText<HTMLTextAreaElement>("Ask anything…");
    fireEvent.change(box(), { target: { value: "what did the doctor say" } });
    fireEvent.click(screen.getByLabelText("Send message"));
    await screen.findByText("The doctor said to rest.");
    fireEvent.change(box(), { target: { value: "half a thought" } });

    await madeAGuest();
    expect(screen.queryByText("The doctor said to rest.")).toBeNull();
    expect(screen.queryByText("what did the doctor say")).toBeNull();
    expect(box().value).toBe("half a thought");
  });

  it.each(["notifications", "hub"] as const)("go from the notices in %s", async (section) => {
    localStorage.setItem("goosehub_route", "notifications");
    answer("notificationHistory", { device_id: "d1", notifications: [theirs] });
    await open(section);
    expect(await screen.findByText("Your report is ready")).toBeTruthy();

    await madeAGuest();
    expect(screen.queryByText("Your report is ready")).toBeNull();
    expect(screen.getByText(/any notices meant for the household/)).toBeTruthy();
  });

  it("go from a page of the hub", async () => {
    localStorage.setItem("goosehub_route", "memory");
    answer("listMemories", [{ id: "m1", content: "The clinic rings on Friday." }]);
    await open("hub");
    expect(await screen.findByText("The clinic rings on Friday.")).toBeTruthy();

    answer("listMemories", []);
    await madeAGuest();
    expect(screen.queryByText("The clinic rings on Friday.")).toBeNull();
  });

  it("go from the schedule pop-ups", async () => {
    await open("models");
    act(() => dispatch({
      type: "SCHEDULE_RESULT",
      payload: { id: "r1", schedule_id: "s", schedule_label: "Ring the clinic", status: "running", timestamp: 0 },
    }));
    expect(screen.getByText("Ring the clinic")).toBeTruthy();
    await madeAGuest();
    expect(screen.queryByText("Ring the clinic")).toBeNull();
  });

  it("do not come back with a routine that ends after the change", async () => {
    let end: () => void = () => {};
    const ran = new Promise<void>((resolve) => { end = resolve; });
    answers.set("runRecipe", vi.fn(async function* () {
      await ran;
      yield { type: "done", done: true } as ChatEvent;
    }));
    answer("listRecipes", [{ name: "Physio", yaml: "" }]);
    await refreshHomeData();
    await open("schedules");
    fireEvent.click(screen.getByRole("button", { name: /Run now/ }));
    expect(document.querySelector(".toast-card")?.textContent).toContain("Physio");
    answer("listRecipes", []);
    await madeAGuest();
    await act(async () => end());
    expect(document.querySelector(".toast-card")).toBeNull();
    expect(screen.queryByText("Physio")).toBeNull();
  });

  it("go with a question that names them, which is answered no", async () => {
    answer("listSkills", [{ ...BINS, name: "Physio" }]);
    await open("skills");
    fireEvent.click(await screen.findByRole("button", { name: "Delete Physio" }));
    expect(screen.getByRole("dialog").textContent).toContain("Physio");
    answer("listSkills", []);
    answer("deleteSkill", undefined);
    await madeAGuest();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(answers.get("deleteSkill")).not.toHaveBeenCalled();
  });
});

describe("a question being typed on Home", () => {
  const box = () => screen.getByLabelText<HTMLTextAreaElement>("Ask me, or tell me what to run");

  it("is still there once the browser is linked to the person typing it, and not after leaving Home", async () => {
    as(null);
    await open("dashboard");
    fireEvent.change(box(), { target: { value: "half a thought" } });
    const before = box();
    as("member");
    await focus();
    expect(box()).toBe(before);
    expect(box().value).toBe("half a thought");

    act(() => dispatch({ type: "SET_SECTION", payload: "models" }));
    act(() => dispatch({ type: "SET_SECTION", payload: "dashboard" }));
    await waitFor(() => expect(box().value).toBe(""));
  });
});
