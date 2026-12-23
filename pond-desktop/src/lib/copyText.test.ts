import { afterEach, describe, expect, it, vi } from "vitest";
import { copyText } from "./copyText";

afterEach(() => vi.unstubAllGlobals());

/** happy-dom has no `execCommand`. */
function withCommand(command: () => boolean) {
  Object.defineProperty(document, "execCommand", { value: command, configurable: true });
}

describe("copyText", () => {
  it("uses the clipboard", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { clipboard: { writeText } });
    expect(await copyText("hello")).toBe(true);
    expect(writeText).toHaveBeenCalledWith("hello");
  });

  it("falls back where the page is not a secure context, and cleans up", async () => {
    vi.stubGlobal("navigator", {});
    let copied: string | undefined;
    withCommand(() => {
      copied = document.querySelector("textarea")?.value;
      return true;
    });
    expect(await copyText("hello")).toBe(true);
    expect(copied).toBe("hello");
    expect(document.querySelector("textarea")).toBeNull();
  });

  it("answers false when nothing could copy", async () => {
    vi.stubGlobal("navigator", {});
    withCommand(() => false);
    expect(await copyText("hello")).toBe(false);
  });
});
