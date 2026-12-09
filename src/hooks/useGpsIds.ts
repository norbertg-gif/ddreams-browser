import { useEffect, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import type { GpsPoints } from "../bindings/GpsPoints";

const EMPTY_POINTS: GpsPoints = { ids: [], lat: [], lon: [] };

export function useGpsIds() {
  const [gps, setGps] = useState(() => ({ ids: new Set<number>(), points: EMPTY_POINTS }));
  useEffect(() => {
    let active = true;
    const load = () => {
      // The scan signals the first committed change since this snapshot.
      const onChange = new Channel<null>(() => {
        if (active) timer = window.setTimeout(load, 20_000);
      });
      void invoke<GpsPoints>("gps_points", { onChange })
        .then((points) => {
          if (!active) return;
          setGps((current) => {
            const sameIds = current.ids.size === points.ids.length && points.ids.every((id) => current.ids.has(id));
            const previous = current.points;
            if (sameIds && points.ids.every((id, i) =>
              id === previous.ids[i] && points.lat[i] === previous.lat[i] && points.lon[i] === previous.lon[i],
            )) return current;
            return { ids: sameIds ? current.ids : new Set(points.ids), points };
          });
        })
        .catch(() => {});
    };
    let timer = window.setTimeout(load, 0);
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, []);

  return gps;
}
