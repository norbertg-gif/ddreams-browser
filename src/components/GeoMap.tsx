import { useEffect, useEffectEvent, useMemo, useRef, useState } from "react";
import L from "leaflet";
import Supercluster from "supercluster";
import Splitter from "./Splitter";
import type { GpsPoints } from "../bindings/GpsPoints";
import "leaflet/dist/leaflet.css";
import "../styles/geo-map.css";

export type GeoMapCamera = { center: [number, number]; zoom: number };

type Props = {
  points: GpsPoints;
  primaryId: number | null;
  camera?: GeoMapCamera;
  height: number;
  defaultHeight: number;
  onHeightChange: (height: number) => void;
  onCameraChange: (camera: GeoMapCamera) => void;
  onNavigate: (ids: number[]) => void;
  /** Photos currently shown in the grid because a pin was clicked; undefined when the grid shows something else. */
  selectionIds?: number[];
  onClearSelection: () => void;
  /** Esc leaves the map pick only when nothing else (viewer, dialog) owns the key. */
  escapeEnabled: boolean;
};

const MAX_ZOOM = 19;
const MERCATOR_LIMIT = 85.0511287798;

function pin(count: number, selected = false, offset = 0, active = false) {
  return L.divIcon({
    className: selected ? "geo-map-pin geo-map-pin-primary" : active ? "geo-map-pin geo-map-pin-active" : "geo-map-pin",
    html: count > 1 ? `<span>${count}</span>` : "",
    iconSize: [26, 30],
    iconAnchor: [13 - offset, 30],
  });
}

function nearestWorld(lon: number, centerLon: number) {
  return lon + 360 * Math.round((centerLon - lon) / 360);
}

