import { afterEach, describe, expect, it, vi } from "vitest";
import { WebVoiceBackend } from "./WebVoiceBackend";

afterEach(() => vi.unstubAllGlobals());

describe("a microphone granted after the recording was given up", () => {
  /** A recording waiting for the browser's answer, or, with `grant` called, for the audio to resume. */
  function waiting() {
    const stop = vi.fn();
    let grant: () => void = () => {};
    let resume: () => void = () => {};
    const close = vi.fn(async () => {});
    const createMediaStreamSource = vi.fn(() => { throw new Error("listened to"); });
    const getUserMedia = vi.fn(() => new Promise((resolve) => {
      grant = () => resolve({ getTracks: () => [{ stop }] });
    }));
    vi.stubGlobal("navigator", { mediaDevices: { getUserMedia } });
    vi.stubGlobal("AudioContext", class {
      state = "suspended";
      resume = () => new Promise<void>((resolve) => { resume = resolve; });
      close = close;
      createMediaStreamSource = createMediaStreamSource;
    });
    const backend = new WebVoiceBackend("http://pond.test");
    const recorded = backend.recordWithVad();
    return { backend, recorded, stop, close, getUserMedia, createMediaStreamSource, grant: () => grant(), resume: () => resume() };
  }

  it.each(["destroy", "abortRecording"] as const)("is closed at once after %s", async (giveUp) => {
    const w = waiting();
    w.backend[giveUp]();
    w.grant();
    expect(await w.recorded).toBeNull();
    expect(w.stop).toHaveBeenCalledTimes(1);
    expect(w.createMediaStreamSource).not.toHaveBeenCalled();
  });

  it("is closed too when the audio was still starting", async () => {
    const w = waiting();
    w.grant();
    await new Promise((resolve) => setTimeout(resolve));
    w.backend.destroy();
    w.close.mockClear();
    w.resume();
    expect(await w.recorded).toBeNull();
    expect(w.stop).toHaveBeenCalledTimes(1);
    expect(w.close).toHaveBeenCalledTimes(1);
    expect(w.createMediaStreamSource).not.toHaveBeenCalled();
  });

  it("is not asked for by a backend already destroyed", async () => {
    const w = waiting();
    w.backend.destroy();
    w.grant();
    await w.recorded;
    expect(await w.backend.recordWithVad()).toBeNull();
    expect(w.getUserMedia).toHaveBeenCalledTimes(1);
  });
});
