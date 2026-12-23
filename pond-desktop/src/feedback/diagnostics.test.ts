import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../api/PondApiClient", () => ({
  api: { getSystemInfo: vi.fn(), getActiveRoles: vi.fn(), listLogs: vi.fn() },
}));

import { version } from "../../package.json";
import { api } from "../api/PondApiClient";
import { ApiError } from "../api/types";
import { collectDiagnostics, modelName } from "./diagnostics";

const INFO = {
  hostname: "aminas-pond", lan_address: "192.168.1.10", tailnet_address: "100.64.0.7", https_port: 4443,
  tls_spki_sha256: "f00d", port: 4000, version: "0.2.0", platform: "linux", arch: "aarch64",
};

beforeEach(() => {
  vi.spyOn(console, "info").mockImplementation(() => {});
  vi.spyOn(console, "warn").mockImplementation(() => {});
  vi.mocked(api.getSystemInfo).mockResolvedValue(INFO);
  vi.mocked(api.getActiveRoles).mockResolvedValue({ chat: { provider: "local", model: "gemma-4-E4B-it" } } as never);
  vi.mocked(api.listLogs).mockResolvedValue([]);
});
afterEach(() => vi.restoreAllMocks());

describe("collecting diagnostics", () => {
  it("holds the versions, platform, model and errors, and nothing else the Pond answered", async () => {
    vi.mocked(api.listLogs).mockResolvedValue([
      { id: 9, timestamp: "2026-12-23T08:00:00Z", level: "ERROR", source: "pond_server", message: "could not reach 192.168.1.10" },
    ]);
    const { text, errors, incomplete } = await collectDiagnostics();
    expect(text.split("\n")).toEqual([
      expect.stringMatching(new RegExp(`^Dashboard: ${version.replace(/\./g, "\\.")} \\(browser, \\S+\\)$`)),
      "Pond: 0.2.0 (linux aarch64)",
      "Model: gemma-4-E4B-it",
      "Recent errors, newest first:",
      "- pond_server: could not reach [hidden]",
    ]);
    expect({ errors, incomplete }).toEqual({ errors: "included", incomplete: false });
    for (const secret of ["aminas-pond", "192.168", "100.64", "4443", "f00d", "2026"]) expect(text).not.toContain(secret);
  });

  it.each([401, 403])("leaves the errors out and says so when the Pond answers %i", async (status) => {
    vi.mocked(api.listLogs).mockRejectedValue(new ApiError(status, "owner only"));
    const { text, errors } = await collectDiagnostics();
    expect(errors).toBe("refused");
    expect(text).toContain("Recent errors: left out, the Pond did not allow it");
    expect(text).toContain("Pond: 0.2.0");
  });

  it("still answers when the Pond cannot be reached at all", async () => {
    for (const call of [api.getSystemInfo, api.getActiveRoles, api.listLogs]) {
      vi.mocked(call).mockRejectedValue(new TypeError("Failed to fetch"));
    }
    const { text, errors, incomplete } = await collectDiagnostics();
    expect({ errors, incomplete }).toEqual({ errors: "failed", incomplete: true });
    expect(text).toContain("Pond: unknown (unknown unknown)");
  });

  it("says details are missing when a signed-out caller gets no version", async () => {
    vi.mocked(api.getSystemInfo).mockResolvedValue({ https_port: 4443 } as never);
    expect((await collectDiagnostics()).incomplete).toBe(true);
  });

  it("hides a version or platform that is not one", async () => {
    vi.mocked(api.getSystemInfo).mockResolvedValue({ ...INFO, version: "10.0.0.4", platform: "aminas-pond.local" });
    const { text } = await collectDiagnostics();
    expect(text).toContain("Pond: [hidden] ([hidden] aarch64)");
  });
});

describe("a model's name", () => {
  it.each([
    ["gemma-4-E4B-it", "gemma-4-E4B-it"],
    ["bartowski/Llama-3.2-3B:Q4_K_M", "Llama-3.2-3B:Q4_K_M"],
    ["/Users/amina/models/qwen.gguf", "qwen.gguf"],
    ["C:\\Users\\Amina\\qwen.gguf", "qwen.gguf"],
    ["http://aminas-pond:11434", "[hidden]"],
    ["192.168.1.10:8080", "[hidden]"],
    ["aminas-pond.local", "[hidden]"],
    ["amina@example.org", "[hidden]"],
    ["model for Amina", "[hidden]"],
    [`key-${"aB3d".repeat(10)}`, "[hidden]"],
    ["", "unknown"],
    [null, "unknown"],
  ])("%s", (model, expected) => {
    expect(modelName(model)).toBe(expected);
  });
});
