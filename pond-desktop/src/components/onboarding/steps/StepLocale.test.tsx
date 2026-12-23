import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, renderHook, screen, cleanup, act } from "@testing-library/react";

vi.mock("../../../api/PondApiClient", () => ({
  api: {
    getSettings: vi.fn(),
    updateSettings: vi.fn(),
    updateProfilePrefs: vi.fn(),
    createProfile: vi.fn(),
    recordOnboardingStep: vi.fn(),
  },
}));

import { StepLocale } from "./StepLocale";
import { OnboardingProvider } from "../OnboardingContext";
import { useOnboardingPersist } from "../hooks/useOnboardingPersist";
import { DEFAULT_DRAFT } from "../onboarding.constants";
import { api } from "../../../api/PondApiClient";

const showStep = () =>
  render(
    <OnboardingProvider>
      <StepLocale />
    </OnboardingProvider>,
  );

beforeEach(() => {
  localStorage.clear();
  vi.clearAllMocks();
  vi.mocked(api.getSettings).mockResolvedValue({ primary_profile_id: "p1" } as never);
});
afterEach(() => {
  cleanup();
  localStorage.clear();
});

describe("the language step", () => {
  it("shows the saved language after a reload, so Continue does not put it back to English", async () => {
    const { result } = renderHook(() => useOnboardingPersist());
    await act(async () => {
      await result.current.persist("locale", { ...DEFAULT_DRAFT, language: "sw" }, new Set(["language"]));
    });
    expect(api.updateProfilePrefs).toHaveBeenCalledWith("p1", { language: "sw" });

    showStep();
    expect(await screen.findByDisplayValue(/swahili/i)).toBeTruthy();
  });

  it("makes no member for a language that was only shown", async () => {
    vi.mocked(api.getSettings).mockResolvedValue({} as never);
    const { result } = renderHook(() => useOnboardingPersist());
    await act(async () => {
      await result.current.persist("locale", DEFAULT_DRAFT, new Set());
    });
    expect(api.createProfile).not.toHaveBeenCalled();
  });
});
