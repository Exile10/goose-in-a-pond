// One line over whatever is open, once this dashboard was signed out and signed itself back in: the
// pages of the member it was linked to have just gone, and nothing else says why.

import { X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { useAppDispatch, useAppState } from "../state/useAppContext";

export function SignedOutNotice() {
  const { t } = useTranslation();
  const { signedOut } = useAppState();
  const dispatch = useAppDispatch();
  if (!signedOut) return null;
  return (
    <div style={styles.bar} role="status">
      <span>{t("signIn.signedOut")}</span>
      <button
        type="button"
        style={styles.dismiss}
        aria-label={t("signIn.dismissSignedOut")}
        onClick={() => dispatch({ type: "SET_SIGNED_OUT", payload: false })}
      >
        <X size={18} aria-hidden />
      </button>
    </div>
  );
}

const styles: Record<string, React.CSSProperties> = {
  bar: {
    position: "fixed",
    top: "12px",
    left: "50%",
    transform: "translateX(-50%)",
    zIndex: 9000,
    display: "flex",
    alignItems: "center",
    gap: "8px",
    maxWidth: "calc(100% - 24px)",
    padding: "4px 4px 4px 16px",
    border: "1px solid var(--border-hairline, rgba(23, 22, 22, 0.12))",
    borderRadius: "12px",
    background: "var(--color-bg)",
    fontFamily: "var(--font-body)",
    fontSize: "14px",
    lineHeight: 1.5,
  },
  dismiss: {
    display: "grid",
    placeItems: "center",
    flexShrink: 0,
    width: "44px",
    height: "44px",
    border: "none",
    background: "none",
    color: "inherit",
    cursor: "pointer",
  },
};
