import { describe, it, expect, vi, afterEach, beforeEach } from "vitest";
import { act, render, screen, fireEvent, cleanup, waitFor } from "@testing-library/react";
import { Canvas } from "./Canvas";
import { api } from "../api/PondApiClient";
import { __resetViewerForTests, readViewer } from "../hooks/useViewer";
import { ApiError, type ChatEvent } from "../api/types";

vi.mock("../api/PondApiClient", () => ({
  api: {
    chatStream: vi.fn(),
    listTools: vi.fn().mockResolvedValue([]),
    getMcpResource: vi.fn(),
    transcribe: vi.fn(),
    deviceSelf: vi.fn(),
  },
}));

/** Whether the voice in the room has stopped. */
const spoken = vi.hoisted(() => ({ done: false }));
vi.mock("../modes/voice/webAudioUtils", async (original) => ({
  ...(await original<typeof import("../modes/voice/webAudioUtils")>()),
  advanceVad: () => spoken.done,
}));

const dispatch = vi.hoisted(() => vi.fn());
vi.mock("../state/useAppContext", () => ({
  useAppState: () => ({ serverOnline: true, sessionToken: "t", sessionId: null, serverUrl: "http://127.0.0.1:4000" }),
  useAppDispatch: () => dispatch,
}));

afterEach(cleanup);

const WAIT = "Your pond is busy with another conversation. Yours is next.";

describe("Canvas: a status never becomes the answer", () => {
  it("shows the waiting line apart from the answer, and the answer holds only the model's words", async () => {
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    vi.mocked(api.chatStream).mockReturnValue(
      (async function* () {
        yield { type: "status", content: "Agent working..." } as ChatEvent;
        yield { type: "status", content: WAIT, waiting: "another_conversation" } as ChatEvent;
        await gate;
        yield { type: "text", content: "Here you go." } as ChatEvent;
        yield { type: "done", done: true, session_id: "s1" } as ChatEvent;
      })() as never,
    );
    render(<Canvas />);
    fireEvent.change(screen.getByPlaceholderText("Ask anything…"), { target: { value: "hi" } });
    fireEvent.click(screen.getByLabelText("Send message"));

    const line = await screen.findByTestId("waiting-line");
    expect(line.textContent).toContain(WAIT);
    expect(screen.queryByText("Agent working...")).toBeNull();

    release();
    const answer = await screen.findByText("Here you go.");
    expect(answer.textContent).toBe("Here you go.");
    expect(document.body.textContent).not.toContain(WAIT);
    expect(screen.queryByTestId("waiting-line")).toBeNull();
  }, 30_000);
});

describe("Canvas: a conversation the pond says is not there", () => {
  it("is let go of, so the next message starts a new one", async () => {
    const send = (text: string) => {
      fireEvent.change(screen.getByPlaceholderText("Ask anything…"), { target: { value: text } });
      fireEvent.click(screen.getByLabelText("Send message"));
    };
    const answers = (text: string) =>
      (async function* () {
        yield { type: "text", content: text } as ChatEvent;
        yield { type: "done", done: true, session_id: "s1" } as ChatEvent;
      })() as never;
    const turns = vi.mocked(api.chatStream);
    turns.mockReset();
    turns.mockReturnValueOnce(answers("First answer."));
    turns.mockReturnValueOnce(
      (async function* () {
        throw new ApiError(404, "Session not found: s1");
      })() as never,
    );
    turns.mockReturnValueOnce(answers("Third answer."));
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});

    render(<Canvas />);
    send("one");
    await screen.findByText("First answer.");
    send("two");
    await screen.findByText(/isn't available on this screen/);
    send("three");
    await screen.findByText("Third answer.");

    expect(turns.mock.calls.map((call) => call[1])).toEqual([undefined, "s1", undefined]);
    warn.mockRestore();
  }, 30_000);
});

