import { describe, it, expect, vi, beforeEach, afterEach, onTestFinished } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { SuggestionQueue } from "./SuggestionQueue";
import { api } from "../../api/PondApiClient";
import { __resetViewerForTests, readViewer } from "../../hooks/useViewer";
import type { Proposal, Suggestion } from "../../api/types";

vi.mock("../../api/PondApiClient", () => ({
  api: {
    listProposals: vi.fn(),
    decideProposal: vi.fn(),
    listSuggestions: vi.fn(),
    deviceSelf: vi.fn(),
  },
}));

/** A proposal as the wire sends it: `proposed_action` is a `TaskKind` object, never a string. */
function proposal(summary: string): Proposal {
  return {
    id: `p-${summary}`,
    summary,
    rationale: `why ${summary}`,
    confidence: 0.8,
    profile_id: null,
    created_at: "2026-09-15T08:00:00Z",
    expires_at: "2026-09-15T20:00:00Z",
    proposed_action: { type: "agent_prompt", prompt: summary },
    trigger: { kind: "sensor", source_id: "s1", signal: "idle", observed_at: "2026-09-15T07:59:00Z" },
  };
}

/** The pond first says who is looking, so all is read again. */
async function learnWho() {
  vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role: "member" });
  await act(readViewer);
  await act(async () => {});
}

const QUEUE = ["AAA", "BBB", "CCC", "DDD"].map(proposal);

function openCard(): string | null {
  return document.querySelector(".sq__summary")?.textContent ?? null;
}

/** The panel row the cursor is on. */
function markedRow(): string | null {
  return document.querySelector(".sq__row[data-active] .sq__row-title")?.textContent ?? null;
}

/** Scoped to the panel: the peek shows the same names. */
function panelRow(summary: string): Element {
  const row = Array.from(document.querySelectorAll(".sq__panel .sq__row")).find(
    (r) => r.querySelector(".sq__row-title")?.textContent === summary,
  );
  if (!row) throw new Error(`no panel row for ${summary}`);
  return row;
}

function approveFromPanel(summary: string): void {
  const approve = Array.from(panelRow(summary).querySelectorAll("button")).find(
    (b) => b.textContent === "Approve",
  );
  if (!approve) throw new Error(`no Approve on the ${summary} row`);
  fireEvent.click(approve);
}

function openPanel(): void {
  fireEvent.click(screen.getByText(/more suggestion/));
}

async function readingBbbWithPanelOpen(): Promise<void> {
  render(<SuggestionQueue sessionId="s-1" />);
  await screen.findByText("AAA");
  fireEvent.click(screen.getByText("BBB"));
  expect(openCard()).toBe("BBB");
  openPanel();
}

afterEach(cleanup);
beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(api.listProposals).mockResolvedValue({ profile_id: null, proposals: QUEUE });
  vi.mocked(api.decideProposal).mockResolvedValue(undefined as never);
  // Default: nothing on offer, so the cursor suite sees proposals only.
  vi.mocked(api.listSuggestions).mockResolvedValue({
    suggestions: [],
    considered: [],
    audience: "personal",
  });
});

describe("SuggestionQueue cursor", () => {
  it("keeps the household on the suggestion they were reading when a row above it is answered", async () => {
    await readingBbbWithPanelOpen();
    expect(markedRow()).toBe("BBB");

    approveFromPanel("AAA");
    await act(async () => {});

    expect(openCard()).toBe("BBB");
    expect(markedRow()).toBe("BBB");
    expect(screen.queryAllByText("AAA")).toHaveLength(0);
  });

  it("keeps the cursor when a row below it is answered", async () => {
    await readingBbbWithPanelOpen();

    approveFromPanel("DDD");
    await act(async () => {});

    expect(openCard()).toBe("BBB");
    expect(markedRow()).toBe("BBB");
  });

  it("survives a run of answers above the cursor", async () => {
    await readingBbbWithPanelOpen();

    approveFromPanel("AAA");
    await act(async () => {});
    approveFromPanel("CCC");
    await act(async () => {});
    approveFromPanel("DDD");
    await act(async () => {});

    expect(openCard()).toBe("BBB");
  });

  it("advances to the successor when the open card itself is answered", async () => {
    render(<SuggestionQueue sessionId="s-1" />);
    await screen.findByText("AAA");
    expect(openCard()).toBe("AAA");

    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    await act(async () => {});

    expect(openCard()).toBe("BBB");
  });

  it("falls back to the last suggestion when the open card was the last one", async () => {
    render(<SuggestionQueue sessionId="s-1" />);
    await screen.findByText("AAA");
    // DDD is past the two-row peek, so the panel is the only way onto it.
    openPanel();
    fireEvent.click(panelRow("DDD").querySelector(".sq__row-title") as Element);
    expect(openCard()).toBe("DDD");

    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    await act(async () => {});

    expect(openCard()).toBe("CCC");
  });

  // The error is drawn on the open card, so it must be the failed one.
  it("returns the cursor to the suggestion whose answer failed to send", async () => {
    vi.mocked(api.decideProposal).mockRejectedValue(new Error("offline"));
    render(<SuggestionQueue sessionId="s-1" />);
    await screen.findByText("AAA");

    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    await waitFor(() => expect(screen.getByRole("alert")).toBeTruthy());

    expect(openCard()).toBe("AAA");
  });

  it("leaves the cursor alone when a rolled-back answer reappears above it", async () => {
    vi.mocked(api.decideProposal).mockRejectedValue(new Error("offline"));
    await readingBbbWithPanelOpen();

    approveFromPanel("AAA");
    await waitFor(() => expect(screen.getAllByText("AAA").length).toBeGreaterThan(0));

    expect(openCard()).toBe("BBB");
    expect(markedRow()).toBe("BBB");
  });

  it("goes quiet once the last suggestion is answered", async () => {
    vi.mocked(api.listProposals).mockResolvedValue({ profile_id: null, proposals: [proposal("AAA")] });
    render(<SuggestionQueue sessionId="s-1" />);
    await screen.findByText("AAA");

    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    await act(async () => {});

    expect(openCard()).toBeNull();
  });
});


