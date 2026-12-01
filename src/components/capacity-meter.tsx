import { cn } from "~/lib/utils";

/**
 * Busy runners over online runners over target, drawn as one thin bar. `spelled` writes the counts
 * out on a phone, where the title (a hover) can't be read; wider screens keep "online/target".
 */
export function CapacityMeter({ busy, online, desired, className, spelled = false }: { busy: number; online: number; desired: number; className?: string; spelled?: boolean }) {
  const total = Math.max(desired, online, 1);
  const detail = `${busy} busy · ${online} online · ${desired} target`;
  return (
    <span className={cn("hidden w-32 shrink-0 items-center gap-2 md:flex", className)} title={detail}>
      <span className="relative h-1.5 flex-1 overflow-hidden rounded-full bg-selected">
        <span className="absolute inset-y-0 left-0 rounded-full bg-success/45" style={{ width: `${(online / total) * 100}%` }} />
        <span className="absolute inset-y-0 left-0 rounded-full bg-info" style={{ width: `${(busy / total) * 100}%` }} />
      </span>
      {spelled ? <span className="tabular shrink-0 text-xs text-muted-foreground sm:hidden">{detail}</span> : null}
      <span className={cn("tabular w-9 text-right text-xs text-muted-foreground", spelled && "hidden sm:inline")}>{online}/{desired}</span>
    </span>
  );
}
