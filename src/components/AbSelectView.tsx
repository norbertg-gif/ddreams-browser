import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { replayAbSelection, type AbChoice, type AbEntry } from "../abSelect";
import { readStored, writeStored } from "../storage";
import { formatSlovakDate } from "../thumbnailInfo";
import type { Asset, AssetQuality, FormatTable, TileExifMetadataItem } from "../types";
import { formatBytes, formatFor, QUALITY_FLAG_TEXT, thumbUrl, type GridAsset } from "./AssetGrid";
import { ComparePane, fit, type PaneHandle } from "./CompareView";
import { createFullImageQueue } from "./useFullImage";

const fields = [
  ["iso", "ISO"],
  ["shutter", "Čas uzávierky"],
  ["aperture", "Clona"],
  ["focalLength", "Ohnisková vzdialenosť"],
  ["lens", "Objektív"],
  ["sharpness", "Ostrosť"],
  ["flags", "Upozornenia kvality"],
  ["resolution", "Rozlíšenie"],
  ["size", "Veľkosť súboru"],
  ["dateTaken", "Čas záberu"],
] as const;
type Field = (typeof fields)[number][0];
const infoKey = "ddreams.abInfo";
const defaultFields: Field[] = ["iso", "shutter", "aperture", "sharpness", "flags"];
const exifFields = ["iso", "shutter", "aperture", "focalLength", "lens", "dateTaken"];

function fieldValue(field: Field, asset: Asset, exif?: TileExifMetadataItem, quality?: AssetQuality): string {
  switch (field) {
    case "resolution":
      return asset.width && asset.height ? `${asset.width} × ${asset.height}` : "";
    case "size":
      return formatBytes(asset.size);
    case "dateTaken":
      return formatSlovakDate(asset.exifDate ?? exif?.dateTaken);
    case "sharpness":
      return quality && Number.isFinite(quality.sharp)
        ? quality.sharp.toLocaleString("sk-SK", { maximumFractionDigits: 2 })
        : "";
    case "flags":
      return quality ? quality.flags.map((flag) => QUALITY_FLAG_TEXT[flag] ?? flag).join(", ") || "Bez upozornení" : "";
    default:
      return exif?.[field] ?? "";
  }
}

type Props = {
  photos: GridAsset[];
  skipped: number;
  epoch: number;
  qualityToken: number;
  uiScale: number;
  formats: FormatTable;
  initialRawDecode: boolean;
  onClose: () => void;
  onRestoreFocus: () => void;
  onConfirm: (session: string, choices: AbChoice[], rest: number[], onRecorded: () => void) => Promise<void>;
};