// ── Suggestions: the column when nothing is waiting on anybody ──────────────

/** A suggestion as the wire sends one. */
function suggestion(id: string, prompt: string, because: string): Suggestion {
  return { id, prompt, because, answered_by: "giap-memory" };
}

const OFFERS = [
  suggestion("memory_recall", "What do you remember about me?", "379 things remembered."),
  suggestion("devices_online", "Which of my devices are online?", "19 devices registered here."),
];

function offerRows(): string[] {
  return Array.from(document.querySelectorAll(".sq__offer-prompt")).map(
    (n) => n.textContent ?? "",
  );
}

describe("SuggestionQueue offers", () => {
  beforeEach(() => {
    vi.mocked(api.listSuggestions).mockResolvedValue({
      suggestions: OFFERS,
      considered: [],
      audience: "personal",
    });
  });

  it("offers suggestions when nothing is waiting", async () => {
    vi.mocked(api.listProposals).mockResolvedValue({ profile_id: null, proposals: [] });
    render(<SuggestionQueue sessionId="s-1" onAsk={() => {}} />);

    await screen.findByText("What do you remember about me?");
    expect(offerRows()).toEqual([
      "What do you remember about me?",
      "Which of my devices are online?",
    ]);
    expect(document.querySelector(".sq__quiet")).toBeNull();
  });

  // No destination: the classic composer hides its chips once the transcript has a message.
  it("counts what it could not show without promising where to find it", async () => {
    vi.mocked(api.listProposals).mockResolvedValue({ profile_id: null, proposals: [] });
    vi.mocked(api.listSuggestions).mockResolvedValue({
      suggestions: [
        suggestion("a", "A?", "because a"),
        suggestion("b", "B?", "because b"),
        suggestion("c", "C?", "because c"),
        suggestion("d", "D?", "because d"),
      ],
      considered: [],
      audience: "personal",
    });
    render(<SuggestionQueue sessionId="s-1" onAsk={() => {}} />);

    await screen.findByText("A?");
    const line = document.querySelector(".sq__unshown");
    expect(line?.textContent).toBe("1 more the pond can answer");
    expect(line?.textContent).not.toMatch(/chat|composer|below|here/i);
  });

  it("shows the measured reason under each offer", async () => {
    vi.mocked(api.listProposals).mockResolvedValue({ profile_id: null, proposals: [] });
    render(<SuggestionQueue sessionId="s-1" onAsk={() => {}} />);

    await screen.findByText("379 things remembered.");
    expect(screen.getByText("19 devices registered here.")).toBeTruthy();
  });

  it("keeps proposals in the column when both exist", async () => {
    render(<SuggestionQueue sessionId="s-1" onAsk={() => {}} />);

    await screen.findByText("AAA");
    expect(openCard()).toBe("AAA");
    expect(offerRows()).toEqual([]);
  });

  it("asks the exact sentence that was shown", async () => {
    vi.mocked(api.listProposals).mockResolvedValue({ profile_id: null, proposals: [] });
    const asked: string[] = [];
    render(
      <SuggestionQueue sessionId="s-1" onAsk={(p) => asked.push(p)} />,
    );

    fireEvent.click(await screen.findByText("What do you remember about me?"));
    expect(asked).toEqual(["What do you remember about me?"]);
  });

  it("draws no offers when the surface cannot send one", async () => {
    vi.mocked(api.listProposals).mockResolvedValue({ profile_id: null, proposals: [] });
    render(<SuggestionQueue sessionId="s-1" />);

    await waitFor(() => expect(vi.mocked(api.listSuggestions)).toHaveBeenCalled());
    expect(offerRows()).toEqual([]);
  });

  it("shows no offers when there is nothing to suggest", async () => {
    vi.mocked(api.listProposals).mockResolvedValue({ profile_id: null, proposals: [] });
    vi.mocked(api.listSuggestions).mockResolvedValue({
      suggestions: [],
      considered: [],
      audience: "shared",
    });
    render(<SuggestionQueue sessionId="s-1" onAsk={() => {}} />);

    await waitFor(() => expect(vi.mocked(api.listSuggestions)).toHaveBeenCalled());
    expect(offerRows()).toEqual([]);
  });

  // The cold launch: the Dashboard mounts with `sessionId` null.
  it("fetches with no session at all", async () => {
    vi.mocked(api.listProposals).mockResolvedValue({ profile_id: null, proposals: [] });
    render(<SuggestionQueue sessionId={null} onAsk={() => {}} />);

    await screen.findByText("What do you remember about me?");
    expect(vi.mocked(api.listSuggestions)).toHaveBeenCalledWith(null);
  });

  it("goes quiet rather than loud when the fetch fails", async () => {
    vi.mocked(api.listProposals).mockResolvedValue({ profile_id: null, proposals: [] });
    vi.mocked(api.listSuggestions).mockRejectedValue(new Error("offline"));
    render(<SuggestionQueue sessionId="s-1" onAsk={() => {}} />);

    await waitFor(() => expect(vi.mocked(api.listSuggestions)).toHaveBeenCalled());
    expect(document.querySelector(".sq__error")).toBeNull();
  });
});

