import assert from "node:assert/strict";
import { replayAbSelection } from "../src/abSelect.ts";

const next = "next round";
const fromTwo = [{ winner: 2, loser: 1 }];
assert.deepEqual(replayAbSelection([1, 2], null, []).pair, [1, 2]);
assert.equal(replayAbSelection([1, 2], null, fromTwo).phase, "between");
assert.deepEqual(replayAbSelection([1, 2], 1, fromTwo), {
  pair: null,
  round: 1,
  comparison: 1,
  total: 1,
  selected: [2],
  rest: [1],
  phase: "summary",
});
const singleCandidate = replayAbSelection([1, 2], null, [...fromTwo, next]);
assert.equal(singleCandidate.phase, "summary");
assert.equal(singleCandidate.total, 0);
assert.deepEqual(singleCandidate.selected, [2, 1]);

const firstRound = [
  { winner: 1, loser: 2 },
  { winner: 3, loser: 1 },
  { winner: 3, loser: 4 },
];
const secondRound = [...firstRound, next];
assert.deepEqual(replayAbSelection([1, 2, 3, 4], null, secondRound).pair, [1, 4]);
assert.deepEqual(replayAbSelection([1, 2, 3, 4], null, secondRound.slice(0, -1)).selected, [3]);
assert.equal(replayAbSelection([1, 2, 3, 4], null, secondRound.slice(0, -1)).phase, "between");
const undoRoundWinner = replayAbSelection([1, 2, 3, 4], null, secondRound.slice(0, -2));
assert.deepEqual(undoRoundWinner.pair, [3, 4]);
assert.deepEqual(undoRoundWinner.selected, []);

console.log("A/B selection checks passed");