export default function AbSelectView({
  photos,
  skipped,
  epoch,
  qualityToken,
  uiScale,
  formats,
  initialRawDecode,
  onClose,
  onRestoreFocus,
  onConfirm,
}: Props) {
  const [session] = useState(() => crypto.randomUUID());
  const [targetInput, setTargetInput] = useState("");
  const [started, setStarted] = useState(false);
  const [log, setLog] = useState<AbEntry[]>([]);
  const [finished, setFinished] = useState(false);
  const [camera, setCamera] = useState(fit);
  const [rawDecode, setRawDecode] = useState(initialRawDecode);
  const [infoOpen, setInfoOpen] = useState(false);
  const [infoFields, setInfoFields] = useState(() => {
    const stored = readStored<unknown>(infoKey, defaultFields);
    return Array.isArray(stored)
      ? fields.map(([field]) => field).filter((field) => stored.includes(field))
      : defaultFields;
  });
  const [queue] = useState(createFullImageQueue);
  const [exif, setExif] = useState(new Map<number, TileExifMetadataItem>());
  const [quality, setQuality] = useState(new Map<number, AssetQuality>());
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const confirming = useRef(false);
  const overlay = useRef<HTMLElement>(null);
  const panes = useRef<(PaneHandle | null)[]>([]);
  const activeSide = useRef(0);
  const lastPick = useRef(-Infinity);
  const assets = useMemo(() => new Map(photos.map(({ asset }) => [asset.id, asset])), [photos]);
  const ids = useMemo(() => [...assets.keys()], [assets]);
  const target = targetInput === "" ? null : Number(targetInput);
  const state = useMemo(() => replayAbSelection(ids, target, log), [ids, target, log]);
  const phase = !started ? "start" : finished ? "summary" : state.phase;
  const [left, right] = state.pair ?? [];

  useLayoutEffect(() => onRestoreFocus, [onRestoreFocus]);
  useLayoutEffect(() => {
    if (started) overlay.current?.focus({ preventScroll: true });
  }, [started, phase]);
  useEffect(() => {
    if (!started) return;
    let active = true;
    void invoke<AssetQuality[]>("get_asset_quality", { assetIds: ids })
      .then((rows) => {
        if (active) setQuality(new Map(rows.map((row) => [row.assetId, row])));
      })
      .catch((reason) => console.warn("A/B výber: kvalita fotiek", reason));
    return () => {
      active = false;
    };
  }, [ids, qualityToken, started]);
  useEffect(() => {
    if (phase !== "compare" || left === undefined || right === undefined) return;
    let active = true;
    void invoke<TileExifMetadataItem[]>("get_thumbnail_metadata", { assetIds: [left, right], fields: exifFields })
      .then((rows) => {
        if (!active) return;
        setExif((previous) => {
          const next = new Map(previous);
          for (const row of rows) next.set(row.assetId, row);
          return next;
        });
      })
      .catch((reason) => console.warn("A/B výber: EXIF", reason));
    return () => {
      active = false;
    };
  }, [left, right, phase]);

  const pick = (side: number | "tie") => {
    if (phase !== "compare" || !state.pair) return;
    // An accidental double click must not silently decide the next, unseen pair too.
    const now = performance.now();
    if (now - lastPick.current < 250) return;
    lastPick.current = now;
    if (side === "tie") {
      setLog([...log, { tie: state.pair }]);
      return;
    }
    const [winner, loser] = side === 0 ? state.pair : [state.pair[1], state.pair[0]];
    activeSide.current = side;
    setLog([...log, { winner, loser }]);
  };
  const undo = () => {
    setError("");
    // "Stačilo" adds no log entry, so undoing it only returns to the between-rounds screen.
    if (finished) setFinished(false);
    else setLog((previous) => previous.slice(0, -1));
  };
  const cancel = () => {
    if (confirming.current) return;
    if (!log.some((entry) => entry !== "next round") || window.confirm("Zahodiť A/B výber?")) onClose();
  };
  useEffect(() => {
    const keyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || document.querySelector(".modal-backdrop,[role=alertdialog]")) return;
      const { key } = event;
      if (key === "Tab") {
        const controls = overlay.current?.querySelectorAll<HTMLElement>("button:not(:disabled), input:not(:disabled)");
        if (!controls?.length) return;
        const active = document.activeElement;
        const first = controls[0];
        const last = controls[controls.length - 1];
        if (
          active !== overlay.current &&
          overlay.current?.contains(active) &&
          active !== (event.shiftKey ? first : last)
        )
          return;
        (event.shiftKey ? last : first).focus();
      } else if (key === "Escape" || key === "F2") {
        if (key === "Escape" && !event.repeat) cancel();
      } else {
        if (phase === "start" || saving || event.ctrlKey || event.altKey || event.metaKey) return;
        if (key === "Backspace") {
          if (!event.repeat && (log.length || finished)) undo();
        } else if (phase === "compare" && ["ArrowLeft", "ArrowRight", "ArrowDown"].includes(key)) {
          if (!event.repeat) pick(key === "ArrowDown" ? "tie" : key === "ArrowLeft" ? 0 : 1);
        } else if (phase === "compare" && ["+", "=", "-", "−"].includes(key)) {
          panes.current[activeSide.current]?.zoom(key === "+" || key === "=" ? 1.2 : 1 / 1.2);
        } else return;
      }
      event.preventDefault();
      event.stopImmediatePropagation();
    };
    window.addEventListener("keydown", keyDown, true);
    return () => window.removeEventListener("keydown", keyDown, true);
  });

  const confirm = async () => {
    if (confirming.current) return;
    confirming.current = true;
    setSaving(true);
    setError("");
    try {
      await onConfirm(
        session,
        log
          .filter((entry) => entry !== "next round")
          .map((entry): AbChoice =>
            "tie" in entry ? { winner: entry.tie[0], loser: entry.tie[1], tie: true } : entry,
          ),
        state.rest,
        onClose,
      );
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason));
      setSaving(false);
      confirming.current = false;
    }
  };

  const undoButton = (
    <button disabled={(!log.length && !finished) || saving} onClick={undo}>
      Späť
    </button>
  );
  const cancelButton = (
    <button type="button" disabled={saving} onClick={cancel}>
      Zrušiť
    </button>
  );
  const thumbnails = (title: string, photoIds: number[]) => (
    <section className="ab-thumbnails">
      <h2>{title}</h2>
      <ul>
        {photoIds.map((id) => {
          const asset = assets.get(id)!;
          return (
            <li key={id} title={asset.name}>
              <img src={thumbUrl(asset, 0, epoch)} alt={asset.name} loading="lazy" />
              <span>{asset.name}</span>
            </li>
          );
        })}
      </ul>
    </section>
  );

  return (
    <section
      className="compare-overlay ab-overlay"
      role="dialog"
      aria-modal="true"
      aria-label="A/B výber"
      tabIndex={-1}
      ref={overlay}
    >
      <header className="compare-bar">
        <strong>A/B výber</strong>
        {phase === "compare" && (
          <>
            <span>
              Kolo {state.round} · porovnanie {state.comparison} z ~{state.total}
            </span>
            {undoButton}
            <button onClick={() => setCamera(camera.zoom ? fit : { ...fit, zoom: { pixels: 1 } })}>
              {camera.zoom ? "Prispôsobiť" : "1:1"}
            </button>
            <label>
              <input type="checkbox" checked={rawDecode} onChange={(event) => setRawDecode(event.target.checked)} />
              Dekódovať RAW
            </label>
            <div className="ab-gear">
              <button
                type="button"
                aria-label="Údaje pod fotkami"
                aria-expanded={infoOpen}
                onClick={() => setInfoOpen(!infoOpen)}
              >
                ⚙
              </button>
              {infoOpen && (
                <fieldset className="ab-info-options">
                  <legend>Údaje pod fotkami</legend>
                  {fields.map(([field, label]) => (
                    <label key={field}>
                      <input
                        type="checkbox"
                        checked={infoFields.includes(field)}
                        onChange={(event) => {
                          const checked = event.target.checked;
                          setInfoFields((current) => {
                            const next = checked ? [...current, field] : current.filter((value) => value !== field);
                            writeStored(infoKey, next);
                            return next;
                          });
                        }}
                      />
                      {label}
                    </label>
                  ))}
                </fieldset>
              )}
            </div>
            {cancelButton}
          </>
        )}
      </header>

      {phase === "start" && (
        <form
          className="ab-start confirm-dialog"
          onSubmit={(event) => {
            event.preventDefault();
            setStarted(true);
          }}
        >
          <label htmlFor="ab-target">Koľko fotiek má zostať?</label>
          <input
            id="ab-target"
            type="number"
            min={1}
            max={photos.length}
            step={1}
            autoFocus
            value={targetInput}
            onChange={(event) => setTargetInput(event.target.value)}
          />
          <p>Prázdne pole znamená, že sa rozhodneš počas kôl.</p>
          <p>
            Fotky na porovnanie: {photos.length}
            {skipped > 0 && ` · Preskočené položky: ${skipped}`}
          </p>
          <div className="ab-actions">
            <button type="submit">Začať</button>
            {cancelButton}
          </div>
        </form>
      )}
      {phase === "compare" && state.pair && (
        <div className="compare-grid">
          {state.pair.map((id, side, pair) => {
            const asset = assets.get(id)!;
            const other = assets.get(pair[1 - side])!;
            return (
              <ComparePane
                key={side}
                ref={(handle) => {
                  panes.current[side] = handle;
                }}
                asset={asset}
                active={false}
                epoch={epoch}
                uiScale={uiScale}
                queue={queue}
                rawDecode={rawDecode && formatFor(asset, formats)?.group === "raw"}
                camera={camera}
                onCamera={setCamera}
                onActivate={() => {
                  activeSide.current = side;
                }}
                onPick={() => pick(side)}
                captionExtra={
                  <>
                    {side === 0 && state.tiedCount > 0 && <span>+{state.tiedCount} v remíze</span>}
                    {fields
                      .filter(([field]) => infoFields.includes(field))
                      .map(([field, label]) => {
                        const value = fieldValue(field, asset, exif.get(id), quality.get(id));
                        const otherValue = fieldValue(field, other, exif.get(other.id), quality.get(other.id));
                        return (
                          <span key={field} className={value !== otherValue ? "ab-different" : undefined}>
                            {label} {value || "—"}
                          </span>
                        );
                      })}
                    <button
                      type="button"
                      onClick={() => pick(side)}
                      aria-label={`Táto · ${asset.name}`}
                      onKeyDown={(event) => {
                        if (event.repeat && (event.key === "Enter" || event.key === " ")) event.preventDefault();
                      }}
                    >
                      Táto
                    </button>
                  </>
                }
              />
            );
          })}
        </div>
      )}
      {phase === "compare" && (
        <div className="ab-actions">
          <button
            type="button"
            aria-keyshortcuts="ArrowDown"
            title="Obe sú rovnako dobré (↓)"
            onClick={() => pick("tie")}
            onKeyDown={(event) => {
              if (event.repeat && (event.key === "Enter" || event.key === " ")) event.preventDefault();
            }}
          >
            Obe
          </button>
        </div>
      )}
      {phase === "between" && (
        <>
          <div className="ab-results">{thumbnails(`Vybraté: ${state.selected.length}`, state.selected)}</div>
          <div className="ab-actions">
            <button onClick={() => setLog([...log, "next round"])}>Ďalšie kolo</button>
            <button onClick={() => setFinished(true)}>Stačilo – zvyšok do karantény</button>
            {undoButton}
            {cancelButton}
          </div>
        </>
      )}
      {phase === "summary" && (
        <>
          <div className="ab-results">
            {thumbnails(`Ostáva (${state.selected.length})`, state.selected)}
            {thumbnails(`Do karantény (${state.rest.length})`, state.rest)}
            {!state.rest.length && <p>Žiadna fotka sa nepresunie.</p>}
          </div>
          {error && (
            <p className="ab-error" role="alert">
              {error}
            </p>
          )}
          <div className="ab-actions">
            <button disabled={saving} onClick={() => void confirm()}>
              {saving ? "Ukladám…" : "Potvrdiť"}
            </button>
            {undoButton}
            {cancelButton}
          </div>
        </>
      )}
    </section>
  );
}
