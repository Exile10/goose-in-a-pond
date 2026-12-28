import { afterEach, describe, expect, it, vi } from "vitest";
import { WebVoiceBackend } from "./WebVoiceBackend";
import { api } from "../../api/PondApiClient";

vi.mock("../../api/PondApiClient", () => ({ api: { transcribe: vi.fn() } }));

afterEach(() => vi.unstubAllGlobals());

it("says nothing more of a turn that was under way when it was destroyed", async () => {
  vi.mocked(api.transcribe).mockResolvedValue({ text: "when is the clinic" } as never);
  let answer: (chunk: string) => void = () => {};
  const body = new ReadableStream<Uint8Array>({
    start: (stream) => { answer = (chunk) => stream.enqueue(new TextEncoder().encode(chunk)); },
  });
  vi.stubGlobal("fetch", vi.fn(async (url: string) =>
    url.endsWith("/chat/stream") ? new Response(body) : new Response(null, { status: 503 })));
  vi.stubGlobal("AudioContext", class { state = "running"; close = async () => {}; });
  vi.spyOn(console, "warn").mockImplementation(() => {});
  vi.spyOn(console, "info").mockImplementation(() => {});
  const backend = new WebVoiceBackend("http://pond.test");
  const [onSessionId, onToolCall, onAgentToken] = [vi.fn(), vi.fn(), vi.fn()];
  Object.assign(backend, { onSessionId, onToolCall, onAgentToken });
  const turn = backend.runPipeline(new Blob([new Uint8Array(64)]), {
    sessionId: "s-theirs", serverUrl: "http://pond.test", thinkingTone: false,
  });
  answer('data: {"type":"text","content":"On "}\n');
  await vi.waitFor(() => expect(onAgentToken).toHaveBeenCalledTimes(1));

  answer('data: {"type":"tool_call","tool":"calendar"}\ndata: {"type":"text","content":"Monday"}\ndata: {"done":true,"session_id":"s-theirs"}\n');
  backend.destroy();
  await turn;
  expect(onAgentToken).toHaveBeenCalledTimes(1);
  expect(onToolCall).not.toHaveBeenCalled();
  expect(onSessionId).not.toHaveBeenCalled();
  vi.restoreAllMocks();
});

it("opens no microphone for the wake word once it was destroyed", () => {
  const getUserMedia = vi.fn(() => new Promise(() => {}));
  vi.stubGlobal("navigator", { mediaDevices: { getUserMedia } });
  const backend = new WebVoiceBackend("http://pond.test");
  backend.startWakeListener("goose", []);
  expect(getUserMedia).toHaveBeenCalledTimes(1);
  backend.destroy();
  backend.startWakeListener("goose", []);
  expect(getUserMedia).toHaveBeenCalledTimes(1);
});

describe("a conversation the pond says is not there", () => {
  const speak = async (sessionId?: string) => {
    vi.mocked(api.transcribe).mockResolvedValue({ text: "turn the porch light on" } as never);
    vi.stubGlobal("fetch", vi.fn(async () => new Response("{}", { status: 404 })));
    vi.spyOn(console, "error").mockImplementation(() => {});
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const backend = new WebVoiceBackend("http://pond.test");
    backend.onSessionId = vi.fn();
    backend.onError = vi.fn();
    await backend.runPipeline(new Blob([new Uint8Array(64)]), {
      sessionId,
      serverUrl: "http://pond.test",
      thinkingTone: false,
    });
    vi.restoreAllMocks();
    return backend;
  };

  it("is let go of, or every spoken turn after it is refused too", async () => {
    const backend = await speak("s-theirs");
    expect(backend.onSessionId).toHaveBeenCalledWith(null);
    expect(backend.onError).toHaveBeenCalledWith(
      expect.stringContaining("isn't available on this screen"),
    );
  });

  it("is not what a 404 means when no conversation was named", async () => {
    const backend = await speak();
    expect(backend.onSessionId).not.toHaveBeenCalled();
    expect(backend.onError).toHaveBeenCalledWith(expect.stringContaining("404"));
  });
});
