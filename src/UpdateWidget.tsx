import { useState } from "react";
import { createPortal } from "react-dom";
import {
  ArrowClockwise,
  CaretDown,
  CaretUp,
  CircleNotch,
  DownloadSimple,
  Pause,
  Play,
  RocketLaunch,
  X,
} from "@phosphor-icons/react";
import { formatBytes, type UpdatePhase, type useAppUpdates } from "./updates";
import "./UpdateWidget.css";

type Props = ReturnType<typeof useAppUpdates> & {
  onInstall: () => void;
  hidden: boolean;
  installDisabled: boolean;
};

const TITLE: Record<UpdatePhase, string> = {
  idle: "New update available",
  downloading: "Downloading update…",
  paused: "Update paused",
  verifying: "Verifying update…",
  ready: "Ready to install",
  applying: "Installing update…",
  restarting: "Restarting PassWards…",
  error: "Update failed",
  cancelled: "Update cancelled",
};

/**
 * Compact floating card in the bottom-right corner that drives the whole
 * update flow (download → pause/resume → verify → install & restart) without
 * interrupting your work. Collapses into a pill you can reopen.
 */
export default function UpdateWidget({
  progress,
  available,
  required,
  visible,
  download,
  pause,
  resume,
  cancel,
  retry,
  onInstall,
  hidden,
  installDisabled,
}: Props) {
  const [collapsed, setCollapsed] = useState(false);
  if (!visible || hidden || typeof document === "undefined") return null;

  const phase = progress.phase;
  const version = progress.version ?? available?.version;
  const indeterminate = phase === "verifying" || phase === "applying" || phase === "restarting";
  const showBar = phase === "downloading" || phase === "paused" || indeterminate;
  const percent = Math.max(2, Math.min(100, progress.percent || 0));

  if (collapsed) {
    return createPortal(
      <button type="button" className="update-pill" onClick={() => setCollapsed(false)} aria-label="Expand update panel">
        {phase === "downloading" && <CircleNotch size={13} className="update-spin" aria-hidden />}
        <span>
          {phase === "downloading"
            ? `Updating… ${progress.percent || 0}%`
            : phase === "ready"
              ? "Update ready"
              : phase === "paused"
                ? "Update paused"
                : "Update available"}
        </span>
        <CaretUp size={14} aria-hidden />
      </button>,
      document.body,
    );
  }

  return createPortal(
    <aside className="update-card" aria-labelledby="update-title">
      <div className="update-head">
        <h2 id="update-title" role="status">
          {TITLE[phase]}
          {version && phase === "idle" && <span>v{version}</span>}
        </h2>
        <button type="button" className="update-icon" onClick={() => setCollapsed(true)} aria-label="Collapse update panel">
          <CaretDown size={18} aria-hidden />
        </button>
      </div>

      <div className="update-body">
        {/* Available: waiting for approval */}
        {phase === "idle" && (
          <>
            <p>A newer PassWards build is ready. With your approval, it downloads in the background while you keep working.</p>
            {available?.releaseNotes && <pre className="update-notes">{available.releaseNotes}</pre>}
            <div className="update-actions update-actions-split">
              <span className="update-meta">{available?.sizeBytes ? formatBytes(available.sizeBytes) : ""}</span>
              <div className="update-actions">
                {!required && (
                  <button type="button" className="update-button" onClick={cancel}>
                    Later
                  </button>
                )}
                <button type="button" className="update-button update-primary" onClick={download}>
                  <DownloadSimple size={14} aria-hidden />
                  Download
                </button>
              </div>
            </div>
          </>
        )}

        {/* Downloading / Paused / Verifying / Applying / Restarting */}
        {showBar && (
          <>
            <div className="update-track" role="progressbar" aria-label={TITLE[phase]} aria-valuenow={indeterminate ? undefined : progress.percent || 0}>
              <span className={indeterminate ? "update-indeterminate" : ""} style={{ width: indeterminate ? "33%" : `${percent}%` }} />
            </div>
            <div className="update-progress">
              <p>
                {(phase === "downloading" || phase === "paused") && progress.bytesTotal ? (
                  <>
                    {formatBytes(progress.bytesReceived ?? 0)} / {formatBytes(progress.bytesTotal)}
                    {progress.bytesPerSec ? <> · {formatBytes(progress.bytesPerSec)}/s</> : null}
                  </>
                ) : (
                  progress.message || TITLE[phase]
                )}
              </p>
              {(phase === "downloading" || phase === "paused") && (
                <div className="update-actions">
                  {phase === "downloading" ? (
                    <button type="button" className="update-icon" onClick={pause} aria-label="Pause download" title="Pause">
                      <Pause size={15} aria-hidden />
                    </button>
                  ) : (
                    <button type="button" className="update-icon" onClick={resume} aria-label="Resume download" title="Resume">
                      <Play size={15} aria-hidden />
                    </button>
                  )}
                  {!required && (
                    <button type="button" className="update-icon" onClick={cancel} aria-label="Cancel update" title="Cancel">
                      <X size={15} aria-hidden />
                    </button>
                  )}
                </div>
              )}
            </div>
          </>
        )}

        {/* Verified and ready to install */}
        {phase === "ready" && (
          <>
            <p>
              PassWards{version ? ` v${version}` : ""} is verified and ready. PassWards will lock your vault, close briefly to
              replace itself, and reopen automatically.
            </p>
            <div className="update-actions">
              {!required && (
                <button type="button" className="update-button" onClick={cancel}>
                  Cancel
                </button>
              )}
              <button type="button" className="update-button update-primary" onClick={onInstall} disabled={installDisabled}>
                <RocketLaunch size={14} aria-hidden />
                Install &amp; restart
              </button>
            </div>
          </>
        )}

        {/* Error */}
        {phase === "error" && (
          <>
            <p className="update-error">{progress.error || "Something went wrong while updating PassWards."}</p>
            <div className="update-actions">
              {!required && (
                <button type="button" className="update-button" onClick={cancel}>
                  Dismiss
                </button>
              )}
              <button type="button" className="update-button update-primary" onClick={retry}>
                <ArrowClockwise size={14} aria-hidden />
                Retry
              </button>
            </div>
          </>
        )}

        {required && phase !== "idle" && phase !== "error" && <p className="update-required">This update is required.</p>}
      </div>
    </aside>,
    document.body,
  );
}