export default function GeoMap({
  points, primaryId, camera, height, defaultHeight, onHeightChange, onCameraChange, onNavigate,
  selectionIds, onClearSelection, escapeEnabled,
}: Props) {
  const selection = useMemo(() => (selectionIds ? new Set(selectionIds) : null), [selectionIds]);
  const clearSelection = useEffectEvent(() => {
    if (selection) onClearSelection();
  });
  useEffect(() => {
    if (!selection || !escapeEnabled) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      const target = event.target as HTMLElement | null;
      if (target?.closest("input, textarea, select, [contenteditable='true'], [role='dialog']")) return;
      if (document.querySelector("[role='dialog'], .modal, .dialog-backdrop")) return;
      event.preventDefault();
      onClearSelection();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [selection, escapeEnabled, onClearSelection]);
  const host = useRef<HTMLDivElement>(null);
  const panel = useRef<HTMLElement>(null);
  const mapRef = useRef<L.Map | null>(null);
  const layers = useRef<{ clusters: L.LayerGroup; primary: L.LayerGroup } | null>(null);
  const schedule = useRef<(() => void) | null>(null);
  const pendingFit = useRef(false);
  const [maxHeight, setMaxHeight] = useState(height);

  const { index, bounds, coordinates } = useMemo(() => {
    const index = new Supercluster<{ id: number }>({ radius: 60, extent: 256, maxZoom: MAX_ZOOM });
    const bounds = L.latLngBounds([]);
    const coordinates = new Map<number, L.LatLngTuple>();
    index.load(points.ids.map((id, i) => {
      const lat = Math.max(-MERCATOR_LIMIT, Math.min(MERCATOR_LIMIT, points.lat[i]));
      const lon = points.lon[i];
      coordinates.set(id, [lat, lon]);
      bounds.extend([lat, lon]);
      return { type: "Feature", properties: { id }, geometry: { type: "Point", coordinates: [lon, lat] } };
    }));
    return { index, bounds, coordinates };
  }, [points]);

  const primary = primaryId === null ? undefined : coordinates.get(primaryId);
  const primaryLat = primary?.[0];
  const primaryLon = primary?.[1];
  const lastPannedSelection = useRef(camera ? primaryId : null);
  const navigate = useEffectEvent(onNavigate);
  const saveCamera = useEffectEvent((map: L.Map) => {
    const { lat, lng } = map.getCenter().wrap();
    onCameraChange({ center: [lat, lng], zoom: map.getZoom() });
  });
  const initializeView = useEffectEvent((map: L.Map) => {
    pendingFit.current = !camera && !bounds.isValid();
    if (camera) map.setView(camera.center, camera.zoom);
    else if (bounds.isValid()) {
      map.fitBounds(bounds, { padding: [24, 24], maxZoom: 15 });
      saveCamera(map);
    } else map.setView([48.7, 19.5], 7);
  });
  const drawPins = useEffectEvent((map: L.Map) => {
    const groups = layers.current;
    if (!groups) return;
    const center = map.getCenter();
    const visible = map.getBounds();
    const selectedPosition: L.LatLngTuple | undefined = primaryLat !== undefined && primaryLon !== undefined
      ? [primaryLat, nearestWorld(primaryLon, center.lng)]
      : undefined;
    const selectedPixel = selectedPosition && map.latLngToLayerPoint(selectedPosition);
    let selectedOffset = 0;
    groups.clusters.clearLayers();
    for (const feature of index.getClusters([
      visible.getWest(), visible.getSouth() - 0.000001, visible.getEast(), visible.getNorth() + 0.000001,
    ], map.getZoom())) {
      const [lon, lat] = feature.geometry.coordinates;
      const group = feature.properties;
      const clustered = "cluster" in group;
      if (!clustered && group.id === primaryId) continue;
      const count = clustered ? group.point_count : 1;
      // The clicked pin stays highlighted while its photos are in the grid (cheap check: same size, first photo in it).
      const active = !!selection && count === selection.size && selection.has(
        clustered ? index.getLeaves(group.cluster_id, 1)[0]?.properties.id ?? -1 : group.id,
      );
      const position: L.LatLngTuple = [lat, nearestWorld(lon, center.lng)];
      if (!selectedOffset && selectedPixel && map.latLngToLayerPoint(position).distanceTo(selectedPixel) < 24) {
        selectedOffset = map.layerPointToContainerPoint(selectedPixel).x < map.getSize().x / 2 ? 30 : -30;
      }
      L.marker(position, {
        icon: pin(count, false, 0, active),
        title: count > 1 ? `Fotky: ${count}` : "Fotka",
      }).on("click", () => navigate(clustered
        ? index.getLeaves(group.cluster_id, Infinity).map((leaf) => leaf.properties.id)
        : [group.id],
      )).addTo(groups.clusters);
    }

    groups.primary.clearLayers();
    if (primaryId !== null && selectedPosition) {
      const id = primaryId;
      L.marker(selectedPosition, {
        icon: pin(1, true, selectedOffset), title: "Vybraná fotka", zIndexOffset: 100_000,
      }).on("click", () => navigate([id])).addTo(groups.primary);
    }
  });

  useEffect(() => {
    const container = host.current!;
    const column = panel.current!.parentElement!;
    const map = L.map(container, { maxZoom: MAX_ZOOM, trackResize: false });
    mapRef.current = map;
    initializeView(map);
    map.attributionControl.setPrefix(false);
    L.tileLayer("https://tile.openstreetmap.org/{z}/{x}/{y}.png", {
      maxZoom: MAX_ZOOM,
      attribution: '&copy; <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a>',
    }).addTo(map);
    layers.current = { clusters: L.layerGroup().addTo(map), primary: L.layerGroup().addTo(map) };

    let frame = 0;
    schedule.current = () => {
      if (frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        drawPins(map);
      });
    };
    let resizing = false;
    map.on("moveend", () => {
      if (!resizing) {
        pendingFit.current = false;
        saveCamera(map);
      }
      schedule.current?.();
    });
    map.on("zoomend", () => schedule.current?.());
    // Markers do not bubble their clicks, so this fires only for the empty map.
    map.on("click", () => clearSelection());

    const resize = new ResizeObserver(() => {
      setMaxHeight(Math.floor(column.clientHeight * 0.7));
      resizing = true;
      map.invalidateSize();
      resizing = false;
    });
    resize.observe(container);
    resize.observe(column);
    return () => {
      resize.disconnect();
      cancelAnimationFrame(frame);
      schedule.current = null;
      layers.current = null;
      mapRef.current = null;
      map.remove();
    };
  }, []);

  useEffect(() => {
    const map = mapRef.current;
    if (map && pendingFit.current && bounds.isValid()) {
      pendingFit.current = false;
      map.fitBounds(bounds, { padding: [24, 24], maxZoom: 15, animate: false });
    }
    schedule.current?.();
  }, [index, bounds, primaryId, primaryLat, primaryLon, selection]);

  useEffect(() => {
    const map = mapRef.current;
    if (primaryId === lastPannedSelection.current) return;
    if (primaryId === null) lastPannedSelection.current = null;
    if (!map || primaryLat === undefined || primaryLon === undefined) return;
    lastPannedSelection.current = primaryId;
    const position: L.LatLngTuple = [primaryLat, nearestWorld(primaryLon, map.getCenter().lng)];
    if (!map.getBounds().contains(position)) map.panTo(position);
  }, [primaryId, primaryLat, primaryLon]);

  return (
    <>
      <section ref={panel} className="geo-map-panel" aria-label="Mapa" style={{ height }}>
        <div ref={host} className="geo-map-canvas" />
        {!points.ids.length && (
          <div className="geo-map-empty">Žiadna fotka s GPS polohou (index sa môže ešte dopĺňať)</div>
        )}
        {selection && (
          <button
            type="button"
            className="geo-map-clear"
            title="Späť tam, kde si klikol na špendlík (Esc alebo klik na prázdne miesto mapy)"
            onClick={onClearSelection}
          >
            × Zrušiť výber z mapy
          </button>
        )}
      </section>
      <Splitter
        direction="y"
        title="Výška mapy"
        value={() => panel.current?.clientHeight ?? height}
        min={Math.min(120, maxHeight)}
        max={maxHeight}
        onChange={onHeightChange}
        onReset={() => onHeightChange(defaultHeight)}
      />
    </>
  );
}
