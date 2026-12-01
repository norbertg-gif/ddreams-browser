import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import FileOperationDialog from "./FileOperationDialog";
import { useFolderRules, type FolderRuleAction } from "../folderRules";
import { saveEditors, useEditors, editorsSuggested, type Editor } from "../editors";
import type { QuarantineSettings } from "./QuarantineReview";

type Props = {
  onClose: () => void;
  incomingFolder: string;
  readOnly: boolean;
  onIncomingFolderChange: (path: string) => Promise<void>;
  quarantineSettings: QuarantineSettings | null;
  onQuarantineSettingsChange: (settings: QuarantineSettings) => Promise<void>;
  onRule: FolderRuleAction;
  showOtherFiles: boolean;
  onShowOtherFiles: (value: boolean) => void;
  aiEnabled: boolean;
  aiLoadModelAtStart: boolean;
  onAiLoadModelAtStart: (value: boolean) => void;
  aiAvailable: boolean;
  aiStatusText: string;
  aiModelState: string;
  onToggleAi: () => void | Promise<void>;
  uiScale: number;
  onUiScale: (value: number) => void;
  onRemoveSource: (path: string) => void | Promise<void>;
};

type MissingSource = import("../bindings/CatalogSourceStatus").CatalogSourceStatus;
type BackupStatus = import("../bindings/BackupStatus").BackupStatus;
type Draft = Partial<{
  incomingFolder: string;
  quarantine: QuarantineSettings;
  editors: Editor[];
  showOtherFiles: boolean;
  uiScale: number;
  aiLoadModelAtStart: boolean;
  aiEnabled: boolean;
  intervalDays: number;
}>;

function sameEditors(a: Editor[], b: Editor[]) {
  return (
    a.length === b.length &&
    a.every((editor, index) => {
      const saved = b[index];
      return editor.name === saved.name && editor.path === saved.path && editor.multi === saved.multi;
    })
  );
}

function sameQuarantine(a: QuarantineSettings, b: QuarantineSettings) {
  return (
    a.folder === b.folder &&
    a.moveAfterDays === b.moveAfterDays &&
    a.deleteAfterDays === b.deleteAfterDays &&
    a.editAfterDays === b.editAfterDays &&
    a.manageFrom === b.manageFrom
  );
}

