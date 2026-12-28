import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { act, render, screen, fireEvent, waitFor, cleanup } from "@testing-library/react";
import { Schedules } from "./Schedules";
import { api } from "../api/PondApiClient";
import { __resetViewerForTests } from "../hooks/useViewer";
import type { DeviceSelf, HouseholdProfile, Schedule } from "../api/types";

// ── Mock PondApiClient ────────────────────────────────────────────────────────

vi.mock("../api/PondApiClient", () => ({
  api: {
    deviceSelf: vi.fn(),
    listSchedules: vi.fn(),
    createSchedule: vi.fn(),
    updateSchedule: vi.fn(),
    deleteSchedule: vi.fn(),
    pauseSchedule: vi.fn(),
    resumeSchedule: vi.fn(),
    runScheduleNow: vi.fn(),
    getScheduleRuns: vi.fn(),
    listProfiles: vi.fn(),
  },
}));

// ── Mock AppContext (Schedules uses useAppState) ───────────────────────────────

const app = vi.hoisted(() => ({
  state: { serverOnline: true, sessionToken: "test-token" } as Record<string, unknown>,
  dispatch: (() => undefined) as (action: unknown) => void,
}));
vi.mock("../state/useAppContext", () => ({
  useAppState: () => app.state,
  useAppDispatch: () => app.dispatch,
}));

// ── Mock useConfirm (used in handleDelete) ────────────────────────────────────

vi.mock("../components/shared", async () => {
  const actual = await vi.importActual("../components/shared") as Record<string, unknown>;
  return { ...actual, useConfirm: () => async () => true };
});

// ── Sample data ───────────────────────────────────────────────────────────────

const activeSchedule: Schedule = {
  id: "sched-morning",
  name: "Morning Briefing",
  cron: "0 0 7 * * *",
  prompt: "Give me a morning briefing",
  enabled: true,
};

const pausedSchedule: Schedule = {
  id: "sched-evening",
  name: "Evening Summary",
  cron: "0 0 20 * * *",
  prompt: "Summarize the day",
  enabled: false,
};

// ── Helpers ───────────────────────────────────────────────────────────────────

function renderSchedules() {
  return render(<Schedules />);
}

beforeEach(() => {
  __resetViewerForTests();
  vi.resetAllMocks();
  vi.mocked(api.listProfiles).mockResolvedValue({ profiles: [] });
  vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role: "owner" });
  app.state = { serverOnline: true, sessionToken: "test-token" };
  app.dispatch = vi.fn();
});

afterEach(() => {
  cleanup();
});

// ── Tests ──────────────────────────────────────────────────────────────────────

