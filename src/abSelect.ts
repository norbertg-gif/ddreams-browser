export const MAX_AB_PHOTOS = 500;

export type AbChoice = { winner: number; loser: number };
export type AbEntry = AbChoice | "next round";
export type AbState = {
  pair: readonly [number, number] | null;
  round: number;
  comparison: number;
  total: number;
  selected: number[];
  rest: number[];
  phase: "compare" | "between" | "summary";
};

export function replayAbSelection(ids: readonly number[], target: number | null, log: readonly AbEntry[]): AbState {
  const selected: number[] = [];
  const remaining = new Set(ids);
  const beatenBy = new Map<number, number>();
  let cursor = 0;
  let round = 1;
  let total = 0;

  while (remaining.size) {
    const candidates = [...remaining].filter((id) => {
      const winner = beatenBy.get(id);
      return winner === undefined || !remaining.has(winner);
    });
    total = candidates.length - 1;
    let champion = candidates[0];
    for (let i = 1; i < candidates.length; i++) {
      const challenger = candidates[i];
      const entry = log[cursor];
      if (!entry || entry === "next round") {
        return {
          pair: [champion, challenger],
          round,
          comparison: i,
          total,
          selected,
          rest: [...remaining],
          phase: "compare",
        };
      }
      const { winner, loser } = entry;
      if (!((winner === champion && loser === challenger) || (winner === challenger && loser === champion))) {
        throw new Error("Rozhodnutie nepatrí k aktuálnej dvojici.");
      }
      beatenBy.set(loser, winner);
      champion = winner;
      cursor++;
    }

    selected.push(champion);
    remaining.delete(champion);
    if (selected.length === target || !remaining.size) break;
    if (log[cursor] !== "next round") {
      return { pair: null, round, comparison: total, total, selected, rest: [...remaining], phase: "between" };
    }
    cursor++;
    round++;
  }
  return { pair: null, round, comparison: total, total, selected, rest: [...remaining], phase: "summary" };
}
