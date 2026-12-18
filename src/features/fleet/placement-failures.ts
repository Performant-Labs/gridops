/** Words for why placements failed, as the API records them. */
import type { PlacementFailureGroup, StartGate } from "./query-contracts";
import type { StartGateLiftResult } from "./admin-contracts";

type Reason = PlacementFailureGroup["reason"];

const labels: Record<Reason, string> = {
  agent_reported: "Agent reported a failure",
  agent_outcome_unknown: "Agent could not say what happened",
  prepare_deadline_expired: "Prepare timed out",
  start_deadline_expired: "Start timed out",
  agent_session_lost: "Agent session dropped",
  host_epoch_changed: "Machine re-enrolled or recovered",
  runner_removed_before_start: "Runner removed before it started",
  operator_released: "Released by an administrator",
  registration_timed_out: "Registration timed out",
  unknown: "Cause not recorded",
};

export const failureReasonLabel = (reason: Reason) => labels[reason];

/** One line for a group: the reason, then the newest message, or how many when there is none. */
export function failureSummary(group: Pick<PlacementFailureGroup, "reason" | "message" | "count">): string {
  const label = failureReasonLabel(group.reason);
  if (group.message) return `${label}: ${group.message}`;
  return group.count > 1 ? `${label} (${group.count} times)` : label;
}

/** `null` when nothing failed, so the caller shows nothing at all. */
export const failuresLastHourLabel = (count: number): string | null => (count > 0 ? `${count} failed in the last hour` : null);

/**
 * When a machine left out of new placements is reconsidered. `null` when it
 * takes new runners. `formatTime` renders the moment in the reader's time.
 */
export const startGateLabel = (gate: StartGate | null, formatTime: (iso: string) => string): string | null =>
  gate ? `${gate.message} Reconsidered at ${formatTime(gate.until)}, or sooner if a start on it succeeds or an operator starts it accepting runners.` : null;

/** The label of the button that lifts a machine's start gate (#397). */
export const startGateLiftLabel = "Start accepting runners now";

/**
 * The confirmation before a lift, for `confirmAction`: the question (the only "?", since the
 * dialog takes everything up to the first one as its title), then the failures and when the gate
 * would otherwise lift.
 */
export const startGateLiftConfirmation = (name: string, gate: StartGate, formatTime: (iso: string) => string): string =>
  `${startGateLiftLabel}? ${name} has ${gate.failures} start failures in the last ${gate.windowMinutes} minutes, so GridOps stopped giving it new runners. `
  + `It would otherwise be reconsidered at ${formatTime(gate.until)}. Start accepting runners now only if you have fixed the cause. `
  + "If starts keep failing, 3 new failures set it aside again. Runners already on it are not affected.";

/** The one toast after a lift: a success, or a neutral notice when the machine had no gate any more. */
export const startGateLiftNotice = (name: string, status: StartGateLiftResult["status"]) =>
  status === "lifted"
    ? { message: `${name} is accepting new runners again.`, tone: "success" as const }
    : { message: `${name} was already accepting new runners. Nothing changed.`, tone: "info" as const };
