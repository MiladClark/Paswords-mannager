// In-app updates, ported from the siq desktop updater (desktop-updater.ts and
// UpdateRoot.tsx). The native side downloads, verifies and installs; this file
// keeps the corner widget in sync through events.
import { useCallback, useEffect, useRef, useState } from "react";
import { call, native } from "./api";

export type UpdatePhase =
  | "idle"
  | "downloading"
  | "paused"
  | "verifying"
  | "ready"
  | "applying"
  | "restarting"
  | "error"
  | "cancelled";

export interface UpdateProgress {
  phase: UpdatePhase;
  percent: number;
  message: string;
  version?: string;
  error?: string;
  bytesReceived?: number;
  bytesTotal?: number;
  bytesPerSec?: number;
}

export interface UpdateAvailablePayload {
  version: string;
  required: boolean;
  releaseNotes?: string | null;
  sizeBytes?: number | null;
}

export interface UpdateLatestRelease {
  version: string;
  downloadUrl: string;
  fallbackUrl?: string | null;
  checksum: string;
  sizeBytes?: number | null;
  releaseNotes?: string | null;
  releasedAt?: string | null;
}

export interface UpdateCheckResult {
  ok: boolean;
  error?: string;
  currentVersion: string;
  updateAvailable?: boolean;
  required?: boolean;
  latest?: UpdateLatestRelease;
}

export interface UpdateActionResult {
  ok: boolean;
  error?: string;
}

export interface UpdateFetchResult {
  ok: boolean;
  error?: string;
  pending?: UpdateAvailablePayload | null;
  result?: UpdateCheckResult | null;
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return unit === 0 ? `${Math.round(value)} ${units[unit]}` : `${value.toFixed(1)} ${units[unit]}`;
}

const unavailable = "Updates are only available in the PassWards desktop app.";

export async function checkDesktopUpdates(refresh = false): Promise<UpdateCheckResult> {
  if (!native) return { ok: false, error: unavailable, currentVersion: "0.0.0" };
  return call<UpdateCheckResult>("desktop_check_updates", { refresh });
}

export async function fetchDesktopUpdate(refresh = false): Promise<UpdateFetchResult> {
  if (!native) return { ok: false, error: unavailable };
  return call<UpdateFetchResult>("desktop_fetch_update", { refresh });
}

export async function getDesktopUpdateState(): Promise<[UpdateAvailablePayload | null, UpdateProgress] | null> {
  if (!native) return null;
  return call<[UpdateAvailablePayload | null, UpdateProgress]>("desktop_get_update_state");
}

export async function startDesktopUpdate(version?: string, required?: boolean): Promise<UpdateActionResult> {
  if (!native) return { ok: false, error: unavailable };
  return call<UpdateActionResult>("desktop_start_update", { version: version ?? null, required: required ?? null });
}

export async function pauseDesktopUpdate(): Promise<UpdateActionResult> {
  if (!native) return { ok: false, error: unavailable };
  return call<UpdateActionResult>("desktop_pause_update");
}

export async function resumeDesktopUpdate(): Promise<UpdateActionResult> {
  if (!native) return { ok: false, error: unavailable };
  return call<UpdateActionResult>("desktop_resume_update");
}

export async function cancelDesktopUpdate(): Promise<UpdateActionResult> {
  if (!native) return { ok: false, error: unavailable };
  return call<UpdateActionResult>("desktop_cancel_update");
}

export async function installDesktopUpdate(): Promise<UpdateActionResult> {
  if (!native) return { ok: false, error: unavailable };
  return call<UpdateActionResult>("desktop_install_update");
}

export async function subscribeDesktopUpdates(handlers: {
  onAvailable: (payload: UpdateAvailablePayload) => void;
  onProgress: (progress: UpdateProgress) => void;
}): Promise<() => void> {
  if (!native) return () => {};
  const { listen } = await import("@tauri-apps/api/event");
  const [unlistenAvailable, unlistenProgress] = await Promise.all([
    listen<UpdateAvailablePayload>("passwards://update-available", (event) => handlers.onAvailable(event.payload)),
    listen<UpdateProgress>("passwards://update-progress", (event) => handlers.onProgress(event.payload)),
  ]);
  return () => {
    unlistenAvailable();
    unlistenProgress();
  };
}

