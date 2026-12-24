import { useEffect, useState } from "react";
import type { RequestedPlace } from "./householdNotices";
import { useAppDispatch, useAppState } from "./useAppContext";

type Kind = RequestedPlace["kind"];
type PlaceOf<K extends Kind> = Extract<RequestedPlace, { kind: K }>;

function isOneOf<K extends Kind>(place: RequestedPlace, kinds: readonly K[]): place is PlaceOf<K> {
  return (kinds as readonly Kind[]).includes(place.kind);
}

/**
 * The thing a notice asked this screen to open, among the `kinds` it can show; null when none. It
 * is taken from the app's state once, so coming back to the screen later starts where it always
 * does, and it keeps its identity while the screen is up, so an effect on it runs once per request.
 */
export function useRequestedPlace<K extends Kind>(...kinds: K[]): PlaceOf<K> | null {
  const { requestedPlace } = useAppState();
  const dispatch = useAppDispatch();
  const [taken, setTaken] = useState<PlaceOf<K> | null>(null);
  const asked = requestedPlace && isOneOf(requestedPlace, kinds) ? requestedPlace : null;

  useEffect(() => {
    if (!asked) return;
    setTaken(asked);
    dispatch({ type: "TAKE_PLACE_REQUEST" });
  }, [asked, dispatch]);

  return asked ?? taken;
}
