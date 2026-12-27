import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { api } from "../api/PondApiClient";
import type { DeviceSelf, PromptTemplate } from "../api/types";
import { PromptsDetail } from "../hub/views/settings/Prompts";
import { Prompts } from "./Prompts";

const NOT_SHOWN = "Not shown on this device";

const SHIPPED: PromptTemplate = { name: "concise", content: "Shipped concise.", is_system: true, is_customized: false, factory_version: 7, updated_at: "2026-12-01" };
/** An edited built-in and a template of the household's own, as the household reads them. */
const EDITED: PromptTemplate = { name: "balanced", content: "Call Gran at six.", is_system: true, is_customized: true, factory_version: 6, updated_at: "2026-12-01" };
const OWN: PromptTemplate = { name: "bedtime", content: "Whisper after nine.", is_system: false, is_customized: true, factory_version: 0, updated_at: "2026-12-01" };
/** The same three as the pond sends them to a visitor. */
const TO_A_VISITOR = [{ ...EDITED, content: "Shipped balanced.", updated_at: "" }, SHIPPED, { ...OWN, content: "", updated_at: "" }];

function answer(role: DeviceSelf["role"], prompts: PromptTemplate[]) {
  vi.spyOn(api, "deviceSelf").mockResolvedValue({ device_id: "d1", profile: null, role });
  vi.spyOn(api, "listPrompts").mockResolvedValue(prompts);
}

beforeEach(() => {
  vi.restoreAllMocks();
  vi.spyOn(api, "getSettings").mockResolvedValue({ prompt_style: "balanced" } as never);
});
afterEach(cleanup);

describe.each([
  { screenName: "the Prompts section", ui: <Prompts />, editor: "Prompt editor", save: /^Save/, reset: /^Reset/, own: /^bedtime/, shipped: /^Concise/, role: "tab" },
  { screenName: "the hub's Prompts page", ui: <PromptsDetail go={() => {}} />, editor: "System prompt editor", save: "Save prompt", reset: "Reset prompt to default", own: "bedtime", shipped: "Concise", role: "button" },
] as const)("$screenName", ({ ui, editor, save, reset, own, shipped, role }) => {
  const pick = (name: string | RegExp) => fireEvent.click(screen.getByRole(role, { name }));
  const text = () => screen.getByLabelText<HTMLTextAreaElement>(editor).value;

  async function show() {
    render(ui);
    await screen.findByRole(role, { name: own });
  }

  it.each(["guest", null] as const)("says a text the pond kept from a visitor (%s) is not shown, and offers no way to write over it", async (visitor) => {
    answer(visitor, TO_A_VISITOR);
    await show();
    for (const name of [null, own]) {
      if (name) pick(name);
      expect(screen.getByText(NOT_SHOWN)).toBeTruthy();
      expect(screen.queryByLabelText(editor)).toBeNull();
      expect(screen.queryByText("Shipped balanced.")).toBeNull();
      expect(screen.queryByText(/newer built-in version/)).toBeNull();
      expect(screen.queryByRole("button", { name: save })).toBeNull();
      expect(screen.queryByRole("button", { name: reset })).toBeNull();
    }
    pick(shipped);
    expect(text()).toBe("Shipped concise.");
    expect(screen.queryByText(NOT_SHOWN)).toBeNull();
  });

  it("shows the household its own words", async () => {
    answer("member", [EDITED, SHIPPED, OWN]);
    await show();
    expect(text()).toBe("Call Gran at six.");
    pick(own);
    expect(text()).toBe("Whisper after nine.");
    expect(screen.queryByText(NOT_SHOWN)).toBeNull();
  });

  it("reads the texts again and drops the draft once the browser is a member's", async () => {
    answer("guest", TO_A_VISITOR);
    await show();
    pick(shipped);
    fireEvent.change(screen.getByLabelText(editor), { target: { value: "A guest's draft." } });

    answer("member", [EDITED, { ...SHIPPED, content: "Be brief with Gran." }, OWN]);
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    await screen.findByRole(role, { name: own });
    expect(text()).toBe("Call Gran at six.");
    pick(shipped);
    expect(text()).toBe("Be brief with Gran.");
    expect(screen.queryByText("Unsaved")).toBeNull();
  });
});
