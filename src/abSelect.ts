export const MAX_AB_PHOTOS = 500;

type AbWin = { winner: number; loser: number };
export type AbChoice = AbWin & { tie?: true };
export type AbEntry = AbWin | { tie: readonly [number, number] } | "next round";
export type AbState = {
  pair: readonly [number, number] | null;
  tiedCount: number;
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
  const beatenBy = new Map<number, readonly number[]>();
  let cursor = 0;
  let round = 1;
  let total = 0;

  while (remaining.size) {
    const candidates = [...remaining].filter((id) => {
      return !beatenBy.get(id)?.some((winner) => remaining.has(winner));
    });
    total = candidates.length - 1;
    let group = [candidates[0]];
    for (let i = 1; i < candidates.length; i++) {
      const champion = group[0];
      const challenger = candidates[i];
      const entry = log[cursor];
      if (!entry || entry === "next round") {
        return {
          pair: [champion, challenger],
          tiedCount: group.length - 1,
          round,
          comparison: i,
          total,
          selected,
          rest: [...remaining],
          phase: "compare",
        };
      }
      const [first, second] = "tie" in entry ? entry.tie : [entry.winner, entry.loser];
      if (!((first === champion && second === challenger) || (first === challenger && second === champion))) {
        throw new Error("Rozhodnutie nepatrí k aktuálnej dvojici.");
      }
      if ("tie" in entry) {
        group.push(challenger);
      } else if (entry.winner === champion) {
        // Earlier defeats by the champion also belong to its group as it grows this round.
        beatenBy.set(challenger, group);
      } else {
        const winner = [challenger];
        for (const id of group) beatenBy.set(id, winner);
        group = winner;
      }
      cursor++;
    }

    selected.push(...group);
    for (const id of group) remaining.delete(id);
    if ((target !== null && selected.length >= target) || !remaining.size) break;
    if (log[cursor] !== "next round") {
      return {
        pair: null,
        tiedCount: 0,
        round,
        comparison: total,
        total,
        selected,
        rest: [...remaining],
        phase: "between",
      };
    }
    cursor++;
    round++;
  }
  return {
    pair: null,
    tiedCount: 0,
    round,
    comparison: total,
    total,
    selected,
    rest: [...remaining],
    phase: "summary",
  };
}