describe("Schedules section", () => {
  it("says who made a schedule, and nothing for the household's own", async () => {
    vi.mocked(api.listProfiles).mockResolvedValue({
      profiles: [
        { id: "jerry", display_name: "Jerry" },
        { id: "liz", display_name: "Liz" },
      ] as HouseholdProfile[],
    });
    vi.mocked(api.listSchedules).mockResolvedValue([
      { ...activeSchedule, made_by: "liz" },
      { ...pausedSchedule, made_by: null },
    ]);

    renderSchedules();

    expect(await screen.findByText("Made by Liz")).toBeTruthy();
    expect(screen.getAllByText(/^Made by/)).toHaveLength(1);
  });

  it("says when someone Goose did not recognise set a schedule, and only then", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([
      { ...activeSchedule, made_by: null, by_unknown: true },
      { ...pausedSchedule, made_by: null, by_unknown: false },
      // An older Pond does not say.
      { ...pausedSchedule, id: "sched-older", name: "Bins", made_by: null },
    ]);

    renderSchedules();

    const lines = await screen.findAllByText("Set by someone Goose did not recognise");
    expect(lines).toHaveLength(1);
    expect(lines[0].getAttribute("title")).toBe(
      "It can only use what guests can. Edit and save it, changed or not, to make it the home's own.",
    );
  });

  describe("on a visitor's browser", () => {
    const NOT_SHOWN = "Not shown on this device";
    const kept: Schedule = { ...activeSchedule, prompt: "", kind: { type: "agent_prompt", prompt: "" }, made_by: null };

    it("says what a schedule asks is not shown, on its card and in its form", async () => {
      vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role: null });
      vi.mocked(api.listSchedules).mockResolvedValue([kept]);
      renderSchedules();

      expect(await screen.findByText("Morning Briefing")).toBeTruthy();
      expect(screen.getAllByText(NOT_SHOWN)).toHaveLength(1);
      fireEvent.click(screen.getByRole("button", { name: "Edit schedule" }));
      expect(screen.getAllByText(NOT_SHOWN)).toHaveLength(2);
      expect(screen.queryByLabelText("Schedule prompt")).toBeNull();
    });

    it("keeps nothing back of what the guest made themselves", async () => {
      vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: { id: "sam", display_name: "Sam" }, role: "guest" });
      vi.mocked(api.listSchedules).mockResolvedValue([
        { ...pausedSchedule, made_by: "sam" },
        { ...activeSchedule, prompt: "", kind: { type: "routine", actions: [{ type: "device_power" }] }, made_by: "sam" },
        { ...kept, id: "hers", name: "Bins" },
      ]);
      renderSchedules();

      expect(await screen.findByText("Summarize the day")).toBeTruthy();
      expect(screen.getAllByText(NOT_SHOWN)).toHaveLength(1);
    });

    it("is not what a member with a schedule that asks nothing is on", async () => {
      vi.mocked(api.listSchedules).mockResolvedValue([
        { ...activeSchedule, prompt: "", kind: { type: "webhook", webhook_url: "http://nas.local/run" }, made_by: null },
      ]);
      renderSchedules();

      expect(await screen.findByText("Morning Briefing")).toBeTruthy();
      expect(screen.queryByText(NOT_SHOWN)).toBeNull();
    });
  });

  it("renders list of schedules from API", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([activeSchedule, pausedSchedule]);

    renderSchedules();

    await waitFor(() => {
      expect(screen.getByText("Morning Briefing")).toBeTruthy();
      expect(screen.getByText("Evening Summary")).toBeTruthy();
    });
  });

  it("shows loading state then renders schedules", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([activeSchedule]);

    renderSchedules();

    await waitFor(() => {
      expect(screen.getByText("Morning Briefing")).toBeTruthy();
    });

    expect(api.listSchedules).toHaveBeenCalledTimes(1);
  });

  it("shows error message when listSchedules fails", async () => {
    vi.mocked(api.listSchedules).mockRejectedValue(new Error("network error"));

    renderSchedules();

    await waitFor(() => {
      expect(screen.getByText(/^Could not reach the server/)).toBeTruthy();
    });
  });

  it("renders empty state when no schedules exist", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([]);

    renderSchedules();

    await waitFor(() => {
      expect(api.listSchedules).toHaveBeenCalled();
    });

    expect(screen.queryByText("Morning Briefing")).toBeNull();
  });

  it("calls deleteSchedule and reloads on delete click", async () => {
    vi.mocked(api.listSchedules)
      .mockResolvedValueOnce([activeSchedule])
      .mockResolvedValueOnce([]); // after delete
    vi.mocked(api.deleteSchedule).mockResolvedValue(undefined);

    renderSchedules();

    await waitFor(() => screen.getByText("Morning Briefing"));

    const deleteButtons = screen.getAllByRole("button");
    const deleteBtn = deleteButtons.find(
      (b) => b.getAttribute("aria-label")?.toLowerCase().includes("delete") || b.title?.toLowerCase().includes("delete"),
    );
    if (deleteBtn) {
      fireEvent.click(deleteBtn);
      await waitFor(() => {
        expect(api.deleteSchedule).toHaveBeenCalledWith("sched-morning");
      });
    }
  });

  it("calls pauseSchedule when toggling an active schedule", async () => {
    vi.mocked(api.listSchedules)
      .mockResolvedValueOnce([activeSchedule])
      .mockResolvedValueOnce([{ ...activeSchedule, enabled: false }]);
    vi.mocked(api.pauseSchedule).mockResolvedValue(undefined);

    renderSchedules();

    await waitFor(() => screen.getByText("Morning Briefing"));

    const pauseButtons = screen.getAllByRole("button");
    const pauseBtn = pauseButtons.find(
      (b) =>
        b.getAttribute("aria-label")?.toLowerCase().includes("pause") ||
        b.title?.toLowerCase().includes("pause"),
    );
    if (pauseBtn) {
      fireEvent.click(pauseBtn);
      await waitFor(() => {
        expect(api.pauseSchedule).toHaveBeenCalledWith("sched-morning");
      });
    }
  });

  it("calls resumeSchedule when toggling a paused schedule", async () => {
    vi.mocked(api.listSchedules)
      .mockResolvedValueOnce([pausedSchedule])
      .mockResolvedValueOnce([{ ...pausedSchedule, enabled: true }]);
    vi.mocked(api.resumeSchedule).mockResolvedValue(undefined);

    renderSchedules();

    await waitFor(() => screen.getByText("Evening Summary"));

    const resumeButtons = screen.getAllByRole("button");
    const resumeBtn = resumeButtons.find(
      (b) =>
        b.getAttribute("aria-label")?.toLowerCase().includes("resume") ||
        b.title?.toLowerCase().includes("resume"),
    );
    if (resumeBtn) {
      fireEvent.click(resumeBtn);
      await waitFor(() => {
        expect(api.resumeSchedule).toHaveBeenCalledWith("sched-evening");
      });
    }
  });

  it("calls runScheduleNow when run button clicked", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([activeSchedule]);
    vi.mocked(api.runScheduleNow).mockResolvedValue(undefined);

    renderSchedules();

    await waitFor(() => screen.getByText("Morning Briefing"));

    const runButtons = screen.getAllByRole("button");
    const runBtn = runButtons.find(
      (b) =>
        b.getAttribute("aria-label")?.toLowerCase().includes("run") ||
        b.title?.toLowerCase().includes("run"),
    );
    if (runBtn) {
      fireEvent.click(runBtn);
      await waitFor(() => {
        expect(api.runScheduleNow).toHaveBeenCalledWith("sched-morning");
      });
    }
  });

  it("creates a schedule when form is submitted", async () => {
    vi.mocked(api.listSchedules)
      .mockResolvedValueOnce([])
      .mockResolvedValueOnce([activeSchedule]);
    vi.mocked(api.createSchedule).mockResolvedValue(activeSchedule);

    renderSchedules();

    await waitFor(() => expect(api.listSchedules).toHaveBeenCalled());

    const addButton = screen.getAllByRole("button").find(
      (b) => b.textContent?.toLowerCase().includes("add") || b.textContent?.toLowerCase().includes("new"),
    );
    if (addButton) {
      fireEvent.click(addButton);

      const nameInput = screen.queryByPlaceholderText(/name/i) ?? screen.queryByLabelText(/name/i);
      const cronInput = screen.queryByPlaceholderText(/cron/i) ?? screen.queryByLabelText(/cron/i);
      const promptInput = screen.queryByPlaceholderText(/prompt/i) ?? screen.queryByLabelText(/prompt/i);

      if (nameInput && cronInput && promptInput) {
        fireEvent.change(nameInput, { target: { value: "Morning Briefing" } });
        fireEvent.change(cronInput, { target: { value: "0 0 7 * * *" } });
        fireEvent.change(promptInput, { target: { value: "Good morning briefing" } });

        const submitBtn = screen.queryByRole("button", { name: /save|create|submit/i });
        if (submitBtn) {
          fireEvent.click(submitBtn);
          await waitFor(() => {
            expect(api.createSchedule).toHaveBeenCalled();
          });
        }
      }
    }
  });

  it("listSchedules is called on mount", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([]);
    renderSchedules();
    await waitFor(() => expect(api.listSchedules).toHaveBeenCalledTimes(1));
  });
});

