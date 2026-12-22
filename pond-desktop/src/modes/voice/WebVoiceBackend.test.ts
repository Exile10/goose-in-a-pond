import { afterEach, describe, expect, it, vi } from "vitest";
import { WebVoiceBackend } from "./WebVoiceBackend";
import { api } from "../../api/PondApiClient";

vi.mock("../../api/PondApiClient", () => ({ api: { transcribe: vi.fn() } }));

afterEach(() => vi.unstubAllGlobals());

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
