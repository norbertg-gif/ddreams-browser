import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useId, useRef, useState } from "react";
import type { CatalogNode } from "../bindings/CatalogNode";
import type { SavedSearch } from "../bindings/SavedSearch";
import type { SearchCriteria } from "../bindings/SearchCriteria";
import type { SearchExifValues } from "../bindings/SearchExifValues";
import type { SearchRule } from "../bindings/SearchRule";
import type { ValueCount } from "../bindings/ValueCount";
import "./SearchPanel.css";

type FieldType = "number" | "date" | "text" | "bool" | "enum" | "tree";
type Field = { value: string; label: string; type: FieldType; unit?: string };
const groups: { label: string; fields: Field[] }[] = [
  { label: "Súbor", fields: [
    { value: "size", label: "Veľkosť", type: "number", unit: "MB" },
    { value: "modified", label: "Dátum úpravy súboru", type: "date" },
    { value: "name", label: "Názov", type: "text" },
    { value: "ext", label: "Prípona", type: "text" },
    { value: "path", label: "Cesta", type: "text" },
  ] },
  { label: "Obrázok", fields: [
    { value: "width", label: "Šírka", type: "number", unit: "px" },
    { value: "height", label: "Výška", type: "number", unit: "px" },
    { value: "orientation", label: "Orientácia", type: "enum" },
  ] },
  { label: "Dátum snímky", fields: [{ value: "taken", label: "Dátum snímky", type: "date" }] },
  { label: "EXIF", fields: [
    { value: "camera", label: "Fotoaparát", type: "text" },
    { value: "lens", label: "Objektív", type: "text" },
    { value: "iso", label: "ISO", type: "number" },
    { value: "aperture", label: "Clona", type: "number", unit: "f/" },
    { value: "exposure", label: "Expozičný čas", type: "number", unit: "s" },
    { value: "focal", label: "Ohnisko", type: "number", unit: "mm" },
    { value: "gps", label: "GPS", type: "bool" },
  ] },
  { label: "Katalóg", fields: [
    { value: "rating", label: "Hodnotenie", type: "number", unit: "0–5" },
    { value: "label", label: "Štítok", type: "text" },
    { value: "tagged", label: "Označené", type: "bool" },
    { value: "category", label: "Kategória", type: "tree" },
    { value: "keyword", label: "Kľúčové slovo", type: "tree" },
    { value: "description", label: "Popis alebo poznámky", type: "text" },
  ] },
];
const fields = new Map(groups.flatMap(group => group.fields.map(field => [field.value, field] as const)));
const operators = {
  number: [["eq", "Rovná sa"], ["ne", "Nerovná sa"], ["gt", "Viac ako"], ["lt", "Menej ako"],
    ["between", "Medzi (vrátane)"], ["empty", "Je prázdne"]],
  date: [["on", "V deň"], ["before", "Pred dňom"], ["after", "Po dni"],
    ["between", "Medzi (vrátane)"], ["empty", "Je prázdne"]],
  text: [["eq", "Rovná sa"], ["ne", "Nerovná sa"], ["contains", "Obsahuje"],
    ["notContains", "Neobsahuje"], ["empty", "Je prázdne"]],
  bool: [["yes", "Áno"], ["no", "Nie"]],
  enum: [["eq", "Rovná sa"], ["ne", "Nerovná sa"]],
  tree: [["has", "Má"], ["hasNot", "Nemá"]],
} as const;
const noValue = (op: string) => op === "empty" || op === "yes" || op === "no";
const emptyDraft: Omit<SearchCriteria, "rules"> = { mode: "all", scope: "catalog", folders: [] };
const noExif: SearchExifValues = { indexed: 0, cameras: [], lenses: [] };
const orientations = [
  ["landscape", "Na šírku"], ["portrait", "Na výšku"], ["square", "Štvorec"],
];
const skNumber = new Intl.NumberFormat("sk-SK");
const folderKey = (path: string) => path.replace(/[\\/]+$/g, "").replace(/\//g, "\\").toLowerCase();

type FolderProgress = {
  token: string;
  phase: "walk" | "exif" | "done" | "cancelled" | "error";
  done: number;
  total: number;
  found: number;
  message?: string;
};

async function runFolderSearch(criteria: SearchCriteria, onProgress: (progress: FolderProgress) => void) {
  let token: string | undefined;
  const early = new Map<string, FolderProgress>();
  let finish: (progress: FolderProgress) => void = () => {};
  const completed = new Promise<FolderProgress>(resolve => { finish = resolve; });
  const update = (progress: FolderProgress) => {
    onProgress(progress);
    if (progress.phase === "done" || progress.phase === "cancelled" || progress.phase === "error") finish(progress);
  };
  // Subscribe before starting so an empty directory can finish before the token arrives.
  const unlisten = await listen<FolderProgress>("folder-search-progress", ({ payload }) => {
    if (!token) early.set(payload.token, payload);
    else if (payload.token === token) update(payload);
  });
  try {
    token = await invoke<string>("start_folder_search", { criteria });
    update(early.get(token) ?? { token, phase: "walk", done: 0, total: 0, found: 0 });
    early.clear();
    return await completed;
  } finally {
    unlisten();
  }
}

type TreeKind = "category" | "keyword";
type DraftRule = SearchRule & { key: number };
type Choice = { value: string; label: string };
type Props = {
  active: boolean;
  folderPath?: string;
  readonly: boolean;
  labels: ValueCount[];
  refreshToken: number;
  onSearch: (criteria: SearchCriteria, savedName?: string, searchToken?: string) => void;
};

function ChoiceSelect({ items, value, onChange }: { items: Choice[]; value: string; onChange: (value: string) => void }) {
  const selected = items.find(item => item.value === value);
  return <select aria-label="Hodnota" title={selected?.label} value={value}
    onChange={event => onChange(event.target.value)} required>
    <option value="">Vyberte hodnotu</option>
    {value && !selected && <option value={value}>{value}</option>}
    {items.map(item => <option key={item.value} value={item.value}>{item.label}</option>)}
  </select>;
}

function TreePicker({ nodes, value, onChange }: { nodes: CatalogNode[]; value: string; onChange: (value: string) => void }) {
  const [query, setQuery] = useState("");
  const normalized = query.trim().toLocaleLowerCase("sk");
  const items = nodes.filter(node => String(node.id) === value || node.name.toLocaleLowerCase("sk").includes(normalized))
    .map(node => ({ value: String(node.id), label: node.name }));
  return <div className="criteria-fields">
    <input type="search" aria-label="Nájsť v zozname" placeholder="Nájsť podľa cesty…" value={query}
      onChange={event => setQuery(event.target.value)} onKeyDown={event => { if (event.key === "Enter") event.preventDefault(); }}/>
    <ChoiceSelect items={items} value={value} onChange={onChange}/>
  </div>;
}

function RuleValue({ rule, field, choices, nodes, allowCustom, onChange }: {
  rule: SearchRule; field: Field; choices?: ValueCount[]; nodes: CatalogNode[]; onChange: (patch: Partial<SearchRule>) => void;
  allowCustom: boolean;
}) {
  const listId = useId();
  const value = rule.value ?? "";
  const change = (next: string) => onChange({ value: next });
  if (noValue(rule.op)) return null;
  if (field.type === "tree") return <TreePicker nodes={nodes} value={value} onChange={change}/>;
  if (field.type === "enum") return <ChoiceSelect value={value} onChange={change}
    items={orientations.map(([value, label]) => ({ value, label }))}/>;
  if (choices && !allowCustom && (rule.op === "eq" || rule.op === "ne")) {
    return <ChoiceSelect value={value} onChange={change}
      items={choices.map(({ value, count }) => ({ value, label: `${value} (${skNumber.format(count)})` }))}/>;
  }
  const exposure = field.value === "exposure";
  const type = field.type === "date" ? "date" : field.type === "number" && !exposure ? "number" : "text";
  const limit = field.value === "rating" ? { min: 0, max: 5, step: 1 } : { step: "any" };
  const render = (key: "value" | "value2", label: string) => <label className="criteria-value">
    <input aria-label={label} type={type} required value={rule[key] ?? ""}
      {...(type === "number" ? limit : {})}
      placeholder={exposure ? "1/250 alebo 2" : undefined}
      list={choices ? listId : undefined}
      onChange={event => onChange({ [key]: event.target.value })}/>
    {field.unit && <span>{field.unit}</span>}
  </label>;
  return <div className="criteria-fields">
    {render("value", rule.op === "between" ? "Dolná hranica" : "Hodnota")}
    {rule.op === "between" && render("value2", "Horná hranica")}
    {choices && <datalist id={listId}>{choices.map(item => <option key={item.value} value={item.value}/>)}</datalist>}
  </div>;
}

export default function SearchPanel({ active, folderPath, readonly, labels, refreshToken, onSearch }: Props) {
  const [draft, setDraft] = useState(emptyDraft);
  const [rules, setRules] = useState<DraftRule[]>([]);
  const nextKey = useRef(0);
  const [saved, setSaved] = useState<SavedSearch[] | null>(null);
  const [selectedId, setSelectedId] = useState<number>();
  const [loadedName, setLoadedName] = useState<string>();
  const [exif, setExif] = useState<SearchExifValues>();
  const [trees, setTrees] = useState<Partial<Record<TreeKind, CatalogNode[]>>>({});
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [picking, setPicking] = useState(false);
  const [searching, setSearching] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [progress, setProgress] = useState<FolderProgress>();
  const navigate = useRef(onSearch);
  navigate.current = onSearch;
  const selected = saved?.find(item => item.id === selectedId);
  const needsCategory = rules.some(rule => rule.field === "category");
  const needsKeyword = rules.some(rule => rule.field === "keyword");
  const form = useRef<HTMLFormElement>(null);
  const needsFolders = draft.scope === "folders" && draft.folders.length === 0;

  useEffect(() => {
    if (!active || saved) return;
    let current = true;
    void invoke<SavedSearch[]>("list_saved_searches")
      .then(items => { if (current) setSaved(items); })
      .catch(error => { if (current) setError(`Uložené hľadania sa nepodarilo načítať. ${error}`); });
    return () => { current = false; };
  }, [active, saved]);

  useEffect(() => {
    if (!active) return;
    let current = true;
    const load = () => {
      void invoke<SearchExifValues>("search_exif_values")
        .then(values => { if (current) setExif(values); })
        .catch(error => { if (current) setError(`EXIF hodnoty sa nepodarilo načítať. ${error}`); });
    };
    load();
    const timer = window.setInterval(load, 30_000);
    return () => { current = false; window.clearInterval(timer); };
  }, [active]);

  useEffect(() => {
    if (!active) return;
    let current = true;
    const load = async (kind: TreeKind) => {
      const nodes: CatalogNode[] = [];
      while (current) {
        const page = await invoke<CatalogNode[]>("search_catalog_tree",
          { kind, query: "", includeChildren: false, offset: nodes.length, limit: 500 });
        nodes.push(...page);
        if (page.length < 500) break;
      }
      if (current) setTrees(previous => ({ ...previous, [kind]: nodes }));
    };
    const report = (error: unknown) => { if (current) setError(`Položky katalógu sa nepodarilo načítať. ${error}`); };
    if (needsCategory) void load("category").catch(report);
    if (needsKeyword) void load("keyword").catch(report);
    return () => { current = false; };
  }, [active, needsCategory, needsKeyword, refreshToken]);

  const criteria = (): SearchCriteria => ({
    ...draft, rules: rules.map(({ key, ...rule }) => rule),
  });
  const editRule = (key: number, patch: Partial<SearchRule>) => {
    setLoadedName(undefined);
    setRules(current => current.map(rule => rule.key === key ? { ...rule, ...patch } : rule));
  };
  const changeScope = (scope: SearchCriteria["scope"]) => {
    setLoadedName(undefined);
    setDraft(current => ({ ...current, scope }));
  };
  const editFolders = (update: (folders: string[]) => string[]) => {
    setLoadedName(undefined);
    setDraft(current => ({ ...current, folders: update(current.folders) }));
  };
  const addFolder = (path: string) => {
    editFolders(folders => folders.some(folder => folderKey(folder) === folderKey(path)) ? folders : [...folders, path]);
  };
  const pickFolder = async () => {
    setPicking(true);
    setError("");
    try {
      const path = await invoke<string | null>("pick_folder");
      if (path) addFolder(path);
    } catch (error) {
      setError(`Priečinok sa nepodarilo vybrať. ${error}`);
    } finally {
      setPicking(false);
    }
  };
  const loadSaved = () => {
    if (!selected) return;
    const { rules, ...options } = selected.criteria;
    setDraft(options);
    setRules(rules.map(rule => ({ ...rule, key: nextKey.current++ })));
    setLoadedName(selected.name);
    setError("");
  };
  const save = async () => {
    if (!form.current?.reportValidity()) return;
    const name = window.prompt("Názov hľadania", loadedName ?? "")?.trim();
    if (!name) return;
    setBusy(true);
    setError("");
    try {
      const item = await invoke<SavedSearch>("save_search", { name, criteria: criteria() });
      setSaved(previous => [...(previous ?? []).filter(entry => entry.id !== item.id), item]
        .sort((a, b) => a.name.localeCompare(b.name, "sk")));
      setSelectedId(item.id);
      setLoadedName(item.name);
    } catch (error) {
      setError(`Hľadanie sa nepodarilo uložiť. ${error}`);
    } finally {
      setBusy(false);
    }
  };
  const remove = async () => {
    if (!selected || !window.confirm(`Zmazať hľadanie „${selected.name}“?`)) return;
    setBusy(true);
    setError("");
    try {
      await invoke("delete_saved_search", { id: selected.id });
      setSaved(previous => previous?.filter(item => item.id !== selected.id) ?? []);
      if (loadedName === selected.name) setLoadedName(undefined);
      setSelectedId(undefined);
    } catch (error) {
      setError(`Hľadanie sa nepodarilo zmazať. ${error}`);
    } finally {
      setBusy(false);
    }
  };

  const submit = async () => {
    if (searching || needsFolders) return;
    const request = criteria();
    setError("");
    setProgress(undefined);
    if (request.scope === "catalog") {
      onSearch(request, loadedName);
      return;
    }
    setSearching(true);
    try {
      const result = await runFolderSearch(request, setProgress);
      if (result.phase === "error") setError(result.message ?? "Hľadanie v priečinkoch zlyhalo.");
      else navigate.current(request, loadedName, result.token);
    } catch (error) {
      setError(`Hľadanie v priečinkoch zlyhalo. ${error}`);
    } finally {
      setSearching(false);
      setStopping(false);
    }
  };
  const stop = async () => {
    if (!progress?.token || stopping) return;
    setStopping(true);
    try {
      await invoke("cancel_folder_search", { token: progress.token });
    } catch (error) {
      setError(`Hľadanie sa nepodarilo zastaviť. ${error}`);
      setStopping(false);
    }
  };

  const { indexed, cameras, lenses } = exif ?? noExif;
  const namedLabels = labels.filter(item => item.value !== "");
  return <form ref={form} className="criteria-search" onSubmit={event => {
    event.preventDefault();
    void submit();
  }}>
    <div className="criteria-fields">
      <select aria-label="Uložené hľadania" value={selectedId ?? ""} disabled={busy}
        onChange={event => setSelectedId(event.target.value ? Number(event.target.value) : undefined)}>
        <option value="">Uložené hľadania</option>
        {saved?.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
      </select>
      <div className="criteria-buttons">
        <button type="button" disabled={!selected || busy} onClick={loadSaved}>Načítať</button>
        <button type="button" disabled={readonly || busy || saved === null || needsFolders} onClick={() => void save()}>Uložiť ako…</button>
        <button type="button" disabled={readonly || !selected || busy} onClick={() => void remove()}>Zmazať</button>
      </div>
    </div>
    <select aria-label="Platnosť kritérií" value={draft.mode} onChange={event => {
      const mode = event.target.value === "any" ? "any" : "all";
      setLoadedName(undefined);
      setDraft(current => ({ ...current, mode }));
    }}>
      <option value="all">Všetky platia (A)</option>
      <option value="any">Aspoň jedno (ALEBO)</option>
    </select>
    <select aria-label="Rozsah hľadania" value={draft.scope}
      onChange={event => changeScope(event.target.value === "folders" ? "folders" : "catalog")}>
      <option value="catalog">Celý katalóg</option>
      <option value="folders">Vybrané priečinky</option>
    </select>
    {draft.scope === "folders" && <div className="criteria-fields">
      {draft.folders.map((path, index) => <div className="criteria-folder" key={path}>
        <span title={path}>{path}</span>
        <button type="button" aria-label={`Odstrániť priečinok ${path}`}
          onClick={() => editFolders(folders => folders.filter((_, position) => position !== index))}>✕</button>
      </div>)}
      <div className="criteria-buttons">
        <button type="button" disabled={!folderPath || draft.folders.some(path => folderKey(path) === folderKey(folderPath))}
          onClick={() => { if (folderPath) addFolder(folderPath); }}>+ Aktuálny priečinok</button>
        <button type="button" disabled={picking} onClick={() => void pickFolder()}>+ Vybrať…</button>
      </div>
    </div>}
    {rules.map(rule => {
      const field = fields.get(rule.field);
      const choices = rule.field === "camera" ? cameras : rule.field === "lens" ? lenses
        : rule.field === "label" ? namedLabels : undefined;
      const nodes = rule.field === "category" || rule.field === "keyword" ? trees[rule.field] ?? [] : [];
      return <div className="criteria-rule" key={rule.key}>
        <div className="criteria-rule-header">
          <select aria-label="Pole kritéria" value={rule.field} onChange={event => {
            const next = fields.get(event.target.value);
            if (next) editRule(rule.key, { field: next.value, op: operators[next.type][0][0], value: null, value2: null });
          }}>
            {!field && <option value={rule.field}>{rule.field}</option>}
            {groups.map(group => <optgroup key={group.label} label={group.label}>
              {group.fields.map(item => <option key={item.value} value={item.value}>{item.label}</option>)}
            </optgroup>)}
          </select>
          <button type="button" aria-label="Odstrániť kritérium" onClick={() => {
            setLoadedName(undefined);
            setRules(current => current.filter(item => item.key !== rule.key));
          }}>✕</button>
        </div>
        {field && <>
          <select aria-label="Operátor" value={rule.op}
            onChange={event => editRule(rule.key, { op: event.target.value })}>
            {!operators[field.type].some(([op]) => op === rule.op) && <option value={rule.op}>{rule.op}</option>}
            {operators[field.type].map(([value, label]) => <option key={value} value={value}>{label}</option>)}
          </select>
          <RuleValue key={rule.field} rule={rule} field={field} choices={choices} nodes={nodes}
            allowCustom={draft.scope === "folders" && (rule.field === "camera" || rule.field === "lens")}
            onChange={patch => editRule(rule.key, patch)}/>
        </>}
      </div>;
    })}
    <button type="button" onClick={() => {
      const key = nextKey.current++;
      setLoadedName(undefined);
      setRules(current => [...current, { key, field: "size", op: "gt", value: "50" }]);
    }}>+ Pridať kritérium</button>
    <div className="criteria-buttons">
      <button type="submit" disabled={searching || needsFolders}>Hľadať</button>
      <button type="button" onClick={() => {
        setDraft(emptyDraft);
        setRules([]);
        setLoadedName(undefined);
        setSelectedId(undefined);
        setError("");
        if (!searching) setProgress(undefined);
      }}>Vymazať</button>
    </div>
    {(searching || progress?.phase === "cancelled" || !!progress?.message && progress.phase === "done") &&
      <div className="criteria-progress">
        <small role="status">{progress?.phase === "exif"
          ? `Čítam EXIF ${skNumber.format(progress.done)} / ${skNumber.format(progress.total)} · nájdené ${skNumber.format(progress.found)}`
          : progress?.phase === "cancelled" ? `Hľadanie zastavené · nájdené ${skNumber.format(progress.found)}`
          : progress?.phase === "done" ? `Hľadanie dokončené · nájdené ${skNumber.format(progress.found)}`
          : `Prechádzam priečinky… ${skNumber.format(progress?.done ?? 0)} súborov`}</small>
        {progress?.message && progress.phase !== "error" && <small>{progress.message}</small>}
        {searching && <button type="button" disabled={!progress?.token || stopping} onClick={() => void stop()}>
          {stopping ? "Zastavujem…" : "Zastaviť"}
        </button>}
      </div>}
    <small>{draft.scope === "folders" ? "Súborom mimo katalógu sa EXIF číta z disku – pri tisícoch fotiek to môže trvať niekoľko minút."
      : `EXIF kritériá vidia len súbory v EXIF indexe (${exif ? skNumber.format(indexed) : "…"})`}</small>
    {error && <small role="alert">{error}</small>}
  </form>;
}