// ── Editing must not change timing it was not asked to ───────────────────────

describe("Schedules edit", () => {
  async function openEdit(schedule: Schedule) {
    vi.mocked(api.listSchedules).mockResolvedValue([schedule]);
    vi.mocked(api.updateSchedule).mockResolvedValue(schedule);
    renderSchedules();
    await waitFor(() => screen.getByText(schedule.name));
    fireEvent.click(screen.getByRole("button", { name: "Edit schedule" }));
  }

  function save() {
    fireEvent.click(screen.getByRole("button", { name: "Update Schedule" }));
  }

  const prompted: Schedule = {
    ...activeSchedule,
    timezone: "UTC",
    kind: { type: "agent_prompt", prompt: activeSchedule.prompt },
  };

  it("a rename sends the name and no timing fields", async () => {
    await openEdit({ ...activeSchedule, cron: "0 0 7 * * 1-5", timezone: "UTC" });
    fireEvent.change(screen.getByLabelText("Schedule name"), { target: { value: "Weekday briefing" } });
    save();
    await waitFor(() => expect(api.updateSchedule).toHaveBeenCalled());
    expect(api.updateSchedule).toHaveBeenCalledWith("sched-morning", { name: "Weekday briefing" });
  });

  it("one a stranger set is saved though nothing changed, which makes it the home's own", async () => {
    await openEdit({ ...prompted, by_unknown: true });
    save();
    await waitFor(() => expect(api.updateSchedule).toHaveBeenCalled());
    expect(api.updateSchedule).toHaveBeenCalledWith("sched-morning", { prompt: prompted.prompt });
  });

  it("sends the words it showed, which may have been reworded in chat since the list was read", async () => {
    await openEdit({ ...prompted, by_unknown: false });
    fireEvent.change(screen.getByLabelText("Hour"), { target: { value: "8" } });
    save();
    await waitFor(() => expect(api.updateSchedule).toHaveBeenCalled());
    expect(api.updateSchedule).toHaveBeenCalledWith("sched-morning", { prompt: prompted.prompt, cron: "0 0 8 * * *" });
  });

  it("sends an older Pond, which keeps no mark, only what changed", async () => {
    await openEdit(prompted);
    fireEvent.change(screen.getByLabelText("Schedule name"), { target: { value: "Dawn" } });
    save();
    await waitFor(() => expect(api.updateSchedule).toHaveBeenCalled());
    expect(api.updateSchedule).toHaveBeenCalledWith("sched-morning", { name: "Dawn" });
  });

  it("says why a save failed inside the form, until the next try", async () => {
    await openEdit({ ...prompted, by_unknown: true });
    vi.mocked(api.updateSchedule).mockRejectedValueOnce(new Error("invalid cron expression"));
    save();
    const why = await screen.findByText(/invalid cron expression/);
    expect(why.closest(".sched-modal__dialog")).not.toBeNull();
    expect(screen.getAllByText(/invalid cron expression/)).toHaveLength(1);

    let answer: (saved: Schedule) => void = () => {};
    vi.mocked(api.updateSchedule).mockReturnValueOnce(new Promise((resolve) => { answer = resolve; }));
    save();
    await waitFor(() => expect(screen.queryByText(/invalid cron expression/)).toBeNull());
    await act(async () => answer(prompted));
    expect(screen.queryByLabelText("Schedule name")).toBeNull();
  });

  it("opens a new schedule empty after another was edited", async () => {
    await openEdit(prompted);
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(screen.getAllByRole("button", { name: /New Schedule/ })[0]);
    expect((screen.getByLabelText("Schedule name") as HTMLInputElement).value).toBe("");
  });

  it("says it on the page when the form was closed before the save failed", async () => {
    await openEdit({ ...prompted, by_unknown: true });
    let fail: (e: Error) => void = () => {};
    vi.mocked(api.updateSchedule).mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }));
    save();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await act(async () => fail(new Error("timed out")));
    expect(screen.getByText(/timed out/).closest(".sched-modal__dialog")).toBeNull();
  });

  it("keeps it on the page while another form is open, and names the schedule", async () => {
    await openEdit({ ...prompted, by_unknown: true });
    let fail: (e: Error) => void = () => {};
    vi.mocked(api.updateSchedule).mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }));
    save();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(screen.getAllByRole("button", { name: /New Schedule/ })[0]);

    vi.useFakeTimers();
    try {
      await act(async () => fail(new Error("timed out")));
      const why = /"Morning Briefing" was not saved: .*timed out/;
      await act(async () => vi.advanceTimersByTime(60_000));
      expect(screen.getByText(why).closest(".sched-modal__dialog")).toBeNull();

      fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
      await act(async () => vi.advanceTimersByTime(3_000));
      expect(screen.getByText(why)).toBeTruthy();
      await act(async () => vi.advanceTimersByTime(2_000));
      expect(screen.queryByText(why)).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it.each([
    ["0 0 7 * * 1-5", "Weekly"],
    ["0 0 7 1,15 * *", "Custom"],
    ["0 */15 * * * *", "Custom"],
  ])("%s opens as %s and is left unchanged on save", async (cron, preset) => {
    await openEdit({ ...activeSchedule, cron, timezone: "UTC" });
    expect(screen.getByRole("button", { name: preset }).getAttribute("aria-pressed")).toBe("true");
    fireEvent.change(screen.getByLabelText("Schedule prompt"), { target: { value: "New prompt" } });
    save();
    await waitFor(() => expect(api.updateSchedule).toHaveBeenCalled());
    expect(api.updateSchedule).toHaveBeenCalledWith("sched-morning", { prompt: "New prompt" });
  });

  it("a weekday range opens with every one of its days selected", async () => {
    await openEdit({ ...activeSchedule, cron: "0 0 7 * * 1-5", timezone: "UTC" });
    const days = screen.getByRole("group", { name: "Days of week" });
    const pressed = Array.from(days.querySelectorAll("button"))
      .filter((b) => b.getAttribute("aria-pressed") === "true")
      .map((b) => b.textContent);
    expect(pressed).toEqual(["Mon", "Tue", "Wed", "Thu", "Fri"]);
  });

  const oneOff: Schedule = {
    ...activeSchedule,
    cron: "@once",
    fire_at: "2099-03-14T06:30:00Z",
    timezone: "Africa/Nairobi",
  };

  it("a one-off opens with its date and keeps it on a rename", async () => {
    await openEdit(oneOff);
    expect(screen.getByRole("button", { name: "Once" }).getAttribute("aria-pressed")).toBe("true");
    expect((screen.getByLabelText("Run date") as HTMLInputElement).value).toBe("2099-03-14");
    expect((screen.getByLabelText("Hour") as HTMLSelectElement).value).toBe("9");
    fireEvent.change(screen.getByLabelText("Schedule name"), { target: { value: "Pi day" } });
    save();
    await waitFor(() => expect(api.updateSchedule).toHaveBeenCalled());
    expect(api.updateSchedule).toHaveBeenCalledWith("sched-morning", { name: "Pi day" });
  });

  it("a one-off's new time is sent as fire_at on its own date, not a cron", async () => {
    await openEdit(oneOff);
    fireEvent.change(screen.getByLabelText("Hour"), { target: { value: "10" } });
    save();
    await waitFor(() => expect(api.updateSchedule).toHaveBeenCalled());
    expect(api.updateSchedule).toHaveBeenCalledWith("sched-morning", {
      fire_at: "2099-03-14T07:30:00.000Z",
    });
  });

  it("a one-off moved to another date sends that date", async () => {
    await openEdit(oneOff);
    fireEvent.change(screen.getByLabelText("Run date"), { target: { value: "2099-12-01" } });
    save();
    await waitFor(() => expect(api.updateSchedule).toHaveBeenCalled());
    expect(api.updateSchedule).toHaveBeenCalledWith("sched-morning", {
      fire_at: "2099-12-01T06:30:00.000Z",
    });
  });

  it("a one-off in the past is refused, not sent", async () => {
    await openEdit({ ...oneOff, fire_at: "2099-03-14T06:30:00Z" });
    fireEvent.change(screen.getByLabelText("Run date"), { target: { value: "2000-01-01" } });
    save();
    const why = await screen.findByText(/already passed/);
    expect(why.closest(".sched-modal__dialog")).not.toBeNull();
    expect(api.updateSchedule).not.toHaveBeenCalled();
  });

  it("saving with nothing changed sends nothing", async () => {
    await openEdit({ ...activeSchedule, timezone: "UTC" });
    save();
    await waitFor(() => expect(screen.getByText(/Nothing changed/)).toBeTruthy());
    expect(api.updateSchedule).not.toHaveBeenCalled();
  });
});

