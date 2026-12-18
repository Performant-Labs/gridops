import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { toast } from "sonner";

import { fleetErrorMessage } from "./fleet-ui";

/** What a finished action says: a success, or a neutral notice when it found nothing to change. */
export type FleetActionNotice = { message: string; tone: "success" | "info" };

/**
 * Runs one fleet mutation at a time, reports it, and refreshes every fleet view.
 * `success` is the success toast's text, or, for an action whose answer says
 * what it did, a function of that answer giving the toast's text and tone.
 * Either way a click shows exactly one toast.
 */
export function useFleetAction() {
  const queryClient = useQueryClient();
  const [pending, setPending] = useState<string | null>(null);
  async function run<T>(id: string, action: () => Promise<T>, success: string | ((result: T) => FleetActionNotice)) {
    setPending(id);
    try {
      const result = await action();
      const notice: FleetActionNotice = typeof success === "string" ? { message: success, tone: "success" } : success(result);
      if (notice.tone === "info") toast.info(notice.message);
      else toast.success(notice.message);
    } catch (error) {
      toast.error(fleetErrorMessage(error, "Action failed."));
    } finally {
      setPending(null);
      await queryClient.invalidateQueries({ queryKey: ["fleet"] });
    }
  }
  return { pending, run };
}
