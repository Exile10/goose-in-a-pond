import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "../i18n";
import { DispatchCtx, StateCtx } from "../state/useAppContext";
import { buildInitialState } from "../state/reducer";
import { SignedOutNotice } from "./SignedOutNotice";

afterEach(() => cleanup());

function shownWhen(signedOut: boolean) {
  const dispatch = vi.fn();
  render(
    <StateCtx.Provider value={{ ...buildInitialState(), signedOut }}>
      <DispatchCtx.Provider value={dispatch}>
        <SignedOutNotice />
      </DispatchCtx.Provider>
    </StateCtx.Provider>,
  );
  return dispatch;
}

it("says the dashboard was signed out until it is dismissed", () => {
  const dispatch = shownWhen(true);
  expect(screen.getByRole("status").textContent).toMatch(/signed out.*linked to no one/);
  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(dispatch).toHaveBeenCalledWith({ type: "SET_SIGNED_OUT", payload: false });
});

it("says nothing otherwise", () => {
  shownWhen(false);
  expect(screen.queryByRole("status")).toBeNull();
});
