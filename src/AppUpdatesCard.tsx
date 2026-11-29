import { useCallback, useEffect, useState } from "react";
import { ArrowsClockwise, CheckCircle, CircleNotch, DownloadSimple, Warning } from "@phosphor-icons/react";
import { version as appVersion } from "../package.json";
import { checkDesktopUpdates, fetchDesktopUpdate, formatBytes, startDesktopUpdate, type UpdateCheckResult } from "./updates";
import type { Translate } from "./ui";

/** Settings → App: check for updates and start one (ported from siq). */
export default function AppUpdatesCard({ t, disabled = false }: { t: Translate; disabled?: boolean }) {
  const [checking, setChecking] = useState(false);
  const [updating, setUpdating] = useState(false);
  const [result, setResult] = useState<UpdateCheckResult | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  const check = useCallback(async (forceRefresh = false) => {
    setChecking(true);
    setActionError(null);
    try {
      setResult(await checkDesktopUpdates(forceRefresh));
    } catch {
      setResult({ ok: false, currentVersion: appVersion, error: t("updateCheckFailed") });
    } finally {
      setChecking(false);
    }
  }, [t]);

  useEffect(() => {
    void check(false);
  }, [check]);

  async function updateNow() {
    if (!result?.latest?.version) return;
    setUpdating(true);
    setActionError(null);
    try {
      await fetchDesktopUpdate(true);
      const res = await startDesktopUpdate(result.latest.version, Boolean(result.required));
      if (!res.ok && res.error && res.error !== "paused" && res.error !== "Update cancelled") setActionError(res.error);
    } catch {
      setActionError(t("updateCheckFailed"));
    } finally {
      setUpdating(false);
    }
  }

  return (
    <section className="settings-group settings-group-first app-updates" aria-labelledby="settings-version-title">
      <div className="settings-row">
        <div className="settings-row-copy">
          <h3 id="settings-version-title">{t("appUpdates")}</h3>
          <p>{t("appUpdatesHint")}</p>
        </div>
        <button type="button" className="secondary" onClick={() => void check(true)} disabled={disabled || checking}>
          <ArrowsClockwise size={15} className={checking ? "spin" : ""} aria-hidden />
          {t("checkNow")}
        </button>
      </div>
      <div className="app-updates-status" role="status">
        {!result ? (
          <p>{t("updateChecking")}</p>
        ) : !result.ok ? (
          <p className="app-updates-warning">
            <Warning size={15} aria-hidden />
            <span>{result.error}</span>
          </p>
        ) : result.updateAvailable && result.latest ? (
          <>
            <p className="app-updates-available">
              <DownloadSimple size={15} aria-hidden />
              <span>
                {t("updateVersion")} <b>v{result.latest.version}</b> {t("updateIsAvailable")} ({t("updateYouHave")} v{result.currentVersion})
              </span>
              {result.required && <em>{t("updateRequired")}</em>}
            </p>
            {result.latest.releaseNotes && <pre className="update-notes">{result.latest.releaseNotes}</pre>}
            <div className="app-updates-actions">
              <button type="button" className="primary" onClick={() => void updateNow()} disabled={disabled || updating || !result.latest.downloadUrl}>
                {updating ? <CircleNotch size={15} className="spin" aria-hidden /> : <DownloadSimple size={15} aria-hidden />}
                {t("updateNow")}
              </button>
              {result.latest.sizeBytes != null && <span>{formatBytes(result.latest.sizeBytes)}</span>}
            </div>
            {actionError && <p className="form-error">{actionError}</p>}
          </>
        ) : (
          <p className="app-updates-current">
            <CheckCircle size={15} aria-hidden />
            <span>
              {t("updateUpToDate")} (v{result.currentVersion}).
            </span>
          </p>
        )}
      </div>
    </section>
  );
}