describe("a suggestion a notice asked for", () => {
  it("is the one open", async () => {
    render(<SuggestionQueue sessionId="s-1" askedId="p-CCC" />);
    await screen.findByRole("heading", { name: "CCC" });
    expect(openCard()).toBe("CCC");
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("is said to be gone once answered or lapsed", async () => {
    render(<SuggestionQueue sessionId="s-1" askedId="p-old" />);
    expect((await screen.findByRole("status")).textContent).toContain("no longer waiting");
    expect(openCard()).toBe("AAA");
  });

  /** What holds Home's column open on a wide window, from the rule that closes it. */
  const HOLDS_OPEN = /\.dash__aside:not\(:has\(([^)]*)\)\)/.exec(
    readFileSync(join(dirname(fileURLToPath(import.meta.url)), "../views/dashboard-grid.css"), "utf8"),
  )![1];

  it("is said to be gone in a column kept open for it when nothing else waits", async () => {
    vi.mocked(api.listProposals).mockResolvedValue({ proposals: [], profile_id: null });
    render(<SuggestionQueue sessionId="s-1" askedId="p-old" />);
    const said = await screen.findByText(/no longer waiting/);
    expect(said.matches(HOLDS_OPEN)).toBe(true);
  });

  it("is said to be unreadable when the Pond does not answer, and opens on another try", async () => {
    vi.mocked(api.listProposals).mockRejectedValueOnce(new Error("down")).mockRejectedValueOnce(new Error("down"));
    render(<SuggestionQueue sessionId="s-1" askedId="p-CCC" />);
    const said = await screen.findByText(/could not be read/);
    expect(said.getAttribute("role")).toBe("status");
    expect(said.matches(HOLDS_OPEN)).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(screen.getByRole("status").textContent).toBe("Reading the suggestion again…");
    expect(document.querySelector(HOLDS_OPEN)).not.toBeNull();
    await screen.findByText(/could not be read/);

    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByRole("heading", { name: "CCC" });
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
    expect(api.listProposals).toHaveBeenCalledTimes(3);
  });

  it("is scrolled to once there is something of it to see", async () => {
    const seen: string[] = [];
    Element.prototype.scrollIntoView = function (this: Element) {
      seen.push(this.textContent ?? "");
    };
    onTestFinished(() => {
      delete (Element.prototype as Partial<Element>).scrollIntoView;
    });
    vi.mocked(api.listProposals).mockResolvedValue({ proposals: [], profile_id: null });
    render(<SuggestionQueue sessionId="s-1" askedId="p-old" />);
    await waitFor(() => expect(seen).toHaveLength(1));
    expect(seen[0]).toContain("no longer waiting");
  });

  it("is brought back when the cards above it arrive later, until the person takes over", async () => {
    const scroll = vi.fn();
    Element.prototype.scrollIntoView = scroll;
    let grew: () => void = () => {};
    let watched: Element | null = null;
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(told: () => void) {
          grew = () => watched && told();
        }
        observe(el: Element) {
          watched = el;
        }
        disconnect() {
          watched = null;
        }
      },
    );
    onTestFinished(() => {
      vi.unstubAllGlobals();
      delete (Element.prototype as Partial<Element>).scrollIntoView;
    });
    vi.mocked(api.listProposals).mockResolvedValue({ proposals: [], profile_id: null });
    const home = (askedId: string | null) => (
      <div className="dash">
        <div className="dash__top-row" />
        <SuggestionQueue sessionId="s-1" askedId={askedId} />
      </div>
    );
    const { rerender } = render(home(null));
    await waitFor(() => expect(api.listProposals).toHaveBeenCalled());
    await act(async () => {});
    expect(watched).toBeNull();

    rerender(home("p-old"));
    await screen.findByRole("status");
    expect(scroll).toHaveBeenCalledTimes(1);
    expect(watched).toBe(document.querySelector(".dash__top-row"));
    grew();
    expect(scroll).toHaveBeenCalledTimes(2);
    fireEvent.wheel(window);
    grew();
    expect(scroll).toHaveBeenCalledTimes(2);
  });

  it("leaves Home quiet and its column closed when nobody asked for one", async () => {
    vi.mocked(api.listProposals).mockRejectedValue(new Error("down"));
    render(<SuggestionQueue sessionId="s-1" />);
    await waitFor(() => expect(api.listProposals).toHaveBeenCalled());
    await act(async () => {});
    expect(screen.queryByRole("status")).toBeNull();
    expect(document.querySelector(HOLDS_OPEN)).toBeNull();
  });

  it("is listed and answered with no conversation open, naming none that is real", async () => {
    render(<SuggestionQueue sessionId={null} askedId="p-CCC" />);
    await screen.findByText("CCC");
    expect(openCard()).toBe("CCC");
    fireEvent.click(screen.getByText("Approve"));
    const listedAs = vi.mocked(api.listProposals).mock.calls[0][0];
    expect(listedAs).toMatch(/^dashboard-suggestions-[0-9a-z]+$/);
    expect(api.decideProposal).toHaveBeenCalledWith("p-CCC", listedAs, "approve");
    // The offers narrow to a member by the conversation, so they are not given the stand-in.
    expect(api.listSuggestions).toHaveBeenCalledWith(null);
  });
});

