/**
 * "Start accepting runners now" (#397): lifts a machine's start gate early, once an operator has
 * fixed why its starts failed. One component for the machine page and the machine list. It shows
 * only on a full machine read while the gate is set (the rule every machine action uses), asks
 * first with the failure count and when the gate would otherwise lift, and reports the outcome in
 * one toast.
 */
import { LoaderCircle } from "lucide-react";

import { confirmAction } from "~/components/confirm-dialog";
import { Button, type ButtonSize, type ButtonVariant } from "~/components/ui/button";
import { formatDateTime } from "~/lib/utils";
import { liftStartGate } from "./admin-api";
import { startGateLiftConfirmation, startGateLiftLabel, startGateLiftNotice } from "./placement-failures";
import type { HostReadV1 } from "./query-contracts";
import { useFleetAction } from "./use-fleet-action";

export function StartGateLift({ host, size = "sm", variant = "default", className }: {
  host: HostReadV1; size?: ButtonSize; variant?: ButtonVariant; className?: string;
}) {
  const { pending, run } = useFleetAction();
  if (host.projection !== "host" || !host.startGate) return null;
  const gate = host.startGate;

  async function lift() {
    if (!(await confirmAction(startGateLiftConfirmation(host.name, gate, formatDateTime), { confirmLabel: "Start accepting" }))) return;
    await run("start-gate-lift", () => liftStartGate(host.id), (result) => startGateLiftNotice(host.name, result.status));
  }

  return (
    <Button className={className} data-testid="start-gate-lift" disabled={pending !== null} onClick={() => void lift()} size={size} variant={variant}>
      {pending !== null ? <><LoaderCircle className="animate-spin" />Starting…</> : startGateLiftLabel}
    </Button>
  );
}
