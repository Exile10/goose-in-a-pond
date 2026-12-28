import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { VoiceBackend } from "./VoiceBackend";

const { state, backends } = vi.hoisted(() => ({
  state: { serverUrl: "http://pond.test", voiceState: "idle", voiceRequestId: 0, transcript: [] as unknown[] },
  backends: [] as VoiceBackend[],
}));
const dispatch = vi.hoisted(() => vi.fn());
vi.mock("../../api/PondApiClient", () => ({ api: { getSettings: vi.fn() } }));
vi.mock("../../state/useAppContext", () => ({ useAppState: () => state, useAppDispatch: () => dispatch }));
vi.mock("./VoiceBackend", () => ({
  createVoiceBackend: async () => {
    const backend = { startWakeListener: vi.fn(), stopWakeListener: vi.fn(), destroy: vi.fn() } as unknown as VoiceBackend;
    backends.push(backend);
    return backend;
  },
}));

import { api } from "../../api/PondApiClient";
import { useVoicePipeline } from "./useVoicePipeline";

const WAITS = { type: "SET_VOICE_STATE", payload: "wait" };

/** Voice mode open with a backend, and the read of the wake word's variants still under way. */
async function open() {
  let end: (how: string) => void = () => {};
  vi.mocked(api.getSettings)
    .mockResolvedValueOnce({ voice_wake_word: "goose" } as never)
    .mockReturnValueOnce(new Promise((resolve, reject) => {
      end = (how) => (how === "answers"
        ? resolve({ voice_wake_word_transcriptions: ["goos"] } as never)
        : reject(new Error("offline")));
    }));
  const hook = renderHook(() => useVoicePipeline());
  await act(async () => {});
  expect(api.getSettings).toHaveBeenCalledTimes(2);
  dispatch.mockClear();
  return { ...hook, end: (how: string) => act(async () => end(how)) };
}

beforeEach(() => {
  vi.resetAllMocks();
  state.serverUrl = "http://pond.test";
  backends.length = 0;
});
afterEach(cleanup);

it.each([["answers", ["goos"]], ["fails", []]])("listens for the wake word when the read of its variants %s", async (how, variants) => {
  const { end } = await open();
  await end(how);
  expect(backends[0].startWakeListener).toHaveBeenCalledExactlyOnceWith("goose", variants);
  expect(dispatch).toHaveBeenCalledWith(WAITS);
});

it.each(["answers", "fails"])("does not listen when voice mode closed before the read %s", async (how) => {
  const { unmount, end } = await open();
  unmount();
  await end(how);
  expect(backends[0].startWakeListener).not.toHaveBeenCalled();
  expect(dispatch).not.toHaveBeenCalledWith(WAITS);
});

it.each(["answers", "fails"])("does not listen on a backend that was replaced before the read %s", async (how) => {
  const { rerender, end } = await open();
  state.serverUrl = "http://moved.test";
  rerender();
  await act(async () => {});
  expect(backends).toHaveLength(2);
  await end(how);
  expect(backends[0].startWakeListener).not.toHaveBeenCalled();
  expect(dispatch).not.toHaveBeenCalledWith(WAITS);
});
