import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Cards } from "@phosphor-icons/react";
import { native } from "./api";
import { CloudSwitch, type Translate } from "./ui";

type Info = { enabled: boolean; available: boolean };
type Run = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

/** Settings → Browsers: the extension-free desktop assistant. */
export default function AssistantSettings({
  t,
  run,
  onError,
  disabled = false,
}: {
  t: Translate;
  run: Run;
  onError: (e: unknown) => void;
  disabled?: boolean;
}) {
  const [info, setInfo] = useState<Info>();
  const [working, setWorking] = useState(false);
  useEffect(() => {
    let active = true;
    const refresh = () =>
      void run<Info>("assistant_settings")
        .then((value) => { if (active) setInfo(value); })
        .catch((cause) => { if (active) onError(cause); });
    refresh();
    const off = native ? listen("assistant-settings-changed", refresh) : null;
    return () => {
      active = false;
      void off?.then((fn) => fn());
    };
  }, []);
  async function configure(enabled: boolean) {
    setWorking(true);
    try {
      setInfo(await run<Info>("assistant_configure", { enabled }));
    } catch (cause) {
      onError(cause);
    } finally {
      setWorking(false);
    }
  }
  async function demo() {
    try {
      await run("assistant_demo");
    } catch (cause) {
      onError(cause);
    }
  }
  return (
    <section className="settings-group settings-group-first assistant-settings" aria-labelledby="settings-assistant-title">
      <div className="settings-row">
        <div className="settings-row-copy">
          <h3 id="settings-assistant-title">{t("settingsAssistant")}</h3>
          <p>{t("assistantHint")}</p>
        </div>
      </div>
      {info && !info.available ? (
        <p className="field-help">{t("assistantWindowsOnly")}</p>
      ) : (
        <>
          <div className="assistant-settings-controls">
            <CloudSwitch
              checked={!!info?.enabled}
              disabled={disabled || working || !info}
              label={t("assistantToggle")}
              onChange={(value) => void configure(value)}
            />
            <button
              type="button"
              className="secondary"
              disabled={disabled || working || !info?.enabled}
              onClick={() => void demo()}
            >
              <Cards size={16} />
              {t("assistantDemo")}
            </button>
          </div>
          <ul className="assistant-facts">
            <li>{t("assistantFactSave")}</li>
            <li>{t("assistantFactLocked")}</li>
            <li>{t("assistantFactKeys")}</li>
            <li>{t("assistantFactTray")}</li>
          </ul>
        </>
      )}
    </section>
  );
}