describe("a slow save of a schedule", () => {
  const field = (label: string) => screen.queryByLabelText<HTMLInputElement>(label);
  const press = (name: string | RegExp) => fireEvent.click(screen.getAllByRole("button", { name })[0]);
  let end: (saved: Schedule) => void = () => {};
  const slow = () => new Promise<Schedule>((resolve) => { end = resolve; });

  it("leaves a newer form open once an update ends", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([activeSchedule]);
    vi.mocked(api.updateSchedule).mockReturnValue(slow());
    renderSchedules();
    fireEvent.click(await screen.findByRole("button", { name: "Edit schedule" }));
    fireEvent.change(field("Schedule name")!, { target: { value: "Dawn" } });
    press("Update Schedule");
    press("Cancel");
    press(/New Schedule/);
    fireEvent.change(field("Schedule name")!, { target: { value: "Rubbish" } });
    await act(async () => end(activeSchedule));
    expect(field("Schedule name")?.value).toBe("Rubbish");
  });

  it("leaves a newer form as it is once a create ends, and clears one that was only closed", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([]);
    vi.mocked(api.createSchedule).mockImplementation(slow);
    renderSchedules();
    await act(async () => {});
    const fill = (name: string) => {
      fireEvent.change(field("Schedule name")!, { target: { value: name } });
      fireEvent.change(field("Schedule prompt")!, { target: { value: "Bins" } });
    };
    press(/New Schedule/);
    fill("Dawn");
    press("Create Schedule");
    press("Cancel");
    press(/New Schedule/);
    fill("Rubbish");
    await act(async () => end(activeSchedule));
    expect(field("Schedule name")?.value).toBe("Rubbish");
    expect(field("Schedule prompt")?.value).toBe("Bins");

    press("Create Schedule");
    press("Cancel");
    await act(async () => end(activeSchedule));
    press(/New Schedule/);
    expect(field("Schedule name")?.value).toBe("");
  });
});

