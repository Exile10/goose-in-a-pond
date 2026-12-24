// The suggestion a notice asked for reaches Home's queue, on both of Home's surfaces.

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

const dispatch = vi.hoisted(() => vi.fn());
vi.mock("../state/useAppContext", () => ({
  useAppState: () => ({ sessionId: "s1", requestedPlace: PLACE }),
  useAppDispatch: () => dispatch,
}));
vi.mock("../hub/primitives/SuggestionQueue", () => ({
  SuggestionQueue: ({ askedId }: { askedId?: string | null }) => <p>asked for {askedId}</p>,
}));
vi.mock("../hub/primitives/SuggestionChips", () => ({ SuggestionChips: () => null }));

import { HomeView } from "../hub/views/Home";
import { Dashboard } from "./Dashboard";

const PLACE = { kind: "proposal", proposalId: "p-1" };

afterEach(cleanup);

it.each([
  ["the classic Home", <Dashboard key="classic" />],
  ["the hub's Home", <HomeView key="hub" />],
])("%s opens it and takes the request", (_, home) => {
  render(home);
  expect(screen.getByText("asked for p-1")).toBeTruthy();
  expect(dispatch).toHaveBeenCalledWith({ type: "TAKE_PLACE_REQUEST" });
});
