import { useEffect, useState } from "react";
import { useViewerTurn, viewerTurn } from "./useViewer";

/** By chat box, while its page is up. */
const drafts = new Map<string, string>();

/**
 * What is typed in a chat box. A page may start over when this browser becomes someone else's, so
 * the draft is carried across that. Leaving the page forgets it.
 */
export function useChatDraft(box: string) {
  const turn = useViewerTurn();
  const draft = useState(() => drafts.get(box) ?? "");
  const [text] = draft;
  useEffect(() => {
    drafts.set(box, text);
    return () => {
      if (viewerTurn() === turn) drafts.delete(box);
    };
  }, [box, text, turn]);
  return draft;
}
