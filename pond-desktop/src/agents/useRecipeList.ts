import { useCallback, useEffect, useState } from "react";
import { api } from "../api/PondApiClient";
import type { AgentRecipe } from "../api/types";
import { forThisViewer, useViewer } from "../hooks/useViewer";

/**
 * The household's recipes, with the loading and error state both screens draw the same way. The
 * pond sends a visitor only their own, so `viewer` says whether the list may not be all of them.
 */
export function useRecipeList() {
  const [recipes, setRecipes] = useState<AgentRecipe[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const { viewer, turn } = useViewer();

  const reload = useCallback(() => {
    setLoading(true);
    setError(null);
    forThisViewer(api.listRecipes())
      .then((res) => setRecipes(Array.isArray(res) ? res : []))
      .catch((e) => setError(e instanceof Error ? e.message : String(e)))
      .finally(() => setLoading(false));
  }, []);

  useEffect(() => {
    reload();
  }, [reload, turn]);

  return { recipes, viewer, loading: loading || viewer === null, error, setError, reload };
}
