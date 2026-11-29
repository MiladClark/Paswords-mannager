import { useState, type FormEvent } from "react";
import {
  ArrowsClockwise,
  CircleNotch,
  CloudArrowDown,
  CopySimple,
  Desktop,
  HandPalm,
  UserPlus,
} from "@phosphor-icons/react";
import type {
  MergeAction,
  MergeConflict,
  MergeDecision,
  MergeItem,
  MergePreview,
} from "./api";
import { syncStageText, type SyncStage } from "./CloudBackup";
import type { Key } from "./i18n";
import { Dialog, hostname, SiteIcon, type Translate } from "./ui";

const actions: { value: MergeAction; label: Key; hint: Key; icon: typeof ArrowsClockwise }[] = [
  { value: "replace", label: "mergeReplace", hint: "mergeReplaceHint", icon: ArrowsClockwise },
  { value: "add", label: "mergeAdd", hint: "mergeAddHint", icon: UserPlus },
  { value: "new", label: "mergeNew", hint: "mergeNewHint", icon: CopySimple },
  { value: "skip", label: "mergeSkip", hint: "mergeSkipHint", icon: HandPalm },
];

function Side({ item, label, newer, t }: { item: MergeItem; label: Key; newer: boolean; t: Translate }) {
  return (
    <div className="conflict-side">
      <span className="conflict-side-label">
        {label === "conflictThisDevice" ? <Desktop size={13} aria-hidden="true" /> : <CloudArrowDown size={13} aria-hidden="true" />}
        {t(label)}
        {newer && <em>{t("conflictNewer")}</em>}
      </span>
      <strong dir="auto">{item.title}</strong>
      <span dir="auto">{item.username || "—"}</span>
      <span className="conflict-meta">
        {new Date(item.updatedAt * 1000).toLocaleString()}
        {item.logins > 1 && ` · ${item.logins} ${t("loginsCount")}`}
      </span>
    </div>
  );
}

export default function CloudConflictDialog({
  preview,
  busy,
  stage,
  error,
  t,
  onClose,
  onConfirm,
}: {
  preview: MergePreview;
  busy: boolean;
  stage: SyncStage;
  error: string;
  t: Translate;
  onClose: () => void;
  onConfirm: (decisions: MergeDecision[]) => Promise<void>;
}) {
  const [choices, setChoices] = useState<Record<string, MergeAction>>(() =>
    Object.fromEntries(preview.conflicts.map((c) => [c.key, c.suggested])),
  );
  const [names, setNames] = useState<Record<string, string>>(() =>
    Object.fromEntries(preview.conflicts.map((c) => [c.key, c.copyTitle])),
  );
  function applyAll(action: MergeAction) {
    setChoices(Object.fromEntries(preview.conflicts.map((c) => [c.key, action])));
  }
  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    await onConfirm(
      preview.conflicts.map((c) => ({
        key: c.key,
        action: choices[c.key],
        title: choices[c.key] === "new" ? names[c.key]?.trim() || c.copyTitle : undefined,
      })),
    );
  }
  const row = (conflict: MergeConflict) => {
    const chosen = choices[conflict.key];
    const hint = actions.find((a) => a.value === chosen)?.hint;
    return (
      <li className="conflict" key={conflict.key}>
        <div className="conflict-heading">
          <SiteIcon title={conflict.incoming.title} favicon={conflict.incoming.favicon || conflict.local.favicon} />
          <div>
            <strong dir="auto">{conflict.local.title}</strong>
            <span dir="ltr">{hostname(conflict.incoming.url || conflict.local.url) || "—"}</span>
          </div>
          <span className="conflict-tags">
            <span>{t(conflict.kind === "changed" ? "conflictChanged" : "conflictSameLogin")}</span>
            {conflict.passwordDiffers && <span>{t("conflictPasswordDiffers")}</span>}
          </span>
        </div>
        <div className="conflict-sides">
          <Side item={conflict.local} label="conflictThisDevice" newer={!conflict.incomingNewer && conflict.local.updatedAt !== conflict.incoming.updatedAt} t={t} />
          <Side item={conflict.incoming} label="conflictCloud" newer={conflict.incomingNewer} t={t} />
        </div>
        <div className="conflict-choices" role="radiogroup" aria-label={t("mergeChoose")}>
          {actions.map(({ value, label, icon: Icon }) => (
            <label key={value} className={chosen === value ? "selected" : ""}>
              <input
                type="radio"
                name={`conflict-${conflict.key}`}
                value={value}
                checked={chosen === value}
                disabled={busy}
                onChange={() => setChoices((all) => ({ ...all, [conflict.key]: value }))}
              />
              <Icon size={14} aria-hidden="true" />
              {t(label)}
            </label>
          ))}
        </div>
        {hint && <p className="field-help">{t(hint)}</p>}
        {chosen === "new" && (
          <label className="form-field conflict-name">
            <span>{t("mergeNewName")}</span>
            <input
              value={names[conflict.key] ?? ""}
              maxLength={512}
              dir="auto"
              disabled={busy}
              onChange={(e) => setNames((all) => ({ ...all, [conflict.key]: e.target.value }))}
            />
          </label>
        )}
      </li>
    );
  };
  return (
    <Dialog title={t("cloudConflictsTitle")} onClose={onClose} busy={busy} className="dialog-wide">
      <form className="dialog-form cloud-conflicts" onSubmit={submit}>
        <p>{t("cloudConflictsBody")}</p>
        <div className="conflict-summary">
          {preview.additions > 0 && <span>+{preview.additions} {t("cloudNewItems")}</span>}
          {preview.unchanged > 0 && <span>{preview.unchanged} {t("cloudUnchangedItems")}</span>}
          <span>{preview.conflicts.length} {t("cloudToReview")}</span>
        </div>
        {preview.conflicts.length > 1 && (
          <div className="conflict-all">
            <span>{t("mergeApplyAll")}</span>
            {actions.map(({ value, label }) => (
              <button key={value} type="button" className="text-button" disabled={busy} onClick={() => applyAll(value)}>
                {t(label)}
              </button>
            ))}
          </div>
        )}
        <ul className="conflict-list">{preview.conflicts.map(row)}</ul>
        {busy && (
          <p className="cloud-sync-progress" role="status">
            <CircleNotch className="spin" size={16} />
            {t(syncStageText[stage])}
          </p>
        )}
        {error && <p className="form-error" role="alert">{error}</p>}
        <div className="dialog-footer">
          <button type="button" className="secondary" disabled={busy} onClick={onClose}>
            {t("cancel")}
          </button>
          <button type="submit" className="primary" disabled={busy} data-dialog-autofocus>
            {busy ? <CircleNotch className="spin" /> : <ArrowsClockwise />}
            {t(busy ? "working" : "cloudMergeApply")}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