const IDLE: UpdateProgress = { phase: "idle", percent: 0, message: "" };
const ACTIVE_PHASES: UpdatePhase[] = ["downloading", "paused", "verifying", "ready", "applying", "restarting", "error"];
const CHECK_INTERVAL_MS = 30 * 60 * 1000;

/** The siq UpdateRoot logic as a hook: drives the corner widget. */
export function useAppUpdates() {
  const [available, setAvailable] = useState<UpdateAvailablePayload | null>(null);
  const [progress, setProgress] = useState<UpdateProgress>(IDLE);
  const requiredRef = useRef(false);

  const startDownload = useCallback(async (version?: string, required?: boolean) => {
    setProgress({ phase: "downloading", percent: 0, message: "Starting download…", version });
    try {
      const res = await startDesktopUpdate(version, required);
      if (!res.ok && res.error && res.error !== "Update cancelled" && res.error !== "paused") {
        const error = res.error;
        setProgress((prev) => ({ phase: "error", percent: 0, message: "Update failed", error, version: prev.version ?? version }));
      }
    } catch {
      setProgress((prev) => ({ phase: "error", percent: 0, message: "Update failed", error: "Couldn’t download the update.", version: prev.version ?? version }));
    }
  }, []);

  const hide = useCallback(() => {
    requiredRef.current = false;
    setAvailable(null);
    setProgress(IDLE);
  }, []);

  const cancel = useCallback(async () => {
    try {
      await cancelDesktopUpdate();
    } catch {}
    hide();
  }, [hide]);

  useEffect(() => {
    if (!native) return;
    let active = true;
    let cleanupEvents: (() => void) | null = null;
    void subscribeDesktopUpdates({
      onAvailable: (payload) => {
        if (!active) return;
        requiredRef.current = Boolean(payload.required);
        setAvailable(payload);
        setProgress((prev) => (ACTIVE_PHASES.includes(prev.phase) ? prev : { ...IDLE, version: payload.version }));
        if (payload.required) void startDownload(payload.version, true);
      },
      onProgress: (prog) => {
        if (!active) return;
        if (prog.phase === "cancelled") {
          hide();
          return;
        }
        setProgress(prog);
      },
    }).then((unlisten) => {
      if (active) cleanupEvents = unlisten;
      else unlisten();
    });

    // Hydrate any in-progress state first, then perform a quiet startup check.
    void getDesktopUpdateState()
      .then((snapshot) => {
        if (!active || !snapshot) return;
        const [pending, prog] = snapshot;
        if (pending) {
          requiredRef.current = Boolean(pending.required);
          setAvailable(pending);
        }
        if (prog && ACTIVE_PHASES.includes(prog.phase)) setProgress(prog);
      })
      .catch(() => {});

    const quietCheck = () => void fetchDesktopUpdate(false).catch(() => {});
    const initialTimer = window.setTimeout(() => active && quietCheck(), 2500);
    const periodicTimer = window.setInterval(() => active && quietCheck(), CHECK_INTERVAL_MS);
    return () => {
      active = false;
      window.clearTimeout(initialTimer);
      window.clearInterval(periodicTimer);
      cleanupEvents?.();
    };
  }, [hide, startDownload]);

  const version = progress.version ?? available?.version;
  const required = requiredRef.current;
  return {
    available,
    progress,
    required,
    visible: Boolean(available) || ACTIVE_PHASES.includes(progress.phase),
    download: () => void startDownload(version, required),
    pause: () => void pauseDesktopUpdate().catch(() => {}),
    resume: () => void resumeDesktopUpdate().catch(() => {}),
    install: () => void installDesktopUpdate().catch(() => {}),
    cancel: () => void cancel(),
    retry: () => void startDownload(version, required),
  };
}
