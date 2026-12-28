import { expect, it } from "vitest";
import { renderHook } from "@testing-library/react";
import { askedFirst, useAskedGone } from "./askedFirst";

const items = [{ id: "a" }, { id: "b" }, { id: "c" }];

it("moves the one asked for to the front and keeps the rest in order", () => {
  expect(askedFirst(items, "c").map((i) => i.id)).toEqual(["c", "a", "b"]);
});

it("leaves the list alone when none was asked for, or it is gone", () => {
  expect(askedFirst(items, null)).toBe(items);
  expect(askedFirst(items, "z")).toBe(items);
});

it("tells one that was gone from the start from one acted on here", () => {
  const seen = renderHook(({ list }) => useAskedGone(list, "a"), { initialProps: { list: null as typeof items | null } });
  expect(seen.result.current).toBe(false);
  seen.rerender({ list: items });
  seen.rerender({ list: items.slice(1) });
  expect(seen.result.current).toBe(false);

  expect(renderHook(() => useAskedGone(items, "z")).result.current).toBe(true);
  expect(renderHook(() => useAskedGone(items, null)).result.current).toBe(false);
});
