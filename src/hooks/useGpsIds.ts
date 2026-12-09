import { useEffect, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import type { GpsPoints } from "../bindings/GpsPoints";

export function useGpsIds(): Set<number> {
  const [ids, setIds] = useState(() => new Set<number>());

  useEffect(() => {
    let active = true;
    const load = () => {
      // The scan signals the first committed change since this snapshot.
      const onChange = new Channel<null>(() => {
        if (active) timer = window.setTimeout(load, 20_000);
      });
      void invoke<GpsPoints>("gps_points", { onChange })
        .then(({ ids: next }) => {
          if (!active) return;
          setIds((current) =>
            current.size === next.length && next.every((id) => current.has(id)) ? current : new Set(next),
          );
        })
        .catch(() => {});
    };
    let timer = window.setTimeout(load, 0);
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, []);

  return ids;
}
