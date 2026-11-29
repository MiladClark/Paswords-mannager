import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type FormEvent,
} from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  ArrowsClockwise,
  Check,
  DotsSixVertical,
  LockSimple,
  Plus,
  UserPlus,
  X,
} from "@phosphor-icons/react";
import { en, translator, type Key as TextKey } from "../i18n";

type Kind = "new" | "update" | "add";
type Action = "new" | "replace" | "add" | "dismiss";
interface Offer {
  id: string;
  host: string;
  username: string;
  kind: Kind;
  itemTitle?: string | null;
  locked: boolean;
  needsPassword: boolean;
  demo: boolean;
  expiresAt: number;
}
interface Decision {
  outcome: "saved" | "updated" | "replaced" | "added" | "queued" | "unchanged" | "dismissed";
  title: string;
}

const t = translator("en");
const native = isTauri();
const titles: Record<Kind, TextKey> = {
  new: "assistantSaveTitle",
  update: "assistantUpdateTitle",
  add: "assistantAddTitle",
};
const outcomes: Record<Decision["outcome"], TextKey> = {
  saved: "assistantSaved",
  updated: "assistantUpdated",
  replaced: "assistantUpdated",
  added: "assistantAdded",
  queued: "assistantQueued",
  unchanged: "assistantUnchanged",
  dismissed: "assistantSaved",
};

function applyTheme() {
  let theme: string | null = null;
  try {
    theme = localStorage.getItem("passward.theme");
  } catch {}
  if (theme !== "light" && theme !== "dark")
    theme = matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  document.documentElement.dataset.theme = theme;
}