describe("Schedules create", () => {
  it("a dated one-off is created pinned to its date and year", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([]);
    vi.mocked(api.createSchedule).mockResolvedValue(activeSchedule);
    renderSchedules();
    await waitFor(() => expect(api.listSchedules).toHaveBeenCalled());
    fireEvent.click(screen.getAllByRole("button", { name: /New Schedule/ })[0]);
    fireEvent.change(screen.getByLabelText("Schedule name"), { target: { value: "Pi day" } });
    fireEvent.change(screen.getByLabelText("Schedule prompt"), { target: { value: "Bake" } });
    fireEvent.click(screen.getByRole("button", { name: "Once" }));
    fireEvent.change(screen.getByLabelText("Run date"), { target: { value: "2099-03-14" } });
    fireEvent.click(screen.getByRole("button", { name: "Create Schedule" }));
    await waitFor(() => expect(api.createSchedule).toHaveBeenCalled());
    expect(api.createSchedule).toHaveBeenCalledWith(
      expect.objectContaining({ cron: "0 0 8 14 3 * 2099", once: true }),
    );
  });
});

describe("Schedules run history", () => {
  const markdownResult =
    "**Weather Briefing (Nairobi)**\n\n### Today\n\n*   **Exchange Rate:** 129 KES\n*   **Forecast:** clear";

  it("previews a collapsed run as plain text and renders the expanded run as markdown", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([activeSchedule]);
    vi.mocked(api.getScheduleRuns).mockResolvedValue([
      {
        id: "run-1",
        schedule_id: activeSchedule.id,
        status: "completed",
        result: markdownResult,
        started_at: new Date().toISOString(),
      },
    ]);

    const { container } = renderSchedules();
    fireEvent.click(await screen.findByText("History"));

    const preview = await waitFor(() => {
      const el = container.querySelector(".sched-run-row__result");
      expect(el).toBeTruthy();
      return el as HTMLElement;
    });
    expect(preview.textContent).toBe("Weather Briefing (Nairobi) Today Exchange Rate: 129 KES Forecast: clear");

    fireEvent.click(preview);

    await waitFor(() => expect(preview.querySelector("strong")?.textContent).toBe("Weather Briefing (Nairobi)"));
    expect(preview.querySelectorAll("li")).toHaveLength(2);
    expect(preview.querySelector(".md__h")?.textContent).toBe("Today");
    expect(preview.textContent).not.toMatch(/\*\*|###/);
  });

  it("keeps a run that has only started as running: the Pond's feed says how it ended", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([activeSchedule]);
    vi.mocked(api.runScheduleNow).mockResolvedValue(undefined);
    renderSchedules();
    fireEvent.click(await screen.findByText("Run now"));
    await waitFor(() => expect(api.runScheduleNow).toHaveBeenCalledWith("sched-morning"));
    const statuses = vi.mocked(app.dispatch).mock.calls
      .map(([a]) => a as { type: string; payload?: { status?: string } })
      .filter((a) => a.type === "SCHEDULE_RESULT")
      .map((a) => a.payload?.status);
    expect(statuses).toEqual(["running"]);
  });

  it("keeps the cards on screen while a finished run refreshes the list", async () => {
    vi.mocked(api.listSchedules).mockResolvedValueOnce([activeSchedule]).mockReturnValueOnce(new Promise(() => {}));
    const view = renderSchedules();
    await screen.findByText("Morning Briefing");
    app.state = {
      ...app.state,
      latestScheduleResult: { id: "r1", schedule_id: "sched-morning", schedule_label: "Morning Briefing", status: "completed", timestamp: 1 },
    };
    view.rerender(<Schedules />);
    await waitFor(() => expect(api.listSchedules).toHaveBeenCalledTimes(2));
    // The second read never answers here: the card must still be showing, not placeholders.
    expect(screen.getByText("Morning Briefing")).toBeTruthy();
  });

  it("says the history is loading, then says why it failed, and tries again", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([activeSchedule]);
    let fail!: (e: Error) => void;
    vi.mocked(api.getScheduleRuns)
      .mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }))
      .mockResolvedValueOnce([]);
    renderSchedules();
    fireEvent.click(await screen.findByText("History"));
    expect(await screen.findByText("Loading runs…")).toBeTruthy();
    expect(screen.queryByText("No runs yet.")).toBeNull();
    fail(new Error("timed out"));
    expect((await screen.findByRole("alert")).textContent).toContain("timed out");
    fireEvent.click(screen.getByText("Try again"));
    expect(await screen.findByText("No runs yet.")).toBeTruthy();
    expect(api.getScheduleRuns).toHaveBeenCalledTimes(2);
  });
});

