import type { PoolCapacity } from "./admin-contracts";

const causes: Record<string, string> = {
  limit_too_low: "the pool’s maximum is too low",
  slow_refill: "refilling takes too long",
  provisioning_paused: "new runners are paused in Settings",
  not_active: "the machine is paused, draining or in maintenance",
  no_heartbeat: "the machine sends no heartbeat",
  unconfirmed_runner: "a runner on the machine couldn’t be confirmed",
  failed_starts: "too many runner starts failed on the machine",
  not_ready: "the machine or its runtime isn’t ready",
};

/** The machines with places that stand empty while the pool's jobs wait; null when there are none (#461). */
export function emptyPlacesNotice(empty: PoolCapacity["emptyPlaces"], time: (at: number) => string): { title: string; lines: string[]; tone: "info" | "warning" } | null {
  if (!empty || empty.machines.length === 0) return null;
  const places = empty.machines.reduce((sum, machine) => sum + machine.places, 0);
  return {
    // Someone took these machines out or paused the starts.
    tone: empty.machines.every((machine) => machine.cause === "not_active" || machine.cause === "provisioning_paused") ? "info" : "warning",
    title: `${places} ${places === 1 ? "place is" : "places are"} empty while ${empty.waitingJobs} ${empty.waitingJobs === 1 ? "job waits" : "jobs wait"}`,
    lines: empty.machines.map((machine) => `${machine.name}: ${machine.places} empty since ${time(machine.since)}, ${causes[machine.cause] ?? "for a reason this page doesn’t know"}.`),
  };
}

/** The pool's maximum in a sentence: who sets it, and the places its active machines have for it (#461). */
export function runnerLimitText({ automatic, machines, maxCount, runnersWithoutPlace }: PoolCapacity): string {
  const places = machines.length > 0
    ? `Places: ${machines.map((machine) => `${machine.name} ${machine.places}`).join(", ")}.`
    : "No active machine has places for it.";
  const beyond = runnersWithoutPlace > 0
    ? ` ${automatic ? "The maximum includes" : "The pool has"} ${runnersWithoutPlace} ${runnersWithoutPlace === 1 ? "runner" : "runners"} beyond these places, such as on a machine that is draining.`
    : "";
  return `At most ${maxCount} ${maxCount === 1 ? "runner" : "runners"}, ${automatic ? "set by its machines" : "a fixed limit"}. ${places}${beyond}`;
}
