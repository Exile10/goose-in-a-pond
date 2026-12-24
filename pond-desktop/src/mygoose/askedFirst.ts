import { useEffect, useState } from "react";

/** `items` with the one a notice asked for first; as they were when it is not among them. */
export function askedFirst<T extends { id: string }>(items: T[], id: string | null): T[] {
  const asked = items.find((item) => item.id === id);
  return asked ? [asked, ...items.filter((item) => item !== asked)] : items;
}

/**
 * Whether the one a notice asked for was missing from the list when it was first read (`items` is
 * null until then). Judged once per id, so acting on it here does not then report it gone.
 */
export function useAskedGone(items: { id: string }[] | null, id: string | null): boolean {
  const [judged, setJudged] = useState<{ id: string; gone: boolean } | null>(null);

  useEffect(() => {
    if (id === null || items === null || judged?.id === id) return;
    setJudged({ id, gone: !items.some((item) => item.id === id) });
  }, [items, id, judged]);

  return judged !== null && judged.id === id && judged.gone;
}
