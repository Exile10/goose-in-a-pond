import { useState } from "react";
import { ThumbsDown, ThumbsUp } from "lucide-react";
import { useTranslation } from "react-i18next";
import { api } from "../api/PondApiClient";
import { ApiError } from "../api/types";
import { patchMessage } from "../state/chatRunStore";

/** The pond's 409 when it has no member to record a rating for. */
function isNotLinked(e: unknown): boolean {
  return e instanceof ApiError && e.status === 409 && (e.body as { reason?: unknown } | undefined)?.reason === "not_linked";
}

interface AnswerVoteProps {
  /** The bubble's local id, so the vote can be written back to it. */
  localId: number;
  /** session_messages.id; an answer the pond has not named yet cannot be rated. */
  messageId: string | undefined;
  sessionId: string | undefined;
  /** The reader's own vote. `undefined` when the pond says nothing of votes, so none are offered. */
  liked: boolean | null | undefined;
}

/** Thumbs up and down under an answer. Pressing the chosen one again clears it. */
export function AnswerVote({ localId, messageId, sessionId, liked }: AnswerVoteProps) {
  const { t } = useTranslation();
  const [saving, setSaving] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  if (!messageId || !sessionId || liked === undefined) return null;

  async function vote(choice: boolean) {
    if (!messageId || !sessionId) return;
    const next = liked === choice ? null : choice;
    setProblem(null);
    setSaving(true);
    patchMessage(localId, { liked: next });
    try {
      await api.setMessageFeedback(sessionId, messageId, next);
    } catch (e) {
      console.error("Could not save a rating:", e);
      patchMessage(localId, { liked });
      setProblem(t(isNotLinked(e) ? "feedback.notLinked" : "feedback.notSaved"));
    } finally {
      setSaving(false);
    }
  }

  return (
    <div className="ch-vote" role="group" aria-label={t("feedback.rate")}>
      <button
        type="button"
        className={`ch-bubble__action${liked === true ? " ch-bubble__action--liked" : ""}`}
        title={t("feedback.good")}
        aria-label={t("feedback.good")}
        aria-pressed={liked === true}
        disabled={saving}
        onClick={() => void vote(true)}
      >
        <ThumbsUp size={13} aria-hidden />
      </button>
      <button
        type="button"
        className={`ch-bubble__action${liked === false ? " ch-bubble__action--disliked" : ""}`}
        title={t("feedback.bad")}
        aria-label={t("feedback.bad")}
        aria-pressed={liked === false}
        disabled={saving}
        onClick={() => void vote(false)}
      >
        <ThumbsDown size={13} aria-hidden />
      </button>
      {problem && <span className="ch-vote__problem" role="alert">{problem}</span>}
    </div>
  );
}