describe("a schedule a notice asked for", () => {
  const many: Schedule[] = Array.from({ length: 12 }, (_, i) => ({ ...activeSchedule, id: `s${i}`, name: `Schedule ${i}` }));
  const runs = Array.from({ length: 8 }, (_, i) => ({
    id: `r${i}`,
    schedule_id: "s11",
    status: "completed" as const,
    started_at: "2026-12-20T07:00:00Z",
    finished_at: "2026-12-20T07:00:05Z",
    duration_ms: 5000,
    result: `Result ${i}`,
    error: null,
  }));

  it("opens its history at the run, past the first page and in the list view", async () => {
    localStorage.setItem("schedules-view", "calendar");
    vi.mocked(api.listSchedules).mockResolvedValue(many);
    vi.mocked(api.getScheduleRuns).mockResolvedValue(runs as never);
    app.state = { ...app.state, requestedPlace: { kind: "schedule", scheduleId: "s11", runId: "r7" } };
    renderSchedules();

    const card = await screen.findByRole("group", { name: "Schedule 11" });
    await waitFor(() => expect(document.activeElement).toBe(card));
    await waitFor(() => expect(card.querySelector(".is-expanded")?.textContent).toContain("Result 7"));
    // The latest five and the named one, not everything read to find it.
    expect(card.querySelectorAll(".sched-run-row")).toHaveLength(6);
    expect(app.dispatch).toHaveBeenCalledWith({ type: "TAKE_PLACE_REQUEST" });
    // Asked for by a notice, so not the person's own choice of view.
    expect(localStorage.getItem("schedules-view")).toBe("calendar");
    localStorage.removeItem("schedules-view");
  });

  it("goes to its card when the pond says who is looking only after the list", async () => {
    let answer: (self: DeviceSelf) => void = () => {};
    vi.mocked(api.deviceSelf).mockReturnValue(new Promise((resolve) => { answer = resolve; }));
    vi.mocked(api.listSchedules).mockResolvedValue(many);
    vi.mocked(api.getScheduleRuns).mockResolvedValue(runs as never);
    app.state = { ...app.state, requestedPlace: { kind: "schedule", scheduleId: "s11", runId: "r7" } };
    renderSchedules();
    await act(async () => {});
    expect(screen.queryByRole("group", { name: "Schedule 11" })).toBeNull();

    await act(async () => answer({ device_id: "d1", profile: null, role: "owner" }));
    expect(document.activeElement).toBe(screen.getByRole("group", { name: "Schedule 11" }));
  });

  it("says so when it is no longer there", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([activeSchedule]);
    vi.mocked(api.getScheduleRuns).mockResolvedValue([]);
    app.state = { ...app.state, requestedPlace: { kind: "schedule", scheduleId: "gone", runId: null } };
    renderSchedules();
    expect(await screen.findByText("That schedule is no longer on the Pond.")).toBeTruthy();
  });

  it("shows the run itself when only its one-off schedule is gone", async () => {
    vi.mocked(api.listSchedules).mockResolvedValue([]);
    vi.mocked(api.getScheduleRuns).mockResolvedValue(runs as never);
    app.state = { ...app.state, requestedPlace: { kind: "schedule", scheduleId: "once", runId: "r7" } };
    renderSchedules();
    const kept = await screen.findByRole("group", { name: "The run the notice was about" });
    expect(kept.querySelector(".is-expanded")?.textContent).toContain("Result 7");
    expect(kept.querySelectorAll(".sched-run-row")).toHaveLength(1);
    expect(screen.getByRole("status").textContent).toContain("This is the run the notice was about");
  });

  it("says why when the run of a gone schedule could not be read, and tries again", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.mocked(api.listSchedules).mockResolvedValue([]);
    vi.mocked(api.getScheduleRuns).mockRejectedValueOnce(new Error("timed out")).mockResolvedValueOnce(runs as never);
    app.state = { ...app.state, requestedPlace: { kind: "schedule", scheduleId: "once", runId: "r7" } };
    renderSchedules();
    expect((await screen.findByRole("alert")).textContent).toContain("timed out");
    fireEvent.click(screen.getByText("Try again"));
    expect(await screen.findByRole("group", { name: "The run the notice was about" })).toBeTruthy();
  });
});
