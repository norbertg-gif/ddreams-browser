import assert from "node:assert/strict";
import { replayAbSelection } from "../src/abSelect.ts";

const next = "next round";
const fromTwo = [{ winner: 2, loser: 1 }];
assert.deepEqual(replayAbSelection([1, 2], null, []).pair, [1, 2]);
assert.equal(replayAbSelection([1, 2], null, fromTwo).phase, "between");
assert.deepEqual(replayAbSelection([1, 2], 1, fromTwo), {
  pair: null,
  tiedCount: 0,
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

const tie = { tie: [1, 2] };
const tied = replayAbSelection([1, 2, 3], 2, [tie]);
assert.deepEqual(tied.pair, [1, 3]);
assert.equal(tied.tiedCount, 1);
const groupWin = replayAbSelection([1, 2, 3], 2, [tie, { winner: 1, loser: 3 }]);
assert.equal(groupWin.phase, "summary");
assert.deepEqual(groupWin.selected, [1, 2]);
assert.deepEqual(groupWin.rest, [3]);

const groupLoss = [tie, { winner: 3, loser: 1 }];
const newChampion = replayAbSelection([1, 2, 3, 4], null, groupLoss);
assert.deepEqual(newChampion.pair, [3, 4]);
assert.equal(newChampion.tiedCount, 0);
const laterRound = replayAbSelection([1, 2, 3, 4], null, [...groupLoss, { winner: 4, loser: 3 }, next]);
assert.equal(laterRound.phase, "between");
assert.deepEqual(laterRound.selected, [4, 3]); // Both group members wait for 3 to leave.
assert.deepEqual(laterRound.rest, [1, 2]);

const multiRound = [tie, { winner: 1, loser: 3 }, { winner: 4, loser: 1 }, next];
assert.deepEqual(replayAbSelection([1, 2, 3, 4], null, multiRound).pair, [1, 2]);
const oneMemberLeft = [...multiRound, { winner: 1, loser: 2 }, next];
const waiting = replayAbSelection([1, 2, 3, 4], null, oneMemberLeft);
assert.equal(waiting.phase, "between");
assert.deepEqual(waiting.selected, [4, 1, 2]); // 3 waits for 2 even after representative 1 leaves.
assert.deepEqual(waiting.rest, [3]);
assert.deepEqual(replayAbSelection([1, 2, 3, 4], null, [...oneMemberLeft, next]).selected, [4, 1, 2, 3]);

const log = [tie, { tie: [1, 3] }];
const overshoot = replayAbSelection([1, 2, 3, 4], 1, [...log, { winner: 1, loser: 4 }]);
assert.equal(overshoot.phase, "summary");
assert.deepEqual(overshoot.selected, [1, 2, 3]);
assert.deepEqual(overshoot.rest, [4]);
assert.equal(replayAbSelection([1, 2, 3], 1, log).phase, "summary");
const undoneFromSummary = replayAbSelection([1, 2, 3], 1, log.slice(0, -1));
assert.deepEqual(undoneFromSummary.pair, [1, 3]);
assert.equal(undoneFromSummary.tiedCount, 1);
assert.deepEqual(undoneFromSummary.selected, []);
const undone = replayAbSelection([1, 2, 3], 1, [tie].slice(0, -1));
assert.deepEqual(undone.pair, [1, 2]);
assert.equal(undone.tiedCount, 0);
assert.throws(() => replayAbSelection([1, 2, 3], null, [tie, { tie: [2, 3] }]), /aktuálnej dvojici/);

console.log("A/B selection checks passed");
