/** The machine page's repair of placements nobody can confirm (#316, #422). */
import type { UnconfirmedPlacement } from "./admin-contracts";

type Repair = UnconfirmedPlacement["repair"];

/** The counts the panel is decided from: the machine's read, as `fleetRecordCountsSchema` parses it. */
export interface RepairCounts {
  uncertainPlacementCount: number;
  runningCiPlacementCount: number;
  runningFixPlacementCount: number;
}

/**
 * Whether the machine page asks the server for placements to repair. An
 * `uncertain` placement is counted, but a `running` one lost with its machine
 * (silent, or from before it was recovered) is not told apart from a healthy
 * one by any count, so any running placement asks. The list says which, if
 * any, are repairable, and a machine with none of them shows no panel.
 */
export function asksForRepairs(counts: RepairCounts): boolean {
  return counts.uncertainPlacementCount > 0 || counts.runningCiPlacementCount + counts.runningFixPlacementCount > 0;
}

export const repairEffect: Record<Repair, string> = {
  reinspect: "The agent confirmed this runner started. Repair marks it running again, so GridOps checks it and removes it when it’s done.",
  release: "The agent never confirmed this runner started. Repair frees its capacity and marks it failed; if it’s still running on the machine, stop it there.",
  release_lost: "This runner was running when its machine went silent or was recovered. Repair frees its capacity and marks it failed; if it’s still running on the machine, stop it there.",
};

/** What the panel says about when the placement last changed. */
export function sinceLabel(repair: Repair): string {
  return repair === "release_lost" ? "Last changed" : "Became unconfirmed";
}

/** What the administrator is asked before repairing `selected`. */
export function repairQuestion(selected: readonly UnconfirmedPlacement[]): string {
  if (selected.length === 1) return `Repair this job? ${repairEffect[selected[0]!.repair]}`;
  const count = (repair: Repair) => selected.filter((item) => item.repair === repair).length;
  const [never, lost, confirmed] = [count("release"), count("release_lost"), count("reinspect")];
  return `Repair ${selected.length} jobs? `
    + (never > 0 ? `${never} never confirmed starting: their capacity is freed and they’re marked failed, so stop any of their runners still on the machine. ` : "")
    + (lost > 0 ? `${lost} were running when their machine went silent or was recovered: their capacity is freed and they’re marked failed, so stop any of their runners still on the machine. ` : "")
    + (confirmed > 0 ? `${confirmed} confirmed running: GridOps checks them and removes them when done.` : "");
}

/** Whether repairing `selected` frees a runner that may still be running, which is what asks for the red button. */
export function repairIsDestructive(selected: readonly UnconfirmedPlacement[]): boolean {
  return selected.some((item) => item.repair !== "reinspect");
}
