import type { ReactNode } from "react";
import { cn } from "@flusso/ui/cn";

/// One labelled figure, as the header strip and the sink cards show them: a caps label over its
/// value.
export function Figure({ label, className, children }: { label: string; className?: string; children: ReactNode }) {
  return (
    <div className={cn("min-w-0", className)}>
      <dt className="text-2xs tracking-caps text-muted-foreground uppercase">{label}</dt>
      <dd className="truncate text-sm">{children}</dd>
    </div>
  );
}
