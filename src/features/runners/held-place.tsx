/**
 * What the console says of a runner that keeps a place GitHub gives no answer about (#448). It only
 * tells: whether such a runner has a job can't be known here, so nothing stops or removes it.
 */
import type * as React from "react";

import { Badge } from "~/components/ui/badge";

const PLACE_HELD = "No answer from GitHub · place held";

/** The mark on such a runner's row; the pool's page shows it too, as what to look for. */
export function PlaceHeldBadge(props: React.ComponentProps<typeof Badge>) {
  return <Badge variant="warning" {...props}>{PLACE_HELD}</Badge>;
}

/** The mark where a badge has no room: on a phone, under the runner's name. */
export function PlaceHeldText({ className }: { className?: string }) {
  return <span className={className}><span aria-hidden="true" className="mr-1.5 inline-block size-1.5 rounded-full bg-warning align-middle" />{PLACE_HELD}</span>;
}

/** The steps to clear such a runner by hand. docs/per-run-runners.md has the same words; a test compares them. */
export function ClearRunnerSteps() {
  return (
    <ol className="list-decimal space-y-1 pl-5">
      <li>Check that the runner has no job: its output in GridOps, or the repository’s Actions page on GitHub. GridOps can’t tell.</li>
      <li>If the installation is suspended, end the suspension if you want the runner back. Its place counts again at the next answer.</li>
      <li>
        Otherwise use <strong className="font-medium text-foreground">Delete runner</strong> in the runner’s menu. This works while GitHub fails, and GridOps
        tries to remove the registration again later. <strong className="font-medium text-foreground">It also stops a job that is running.</strong>
      </li>
    </ol>
  );
}