export default function Assistant() {
  const [offer, setOffer] = useState<Offer | null>(null);
  const [done, setDone] = useState<Decision | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [password, setPassword] = useState("");
  const card = useRef<HTMLDivElement>(null);
  const hideTimer = useRef<number>(0);

  const load = useCallback(async () => {
    if (import.meta.env.DEV && !native) {
      // Development-only design preview: ?kind=new|update|add&locked&retype
      const query = new URLSearchParams(location.search);
      applyTheme();
      setOffer({
        id: "preview", host: "github.com", username: "alex@example.test",
        kind: (query.get("kind") as Kind) || "new", itemTitle: query.get("kind") === "new" ? null : "GitHub",
        locked: query.has("locked"), needsPassword: query.has("retype"), demo: false,
        expiresAt: Date.now() / 1000 + 600,
      });
      return;
    }
    if (!native) return;
    applyTheme();
    window.clearTimeout(hideTimer.current);
    const next = await invoke<Offer | null>("assistant_offer").catch(() => null);
    setOffer(next);
    setDone(null);
    setError("");
    setPassword("");
    setBusy(false);
  }, []);

  useEffect(() => {
    void load();
    if (!native) return;
    const off = listen("assistant-offer", () => void load());
    return () => {
      void off.then((fn) => fn());
    };
  }, [load]);

  // Keep the native window exactly as tall as the card.
  useLayoutEffect(() => {
    const element = card.current;
    if (!element || !native || !offer) return;
    const fit = () =>
      void invoke("assistant_fit", { height: element.offsetHeight + 16 }).catch(() => {});
    fit();
    const observer = new ResizeObserver(fit);
    observer.observe(element);
    return () => observer.disconnect();
  }, [offer?.id, !!done]);

  // The offer expires on its own after two minutes.
  useEffect(() => {
    if (!offer || done) return;
    const timer = window.setTimeout(
      () => void invoke("assistant_hide").finally(() => setOffer(null)),
      Math.max(0, offer.expiresAt * 1000 - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [offer?.id, done]);

  async function decide(action: Action, event?: FormEvent) {
    event?.preventDefault();
    if (!offer || busy) return;
    if (action !== "dismiss" && offer.needsPassword && !password) {
      setError(t("assistantPasswordRequired"));
      return;
    }
    setBusy(true);
    setError("");
    try {
      const result = await invoke<Decision>("assistant_decide", {
        id: offer.id,
        action,
        password: offer.needsPassword && action !== "dismiss" ? password : null,
        title: null,
      });
      setPassword("");
      if (result.outcome === "dismissed") {
        await invoke("assistant_hide");
        setOffer(null);
        return;
      }
      setDone(result);
      hideTimer.current = window.setTimeout(() => {
        void invoke("assistant_hide").finally(() => {
          setOffer(null);
          setDone(null);
        });
      }, 1800);
    } catch (cause) {
      const code = String(cause);
      setError(t(code in en ? (code as TextKey) : "genericError"));
      if (code === "assistantExpired") {
        window.setTimeout(() => void invoke("assistant_hide"), 1500);
      }
    } finally {
      setBusy(false);
    }
  }

  if (!offer) return <div className="assistant-empty" ref={card} />;

  const site = offer.itemTitle && offer.itemTitle.toLowerCase() !== offer.host ? offer.itemTitle : "";
  return (
    <div
      className="assistant-card"
      ref={card}
      role="dialog"
      aria-labelledby="assistant-title"
      onKeyDown={(e) => {
        if (e.key === "Escape") void decide("dismiss");
      }}
    >
      <header className="assistant-head" data-tauri-drag-region>
        <span className="assistant-mark" aria-hidden="true" data-tauri-drag-region>
          <svg width="18" height="18" viewBox="0 0 64 64" fill="none" strokeWidth="4" strokeLinecap="round" strokeLinejoin="round">
            <path stroke="currentColor" d="M20 8 8 16v29l12 11 12-10 12 10 12-11V16L44 8" />
            <path stroke="currentColor" d="M32 19v20M23.34 24l17.32 10M23.34 34l17.32-10" />
          </svg>
        </span>
        <span className="assistant-brand" data-tauri-drag-region>
          PassWards{offer.demo && <em>{t("assistantSample")}</em>}
        </span>
        <span className="assistant-grip" title={t("assistantDrag")} aria-hidden="true" data-tauri-drag-region>
          <DotsSixVertical size={14} />
        </span>
        <button
          type="button"
          className="assistant-close"
          aria-label={t("assistantNotNow")}
          title={t("assistantNotNow")}
          disabled={busy}
          onClick={() => void decide("dismiss")}
        >
          <X size={14} />
        </button>
      </header>

      {done ? (
        <div className="assistant-done" role="status">
          <span className="assistant-check" aria-hidden="true">
            <Check size={16} weight="bold" />
          </span>
          <div>
            <strong>{t(outcomes[done.outcome])}</strong>
            <span dir="auto">{done.title}</span>
          </div>
        </div>
      ) : (
        <form className="assistant-body-content" onSubmit={(e) => void decide(offer.kind === "new" ? "new" : offer.kind === "update" ? "replace" : "add", e)}>
          <h1 id="assistant-title">{t(titles[offer.kind])}</h1>
          <p className="assistant-site" dir="ltr">
            <strong>{offer.host}</strong>
            {site && <span dir="auto"> · {site}</span>}
          </p>
          <p className="assistant-user" dir="auto">{offer.username || t("assistantNoUsername")}</p>
          {offer.kind !== "new" && (
            <p className="assistant-hint">{t(offer.kind === "update" ? "assistantUpdateBody" : "assistantAddBody")}</p>
          )}
          {offer.needsPassword && (
            <label className="assistant-password">
              <span>{t("assistantTypePassword")}</span>
              <input
                type="password"
                value={password}
                autoFocus
                maxLength={4096}
                autoComplete="off"
                spellCheck={false}
                dir="ltr"
                onChange={(e) => setPassword(e.target.value)}
              />
            </label>
          )}
          {offer.locked && (
            <p className="assistant-locked">
              <LockSimple size={12} aria-hidden="true" />
              {t("assistantLockedNote")}
            </p>
          )}
          {error && <p className="assistant-error" role="alert">{error}</p>}
          <div className="assistant-actions">
            {offer.kind === "new" ? (
              <>
                <button type="button" className="assistant-secondary" disabled={busy} onClick={() => void decide("dismiss")}>
                  {t("assistantNotNow")}
                </button>
                <button type="submit" className="assistant-primary" disabled={busy}>
                  <Check size={14} />
                  {t("assistantSave")}
                </button>
              </>
            ) : (
              <>
                <button type="button" className="assistant-secondary" disabled={busy} onClick={() => void decide("new")} title={t("assistantNewHint")}>
                  <Plus size={13} />
                  {t("assistantNew")}
                </button>
                <button
                  type="button"
                  className="assistant-secondary"
                  disabled={busy}
                  onClick={() => void decide(offer.kind === "update" ? "add" : "replace")}
                  title={t(offer.kind === "update" ? "assistantAddHint" : "assistantReplaceHint")}
                >
                  {offer.kind === "update" ? <UserPlus size={13} /> : <ArrowsClockwise size={13} />}
                  {t(offer.kind === "update" ? "assistantAdd" : "assistantReplace")}
                </button>
                <button
                  type="submit"
                  className="assistant-primary"
                  disabled={busy}
                  title={t(offer.kind === "update" ? "assistantReplaceHint" : "assistantAddHint")}
                >
                  {offer.kind === "update" ? <ArrowsClockwise size={14} /> : <UserPlus size={14} />}
                  {t(offer.kind === "update" ? "assistantReplace" : "assistantAdd")}
                </button>
              </>
            )}
          </div>
        </form>
      )}
    </div>
  );
}
