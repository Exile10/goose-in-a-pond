import { useCallback, useEffect, useRef, useState } from "react";
import i18n from "../i18n";
import { viewerMayHaveChanged } from "../hooks/useViewer";
import type { DashboardLink, DashboardLinkRequested, DashboardLinkTold } from "../api/types";
import { DashboardLinkPin } from "./DashboardLinkPin";
import "../styles/dashboard-link.css";

/** What the notice needs from the API, so a test can stand in for it. */
export interface DashboardLinkApi {
  dashboardLink(): Promise<DashboardLink>;
  requestDashboardLink(profileId: string): Promise<DashboardLinkRequested>;
  linkDashboardWithPin(profileId: string, pin: string): Promise<void>;
}

interface Props {
  api: DashboardLinkApi;
  /** The dashboard became a member's: their conversations can be read now. */
  onLinked: () => void;
  /** How often a waiting request is checked, in ms. */
  pollMs?: number;
}

/** Outlives the notice: the answer may come on a phone while another page is up here. */
let lastReadUnlinked = false;

/** `told` is empty after a reload: the pond keeps the request, not who heard of it. */
type Asked = { id: string; name: string; told: DashboardLinkTold[] };

const nameOf = (name: string | null) => name ?? i18n.t("dashboardLink.unnamed");
const ownerNameOf = (link: DashboardLink) => link.main_member?.name ?? i18n.t("dashboardLink.unnamedOwner");

function waitingFor(asked: Asked, link: DashboardLink): string {
  return link.main_member && link.main_member.id !== asked.id
    ? i18n.t("dashboardLink.waitingEither", { owner: ownerNameOf(link), name: asked.name })
    : i18n.t("dashboardLink.waiting", { name: asked.name });
}

/**
 * A dashboard that belongs to nobody reads only the conversations bound to nobody. This says so,
 * and lets the person link it to one member the way a phone pairs: that member or the main member
 * accepts on a phone, or the pairing PIN is typed here. Standing at the dashboard is never enough
 * to read someone's conversations.
 */
export function DashboardLinkNotice({ api, onLinked, pollMs = 5000 }: Props) {
  const [link, setLink] = useState<DashboardLink | null>(null);
  const [asked, setAsked] = useState<Asked | null>(null);
  const [lapsed, setLapsed] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const linkedOnce = useRef(false);

  const read = useCallback(async () => {
    try {
      const now = await api.dashboardLink();
      setLink(now);
      if (now.linked_to && lastReadUnlinked) viewerMayHaveChanged();
      lastReadUnlinked = !now.linked_to;
      if (now.linked_to && !linkedOnce.current) {
        linkedOnce.current = true;
        if (asked) onLinked();
      }
      return now;
    } catch (err) {
      // A paired phone or an older pond: nothing to offer, and nothing to show.
      console.warn("Could not read whether this dashboard is linked (non-fatal):", err);
      return null;
    }
  }, [api, asked, onLinked]);

  useEffect(() => {
    void read().then((now) => {
      // Asked before a reload: keep waiting for it, or its answer would go unnoticed here.
      if (now?.pending) setAsked({ id: now.pending.profile_id, name: nameOf(now.pending.name), told: [] });
    });
    // Once, on arrival; the poll below takes over while a request waits.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (!asked) return;
    const timer = setInterval(async () => {
      const now = await read();
      if (now && !now.linked_to && !now.pending) {
        setAsked(null);
        setLapsed(true);
      }
    }, pollMs);
    return () => clearInterval(timer);
  }, [asked, pollMs, read]);

  if (!link || link.linked_to) return null;

  const ask = async (id: string, name: string) => {
    setFailure(null);
    setLapsed(false);
    try {
      const { told } = await api.requestDashboardLink(id);
      setAsked({ id, name, told });
    } catch (err) {
      console.warn("Could not ask to link this dashboard:", err);
      setFailure(i18n.t("dashboardLink.askFailed", { name }));
    }
  };

  return (
    <section className="dlink" aria-live="polite">
      {asked ? (
        <>
          <p className="dlink__text">{waitingFor(asked, link)}</p>
          {asked.told
            .filter((t) => t.delivery !== "reached")
            .map((t) => (
              <p key={t.profile_id} className="dlink__text">
                {i18n.t(t.delivery === "no_phone" ? "dashboardLink.noPhone" : "dashboardLink.notTold", { name: nameOf(t.name) })}
              </p>
            ))}
          {/* The PIN stands for the main member's answer: a pond with none has nothing to offer. */}
          {link.main_member &&
            (link.has_recovery_pin ? (
              <DashboardLinkPin submit={(pin) => api.linkDashboardWithPin(asked.id, pin)} refresh={() => void read()} />
            ) : (
              <p className="dlink__text">{i18n.t("dashboardLink.noPin", { owner: ownerNameOf(link) })}</p>
            ))}
        </>
      ) : (
        <>
          <p className="dlink__text">{i18n.t(lapsed ? "dashboardLink.notAccepted" : "dashboardLink.offer")}</p>
          <div className="dlink__members" role="group" aria-label={i18n.t("dashboardLink.membersLabel")}>
            {link.members.map((m) => (
              <button key={m.id} type="button" className="dlink__member" onClick={() => void ask(m.id, m.name)}>
                {m.name}
              </button>
            ))}
          </div>
        </>
      )}
      {failure && <p className="dlink__text" role="alert">{failure}</p>}
    </section>
  );
}