describe("Canvas: a reply that outlives the person who asked", () => {
  const seenAs = async (role: "member" | "guest" | null) => {
    vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role });
    await act(readViewer);
  };
  /** Asks twice, leaves Canvas while the second reply is coming, and lets `to` take over before it ends. */
  async function takenOver(from: "member" | null, to: "guest" | "member", end: () => ChatEvent) {
    __resetViewerForTests();
    await seenAs(from);
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    const hungUp = vi.fn();
    vi.mocked(api.chatStream).mockReturnValueOnce(
      (async function* () {
        yield { type: "text", content: "Hello." } as ChatEvent;
        yield { type: "done", done: true, session_id: "s0" } as ChatEvent;
      })() as never,
    ).mockReturnValueOnce(
      (async function* () {
        try {
          yield { type: "text", content: "The doctor said" } as ChatEvent;
          await gate;
          yield end();
          yield { type: "text", content: " more" } as ChatEvent;
        } finally {
          hungUp();
        }
      })() as never,
    );
    const { unmount } = render(<Canvas />);
    const send = () => {
      fireEvent.change(screen.getByPlaceholderText("Ask anything…"), { target: { value: "hi" } });
      fireEvent.click(screen.getByLabelText("Send message"));
    };
    send();
    await screen.findByText("Hello.");
    await act(async () => {});
    send();
    await screen.findByText("The doctor said");
    dispatch.mockClear();
    unmount();
    await seenAs(to);
    release();
    await waitFor(() => expect(hungUp).toHaveBeenCalled());
    await act(async () => {});
  }
  const done = () => ({ type: "done", done: true, session_id: "s1", model_name: "m", model_role: "chat" }) as ChatEvent;
  const refused = (): ChatEvent => { throw new ApiError(404, "Session not found: s1"); };

  it.each([["ends", done], ["is refused", refused]] as const)("does not touch the next person's session when it %s", async (_how, end) => {
    await takenOver("member", "guest", end);
    expect(dispatch).not.toHaveBeenCalled();
  });

  it("is still theirs when a visitor becomes a member", async () => {
    await takenOver(null, "member", done);
    expect(dispatch).toHaveBeenCalledWith({ type: "SET_SESSION_ID", payload: "s1" });
  });
});

describe("Canvas: a recording that outlives the person who began it", () => {
  const seenAs = async (role: "member" | "guest") => {
    vi.mocked(api.deviceSelf).mockResolvedValue({ device_id: "d1", profile: null, role });
    await act(readViewer);
  };
  const stopMic = vi.fn();
  let heard: (result: { text: string }) => void;

  beforeEach(() => {
    __resetViewerForTests();
    vi.clearAllMocks();
    spoken.done = false;
    const node = () => ({ connect: vi.fn(), disconnect: vi.fn(), getFloatTimeDomainData: vi.fn() });
    vi.stubGlobal("AudioContext", class {
      sampleRate = 16_000;
      state = "running";
      createMediaStreamSource = node;
      createAnalyser = node;
      createScriptProcessor = node;
      close = async () => {};
    });
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia: async () => ({ getTracks: () => [{ stop: stopMic }] }) },
    });
    vi.mocked(api.transcribe).mockReturnValue(new Promise((resolve) => { heard = resolve as typeof heard; }));
    vi.mocked(api.chatStream).mockReturnValue(
      (async function* () { yield { type: "text", content: "Rest." } as ChatEvent; })() as never,
    );
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    Reflect.deleteProperty(navigator, "mediaDevices");
  });

  const record = async () => {
    render(<Canvas />);
    fireEvent.click(screen.getByLabelText("Switch to voice"));
    await act(async () => {
      fireEvent.click(screen.getByLabelText("Tap to speak"));
    });
  };

  it("stops listening, and asks for no words, when they are made a guest while speaking", async () => {
    await seenAs("member");
    await record();
    await seenAs("guest");
    await waitFor(() => expect(stopMic).toHaveBeenCalled());
    expect(api.transcribe).not.toHaveBeenCalled();
    expect(api.chatStream).not.toHaveBeenCalled();
  });

  it.each([["member", "guest", 0], ["guest", "member", 1]] as const)("begun by a %s and heard once a %s is looking: %i sent", async (from, to, sent) => {
    await seenAs(from);
    await record();
    spoken.done = true;
    await waitFor(() => expect(api.transcribe).toHaveBeenCalled());
    await seenAs(to);
    await act(async () => heard({ text: "what did the doctor say" }));
    expect(api.chatStream).toHaveBeenCalledTimes(sent);
  });
});