/** Application settings. Sections grow as features arrive. */
export default function SettingsDialog({
  onClose,
  incomingFolder,
  onIncomingFolderChange,
  quarantineSettings,
  onQuarantineSettingsChange,
  readOnly,
  onRule,
  showOtherFiles,
  onShowOtherFiles,
  aiEnabled,
  aiLoadModelAtStart,
  onAiLoadModelAtStart,
  aiAvailable,
  aiStatusText,
  aiModelState,
  onToggleAi,
  uiScale,
  onUiScale,
  onRemoveSource,
}: Props) {
  const rules = useFolderRules();
  const [path, setPath] = useState("");
  const [error, setError] = useState("");
  const [draft, setDraft] = useState<Draft>({});
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [saveError, setSaveError] = useState("");
  const [incomingPicker, setIncomingPicker] = useState(false);
  const [backup, setBackup] = useState<BackupStatus | null>(null);
  const [backupBusy, setBackupBusy] = useState(false);
  const [backupDone, setBackupDone] = useState(false);
  const [backupError, setBackupError] = useState("");
  const [missingSources, setMissingSources] = useState<MissingSource[]>([]);
  const [showEmptySources, setShowEmptySources] = useState(false);
  const [sourcesLoading, setSourcesLoading] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const quarantineForm = useRef<HTMLFormElement>(null);
  // Last non-zero day counts, restored when a check is switched back on.
  const lastDays = useRef<Partial<Record<"moveAfterDays" | "deleteAfterDays" | "editAfterDays", number>>>({});
  const backupOperation = useRef(Promise.resolve());
  const toggleAi = useRef(onToggleAi);
  const savedEditors = useEditors();
  const [editorError, setEditorError] = useState("");
  const [picking, setPicking] = useState(false);
  const [savingDetectedEditor, setSavingDetectedEditor] = useState(false);
  const editorControlsDisabled = saving || picking || savingDetectedEditor;
  const editors = draft.editors ?? savedEditors;
  const currentEditors = useRef(editors);
  useLayoutEffect(() => {
    toggleAi.current = onToggleAi;
    currentEditors.current = editors;
  }, [onToggleAi, editors]);
  const incoming = draft.incomingFolder ?? incomingFolder;
  const quarantine = draft.quarantine ?? quarantineSettings;
  const intervalDays = draft.intervalDays ?? backup?.intervalDays;
  const otherFiles = draft.showOtherFiles ?? showOtherFiles;
  const scale = draft.uiScale ?? uiScale;
  const loadModelAtStart = draft.aiLoadModelAtStart ?? aiLoadModelAtStart;
  const enableAi = draft.aiEnabled ?? aiEnabled;

  const incomingChanged = incoming !== incomingFolder;
  const quarantineChanged = !!(quarantine && quarantineSettings && !sameQuarantine(quarantine, quarantineSettings));
  const editorsChanged = !sameEditors(editors, savedEditors);
  const intervalChanged = intervalDays !== backup?.intervalDays;
  const dirty =
    incomingChanged ||
    quarantineChanged ||
    editorsChanged ||
    intervalChanged ||
    otherFiles !== showOtherFiles ||
    scale !== uiScale ||
    loadModelAtStart !== aiLoadModelAtStart ||
    enableAi !== aiEnabled;

  const editDraft = (patch: Draft) => {
    setDraft((current) => ({ ...current, ...patch }));
    setSaved(false);
  };
  const setQuarantine = (quarantine: QuarantineSettings) => editDraft({ quarantine });
  const setEditor = (index: number, patch: Partial<Editor>) =>
    editDraft({ editors: editors.map((e, i) => (i === index ? { ...e, ...patch } : e)) });
  const moveEditor = (index: number, to: number) => {
    if (to < 0 || to >= editors.length) return;
    const next = [...editors];
    const [item] = next.splice(index, 1);
    next.splice(to, 0, item);
    editDraft({ editors: next });
  };
  const addEditor = async () => {
    setEditorError("");
    setPicking(true);
    try {
      const path = await invoke<string | null>("pick_editor_program");
      if (!path) return;
      const current = currentEditors.current;
      if (current.some((e) => e.path.toLowerCase() === path.toLowerCase())) {
        setEditorError("Tento program už v zozname je.");
        return;
      }
      const name = (path.split(/[\\/]/).pop() ?? path).replace(/\.exe$/i, "");
      editDraft({ editors: [...current, { name, path, multi: true }] });
    } catch (e) {
      setEditorError(String(e));
    } finally {
      setPicking(false);
    }
  };
  const saveDetectedEditor = async () => {
    setSavingDetectedEditor(true);
    try {
      await saveEditors(editors);
      setDraft((current) => ({ ...current, editors: undefined }));
    } catch (error) {
      window.alert(`Nastavenia editorov sa nepodarilo uložiť: ${String(error)}`);
    } finally {
      setSavingDetectedEditor(false);
    }
  };
  const close = useCallback(() => {
    if (!saving && (!dirty || window.confirm("Máš neuložené zmeny. Zavrieť bez uloženia?"))) onClose();
  }, [saving, dirty, onClose]);
  useEffect(() => {
    if (!saved) return;
    const timer = window.setTimeout(() => setSaved(false), 1500);
    return () => window.clearTimeout(timer);
  }, [saved]);
  useEffect(() => {
    const reloadSources = () => {
      setSourcesLoading(true);
      void invoke<MissingSource[]>("get_catalog_missing_sources")
        .then(setMissingSources)
        .catch(() => setMissingSources([]))
        .finally(() => setSourcesLoading(false));
    };
    window.addEventListener("ddreams-catalog-changed", reloadSources);
    return () => window.removeEventListener("ddreams-catalog-changed", reloadSources);
  }, []);
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        if (incomingPicker) setIncomingPicker(false);
        else close();
      }
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, [close, incomingPicker]);
  useEffect(() => {
    let active = true;
    void invoke<BackupStatus>("get_backup_status")
      .then((status) => {
        if (active) setBackup((current) => current ?? status);
      })
      .catch((e) => {
        if (active) setBackupError(String(e));
      });
    setSourcesLoading(true);
    void invoke<MissingSource[]>("get_catalog_missing_sources")
      .then(setMissingSources)
      .catch(() => setMissingSources([]))
      .finally(() => setSourcesLoading(false));
    return () => {
      active = false;
    };
  }, []);
  const queueBackupOperation = (run: () => Promise<void>) => {
    // Both backup commands update the same backup state file.
    const operation = backupOperation.current.then(run);
    backupOperation.current = operation.catch(() => {});
    return operation;
  };
  const backupNow = async () => {
    setBackupBusy(true);
    setBackupDone(false);
    setBackupError("");
    try {
      await queueBackupOperation(async () => {
        await invoke<string>("backup_catalog_now");
        setBackup(await invoke<BackupStatus>("get_backup_status"));
      });
      setBackupDone(true);
      window.setTimeout(() => setBackupDone(false), 1800);
    } catch (e) {
      setBackupError(String(e));
    } finally {
      setBackupBusy(false);
    }
  };
  const save = async () => {
    if (!dirty || saving || picking || savingDetectedEditor) return;
    if (quarantineForm.current && !quarantineForm.current.checkValidity()) {
      setSaveError("Skontroluj počet dní a dátum v nastaveniach karantény.");
      return;
    }
    if (readOnly && (incomingChanged || quarantineChanged)) {
      setSaveError("Katalóg je iba na čítanie.");
      return;
    }
    setSaveError("");
    setSaved(false);
    setSaving(true);
    const remaining = { ...draft };
    try {
      if (incomingChanged) {
        await onIncomingFolderChange(incoming);
        delete remaining.incomingFolder;
      }
      if (quarantineChanged && quarantine) {
        await onQuarantineSettingsChange(quarantine);
        delete remaining.quarantine;
      }
      if (editorsChanged) {
        await saveEditors(editors);
        delete remaining.editors;
      }
      if (otherFiles !== showOtherFiles) {
        onShowOtherFiles(otherFiles);
        delete remaining.showOtherFiles;
      }
      if (scale !== uiScale) {
        onUiScale(scale);
        delete remaining.uiScale;
      }
      if (loadModelAtStart !== aiLoadModelAtStart) {
        // The AI toggle reads this preference from the latest parent render.
        if (enableAi && !aiEnabled) flushSync(() => onAiLoadModelAtStart(loadModelAtStart));
        else onAiLoadModelAtStart(loadModelAtStart);
        delete remaining.aiLoadModelAtStart;
      }
      if (enableAi !== aiEnabled) {
        await toggleAi.current();
        delete remaining.aiEnabled;
      }
      if (intervalChanged && intervalDays !== undefined) {
        await queueBackupOperation(async () => {
          await invoke("set_backup_interval_days", { days: intervalDays });
          setBackup((current) => current && { ...current, intervalDays });
          delete remaining.intervalDays;
          setBackup(await invoke<BackupStatus>("get_backup_status"));
        });
      }
      setDraft({});
      setSaved(true);
    } catch (error) {
      setDraft(remaining);
      setSaveError(String(error));
    } finally {
      setSaving(false);
    }
  };
  const add = async (mode: "include" | "exclude") => {
    const value = path.trim();
    if (!value) return;
    const exists = await invoke<boolean>("folder_exists", { path: value }).catch(() => false);
    if (!exists) {
      setError("Priečinok neexistuje alebo nie je dostupný.");
      return;
    }
    setError("");
    setPath("");
    onRule(value, mode);
  };
  return (
    <>
      <div
        className="modal-backdrop"
        onPointerDown={(e) => {
          if (!box.current?.contains(e.target as Node)) close();
        }}
      >
        <div className="settings-dialog" ref={box} role="dialog" aria-label="Nastavenia">
          <div className="settings-head">
            <b>Nastavenia</b>
            <button disabled={saving} onClick={close} title="Zavrieť (Esc)">
              ✕
            </button>
          </div>
          <section className="settings-section">
            <h3>Katalóg</h3>
            <p className="settings-help">
              Zahrnuté priečinky: nové fotky a videá sa pridajú do katalógu, keď priečinok otvoríš. Vylúčené priečinky
              sa dajú prehliadať, ale nie sú v katalógu. Pravidlá nastavíš aj pravým klikom na priečinok v strome.
            </p>
            {rules.length === 0 ? (
              <small className="settings-empty">Zatiaľ žiadne pravidlá — katalóg sa správa ako doteraz.</small>
            ) : (
              <div className="settings-rules">
                {rules.map((rule) => (
                  <div key={rule.path} className={`settings-rule ${rule.mode}`}>
                    <span className="rule-mark">{rule.mode === "include" ? "●" : "⊘"}</span>
                    <span className="rule-path" title={rule.path}>
                      {rule.path}
                    </span>
                    <span className="rule-mode">{rule.mode === "include" ? "Zahrnutý" : "Vylúčený"}</span>
                    <button onClick={() => onRule(rule.path, null)} title="Zrušiť pravidlo">
                      Zrušiť
                    </button>
                  </div>
                ))}
              </div>
            )}
            <div className="settings-add">
              <input
                value={path}
                onChange={(e) => setPath(e.target.value)}
                placeholder="Cesta k priečinku, napr. F:\Fotky\Panasonic"
                onKeyDown={(e) => {
                  if (e.key === "Enter") void add("include");
                }}
              />
              <button onClick={() => void add("include")}>Zahrnúť</button>
              <button onClick={() => void add("exclude")}>Vylúčiť</button>
            </div>
            {error && <small className="settings-error">{error}</small>}
            <div className="backup-settings">
              <b>Záloha katalógu</b>
              <small>
                Posledná záloha:{" "}
                {backup?.lastBackupAt ? new Date(backup.lastBackupAt * 1000).toLocaleString("sk-SK") : "zatiaľ žiadna"}{" "}
                · {backup?.backupCount ?? 0} záloh
              </small>
              <small className="backup-path" title={backup?.backupsDir}>
                {backup?.backupsDir ?? "Načítavam…"}
              </small>
              <button disabled={backupBusy} onClick={() => void backupNow()}>
                {backupBusy ? "Zálohujem…" : backupDone ? "Záloha hotová" : "Zálohovať teraz"}
              </button>
              <label>
                Pripomínať zálohu:{" "}
                <select
                  disabled={saving || !backup}
                  value={intervalDays ?? 30}
                  onChange={(e) => editDraft({ intervalDays: Number(e.target.value) })}
                >
                  <option value={30}>každý mesiac</option>
                  <option value={14}>každé 2 týždne</option>
                  <option value={7}>každý týždeň</option>
                  <option value={0}>nikdy</option>
                </select>
              </label>
              {backupError && <small className="settings-error">{backupError}</small>}
            </div>
          </section>
          <section className="settings-section">
            <div className="settings-section-heading">
              <h3>Offline a chýbajúce zdroje</h3>
              <button
                disabled={sourcesLoading}
                onClick={() => window.dispatchEvent(new Event("ddreams-catalog-changed"))}
              >
                {sourcesLoading ? "Obnovujem…" : "Obnoviť zoznam"}
              </button>
            </div>
            {(() => {
              const merged = new Map<string, MissingSource>();
              for (const source of missingSources) {
                const key = source.path.toLowerCase();
                const old = merged.get(key);
                if (old) old.assets += source.assets;
                else merged.set(key, { ...source });
              }
              const all = [...merged.values()].sort(
                (x, y) => y.assets - x.assets || x.path.localeCompare(y.path, "sk"),
              );
              const withAssets = all.filter((x) => x.assets > 0);
              const empty = all.length - withAssets.length;
              const shown = showEmptySources ? all : withAssets;
              const kind = (x: MissingSource) =>
                x.offline
                  ? "Disk nie je pripojený"
                  : /^[A-Za-z]:\\|^\\\\/.test(x.path)
                    ? "Priečinok neexistuje"
                    : "Zariadenie nie je pripojené";
              return (
                <>
                  {withAssets.length > 0 && (
                    <small className="settings-empty">
                      Spolu {withAssets.reduce((n, x) => n + x.assets, 0).toLocaleString("sk-SK")} záznamov o súboroch v{" "}
                      {withAssets.length} zdrojoch, ktoré teraz nie sú dostupné.
                    </small>
                  )}
                  {shown.map((source) => (
                    <div className="settings-missing-source" key={source.path}>
                      <span>
                        <b>{kind(source)}</b>
                        <span title={source.path}>{source.path}</span>
                        <small>{source.assets.toLocaleString("sk-SK")} záznamov o súboroch</small>
                      </span>
                      <button onClick={() => void onRemoveSource(source.path)}>Odstrániť z katalógu…</button>
                    </div>
                  ))}
                  {!all.length && (
                    <small className="settings-empty">Katalóg neobsahuje žiadne offline ani chýbajúce zdroje.</small>
                  )}
                  {empty > 0 && (
                    <label className="settings-empty">
                      <input
                        type="checkbox"
                        checked={showEmptySources}
                        onChange={(e) => setShowEmptySources(e.target.checked)}
                      />{" "}
                      Zobraziť aj {empty} prázdnych záznamov priečinkov (bez fotiek)
                    </label>
                  )}
                </>
              );
            })()}
          </section>
          <section className="settings-section">
            <h3>Zobrazenie</h3>
            <label className="settings-check">
              <input
                type="checkbox"
                disabled={saving}
                checked={otherFiles}
                onChange={(e) => editDraft({ showOtherFiles: e.target.checked })}
              />{" "}
              Zobrazovať aj iné súbory než fotky a videá
            </label>
            <label className="settings-check ui-scale-setting">
              Veľkosť písma rozhrania:{" "}
              <select disabled={saving} value={scale} onChange={(e) => editDraft({ uiScale: Number(e.target.value) })}>
                <option value={1}>Malé (predvolené)</option>
                <option value={1.1}>Stredné</option>
                <option value={1.2}>Veľké</option>
              </select>
            </label>
            <p className="settings-help">
              Inak sú skryté (zip, log, pdf…). Dočasne ich ukážeš vo Filtroch voľbou „Typ: všetky súbory“.
            </p>
          </section>
          <section className="settings-section">
            <h3>Externé editory</h3>
            <p className="settings-help">
              Programy, v ktorých otvoríš fotky z kontextového menu. Prvý v zozname je predvolený.
            </p>
            {editors.length === 0 ? (
              <small className="settings-empty">Zatiaľ žiadny editor.</small>
            ) : (
              <div className="settings-editors">
                {editors.map((editor, index) => (
                  <div key={editor.path} className="settings-editor">
                    <input
                      className="editor-name"
                      disabled={editorControlsDisabled}
                      value={editor.name}
                      onChange={(e) => setEditor(index, { name: e.target.value })}
                      title="Názov v menu"
                    />
                    <span className="rule-path" title={editor.path}>
                      {editor.path}
                    </span>
                    <label title="Program otvorí všetky vybrané súbory naraz">
                      <input
                        type="checkbox"
                        disabled={editorControlsDisabled}
                        checked={editor.multi}
                        onChange={(e) => setEditor(index, { multi: e.target.checked })}
                      />{" "}
                      viac súborov
                    </label>
                    <button
                      disabled={editorControlsDisabled || index === 0}
                      onClick={() => moveEditor(index, index - 1)}
                      title="Vyššie"
                    >
                      ↑
                    </button>
                    <button
                      disabled={editorControlsDisabled || index === editors.length - 1}
                      onClick={() => moveEditor(index, index + 1)}
                      title="Nižšie"
                    >
                      ↓
                    </button>
                    <button
                      disabled={editorControlsDisabled || index === 0}
                      onClick={() => moveEditor(index, 0)}
                      title="Nastaviť ako predvolený"
                    >
                      Predvolený
                    </button>
                    <button
                      disabled={editorControlsDisabled}
                      onClick={() => editDraft({ editors: editors.filter((_, i) => i !== index) })}
                      title="Odstrániť zo zoznamu"
                    >
                      Odstrániť
                    </button>
                  </div>
                ))}
              </div>
            )}
            <div className="settings-add">
              {editorsSuggested() && (
                <button disabled={editorControlsDisabled} onClick={() => void saveDetectedEditor()}>
                  Uložiť zistený editor
                </button>
              )}
              <button disabled={editorControlsDisabled} onClick={() => void addEditor()}>
                {picking ? "Vyberáš program…" : "Pridať program…"}
              </button>
            </div>
            {editorError && <small className="settings-error">{editorError}</small>}
          </section>
          <section className="settings-section">
            <h3>Import a karanténa</h3>
            <strong>Importovací (zdrojový) priečinok</strong>
            <p className="settings-help" title={incoming}>
              {incoming || "Priečinok zatiaľ nie je vybraný."}
            </p>
            <div className="settings-add">
              <button disabled={readOnly || saving} onClick={() => setIncomingPicker(true)}>
                Vybrať priečinok…
              </button>
              {incoming && (
                <button disabled={readOnly || saving} onClick={() => editDraft({ incomingFolder: "" })}>
                  Zrušiť výber
                </button>
              )}
            </div>
            {quarantine && (
              <form ref={quarantineForm} className="quarantine-settings" onSubmit={(event) => event.preventDefault()}>
                <fieldset disabled={readOnly || saving}>
                  <label>
                    Priečinok karantény
                    <input
                      value={quarantine.folder}
                      placeholder={quarantine.quarantineFolder || "_Karanténa"}
                      onChange={(event) => setQuarantine({ ...quarantine, folder: event.target.value })}
                    />
                  </label>
                  {(
                    [
                      ["moveAfterDays", "Presunúť do karantény po (dňoch)", "nepresúva sa", 60],
                      ["deleteAfterDays", "Zmazať z karantény po (dňoch)", "nemaže sa", 30],
                      ["editAfterDays", "Na úpravu: po koľkých dňoch ponúknuť do karantény", "neponúka sa", 90],
                    ] as const
                  ).map(([key, title, offText, fallback]) => {
                    const value = quarantine[key];
                    const off = value === 0;
                    return (
                      <div className="quarantine-days-field" key={key}>
                        <label htmlFor={`quarantine-${key}`}>{title}</label>
                        <span className="quarantine-days-control">
                          <input
                            id={`quarantine-${key}`}
                            type="number"
                            min={off ? 0 : 1}
                            max="4294967295"
                            required
                            disabled={off}
                            placeholder={offText}
                            value={off || Number.isNaN(value) ? "" : value}
                            onChange={(event) => {
                              const next = event.target.valueAsNumber;
                              if (next > 0) lastDays.current[key] = next;
                              setQuarantine({ ...quarantine, [key]: next });
                            }}
                          />
                          <label className="quarantine-days-off" title="Vypnúť túto kontrolu pri štarte">
                            <input
                              type="checkbox"
                              checked={off}
                              onChange={(event) => {
                                if (event.target.checked && value > 0) lastDays.current[key] = value;
                                setQuarantine({
                                  ...quarantine,
                                  [key]: event.target.checked ? 0 : (lastDays.current[key] ?? fallback),
                                });
                              }}
                            />{" "}
                            vypnuté
                          </label>
                        </span>
                      </div>
                    );
                  })}
                  <label>
                    Spravovať len fotky nasnímané od (dátum)
                    <input
                      type="date"
                      required
                      value={quarantine.manageFrom}
                      onChange={(event) => setQuarantine({ ...quarantine, manageFrom: event.target.value })}
                    />
                  </label>
                  <small>
                    Prázdna cesta použije priečinok _Karanténa vedľa importu. Voľba vypnuté vypne príslušnú kontrolu pri
                    štarte.
                  </small>
                </fieldset>
              </form>
            )}
          </section>
          <section className="settings-section">
            <h3>AI</h3>
            {aiAvailable ? (
              <>
                <label className="settings-check">
                  <input
                    type="checkbox"
                    disabled={saving}
                    checked={enableAi}
                    onChange={(event) => editDraft({ aiEnabled: event.target.checked })}
                  />{" "}
                  Zapnúť AI (hľadanie obsahom, návrhy, farby, duplicity)
                </label>
                <label className="settings-check">
                  <input
                    type="checkbox"
                    disabled={saving}
                    checked={loadModelAtStart}
                    onChange={(event) => editDraft({ aiLoadModelAtStart: event.target.checked })}
                  />{" "}
                  Načítať AI model pri štarte
                </label>
                <p className="settings-help">Zmena sa prejaví pri ďalšom zapnutí AI.</p>
                <p className="settings-help">
                  {aiStatusText.replace(/…$/, "")}.{" "}
                  {!aiEnabled
                    ? ""
                    : aiModelState === "ready" || aiModelState === "loading"
                      ? "Model je v pamäti grafickej karty; vypnutím AI sa uvoľní."
                      : "Model nie je načítaný a grafickú kartu nezaťažuje. Načíta sa až pri hľadaní obsahom alebo po Spracovať čakajúce fotografie."}
                </p>
              </>
            ) : (
              <p className="settings-help">AI modul nie je nainštalovaný.</p>
            )}
          </section>
          <footer className="settings-footer confirm-actions">
            <div className="settings-save-status" role="status">
              {saveError && <small className="settings-error">{saveError}</small>}
              {saved && <small>Uložené</small>}
            </div>
            <button disabled={!dirty || editorControlsDisabled} onClick={() => void save()}>
              {saving ? "Ukladám…" : "Uložiť"}
            </button>
            <button disabled={saving} onClick={close}>
              Zavrieť
            </button>
          </footer>
        </div>
      </div>
      {incomingPicker && (
        <FileOperationDialog
          mode="select"
          initialPath={incoming}
          onChoose={(path) => {
            editDraft({ incomingFolder: path });
            setIncomingPicker(false);
          }}
          onClose={() => setIncomingPicker(false)}
        />
      )}
    </>
  );
}
