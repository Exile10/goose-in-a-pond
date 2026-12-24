import { useEffect, useId, useState } from "react";
import i18n from "../i18n";
import { ApiError } from "../api/types";
import { MAX_PIN_DIGITS, pinProblem } from "../network/pairingLockView";

/** The fewest digits the pond takes for this PIN; it checks for itself, this only gates the button. */
const MIN_PIN_DIGITS = 6;

interface Props {
  /** Resolves once the pond took the PIN and linked the dashboard. */
  submit: (pin: string) => Promise<void>;
  /** Read the link again: it was made, or what this form was offered on is no longer so. */
  refresh: () => void;
}

type Refusal = { error?: string; tries_left?: number; retry_after_secs?: number };

const refusalOf = (err: unknown): Refusal =>
  err instanceof ApiError && typeof err.body === "object" && err.body !== null ? (err.body as Refusal) : {};

function coolingText(secs: number): string {
  return secs > 90
    ? i18n.t("dashboardLink.coolingMinutes", { count: Math.ceil(secs / 60) })
    : i18n.t("dashboardLink.cooling", { count: secs });
}

/**
 * The pairing PIN in place of an answer on a phone: the one the pairing lock keeps, with its tries
 * and its waits, so a wrong one here counts for a phone pairing too.
 */
export function DashboardLinkPin({ submit, refresh }: Props) {
  const [open, setOpen] = useState(false);
  const [pin, setPin] = useState("");
  const [checking, setChecking] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [coolingSecs, setCoolingSecs] = useState(0);
  const id = useId();

  useEffect(() => {
    if (coolingSecs <= 0) return;
    const timer = setTimeout(() => setCoolingSecs((left) => left - 1), 1000);
    return () => clearTimeout(timer);
  }, [coolingSecs]);

  if (!open) {
    return (
      <button type="button" className="dlink__member dlink__usePin" onClick={() => setOpen(true)}>
        {i18n.t("dashboardLink.usePin")}
      </button>
    );
  }

  const ready = !checking && coolingSecs <= 0 && pinProblem(pin, MIN_PIN_DIGITS) === null;

  const send = async () => {
    if (!ready) return;
    setChecking(true);
    setProblem(null);
    try {
      await submit(pin);
      refresh();
    } catch (err) {
      const { error, tries_left, retry_after_secs } = refusalOf(err);
      // The status and the pond's code only: what was typed stays out of the console.
      console.warn("The pairing PIN did not link this dashboard:", error ?? err);
      if (error === "wrong_pin") {
        setProblem(
          tries_left === undefined
            ? i18n.t("dashboardLink.wrongPin")
            : i18n.t("dashboardLink.wrongPinLeft", { count: tries_left }),
        );
      } else if (error === "pin_cooling") {
        setCoolingSecs(retry_after_secs ?? 30);
      } else if (err instanceof ApiError && err.status === 409) {
        // Linked from a phone meanwhile, or the PIN was removed: the notice says which.
        refresh();
      } else if (error === "pairing_requires_lan") {
        setProblem(i18n.t("dashboardLink.needsHome"));
      } else {
        setProblem(i18n.t("dashboardLink.pinFailed"));
      }
    } finally {
      setPin("");
      setChecking(false);
    }
  };

  const close = () => {
    setOpen(false);
    setPin("");
    setProblem(null);
  };

  const note = coolingSecs > 0 ? coolingText(coolingSecs) : problem;
  return (
    <form
      className="dlink__pinForm"
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
    >
      <label className="dlink__text" htmlFor={`${id}-pin`}>{i18n.t("dashboardLink.pinLabel")}</label>
      <input
        id={`${id}-pin`}
        className="dlink__pin"
        type="password"
        inputMode="numeric"
        autoComplete="off"
        autoFocus
        maxLength={MAX_PIN_DIGITS}
        value={pin}
        aria-describedby={note ? `${id}-hint ${id}-note` : `${id}-hint`}
        onChange={(e) => {
          setPin(e.target.value.replace(/\D/g, ""));
          setProblem(null);
        }}
      />
      <p className="dlink__text" id={`${id}-hint`}>{i18n.t("dashboardLink.pinHint")}</p>
      {note && (
        // Not announced while it counts down, or a screen reader would read it every second.
        <p className="dlink__text" id={`${id}-note`} {...(coolingSecs > 0 ? { "aria-live": "off" as const } : { role: "alert" })}>
          {note}
        </p>
      )}
      <div className="dlink__members">
        <button type="submit" className="dlink__member" disabled={!ready} aria-busy={checking}>
          {i18n.t("dashboardLink.linkWithPin")}
        </button>
        <button type="button" className="dlink__member" onClick={close}>
          {i18n.t("dashboardLink.keepWaiting")}
        </button>
      </div>
    </form>
  );
}