describe("read again once the pond says who is looking", () => {
  beforeEach(async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    __resetViewerForTests();
    vi.mocked(api.deviceSelf).mockRejectedValue(new Error("offline"));
    await readViewer();
  });

  it.each(["answers", "fails"])("keeps the list and the card that are open when the read %s", async (how) => {
    render(<SuggestionQueue sessionId="s-1" />);
    await waitFor(() => expect(openCard()).toBe("AAA"));
    fireEvent.click(screen.getByText("BBB"));
    fireEvent.click(screen.getByText(/more suggestions/));
    expect(markedRow()).toBe("BBB");
    if (how === "answers") vi.mocked(api.listProposals).mockResolvedValue({ proposals: [...QUEUE, proposal("EEE")], profile_id: null });
    else vi.mocked(api.listProposals).mockRejectedValue(new Error("offline"));
    await learnWho();
    expect(api.listProposals).toHaveBeenCalledTimes(2);
    expect(markedRow()).toBe("BBB");
    expect(document.querySelectorAll(".sq__panel .sq__row")).toHaveLength(how === "answers" ? 5 : 4);
  });

  it("opens the one a notice asked for when it was held back", async () => {
    vi.mocked(api.listProposals).mockResolvedValue({ proposals: [], profile_id: null });
    render(<SuggestionQueue sessionId="s-1" askedId="p-CCC" />);
    await screen.findByText(/no longer waiting/);
    vi.mocked(api.listProposals).mockResolvedValue({ proposals: QUEUE, profile_id: null });
    await learnWho();
    expect(openCard()).toBe("CCC");
    expect(screen.queryByText(/no longer waiting/)).toBeNull();
  });

  it("does not say the one a notice asked for is gone after it was answered here", async () => {
    render(<SuggestionQueue sessionId="s-1" askedId="p-CCC" />);
    await waitFor(() => expect(openCard()).toBe("CCC"));
    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    vi.mocked(api.listProposals).mockResolvedValue({ proposals: QUEUE.filter((p) => p.id !== "p-CCC"), profile_id: null });
    await learnWho();
    expect(openCard()).toBe("DDD");
    expect(screen.queryByText(/no longer waiting/)).toBeNull();
  });
});
