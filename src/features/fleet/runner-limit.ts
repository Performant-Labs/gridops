import type { PoolCapacity } from "./admin-contracts";

/** The pool's maximum in a sentence: who sets it, and the places its active machines have for it (#461). */
export function runnerLimitText({ automatic, machines, maxCount }: PoolCapacity): string {
  const places = machines.length > 0
    ? `Places: ${machines.map((machine) => `${machine.name} ${machine.places}`).join(", ")}.`
    : "No active machine has places for it.";
  return `At most ${maxCount} ${maxCount === 1 ? "runner" : "runners"}, ${automatic ? "set by its machines" : "a fixed limit"}. ${places}`;
}
