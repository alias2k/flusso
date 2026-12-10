import { cn } from "@flusso/ui/cn";
import type { Level } from "../model/health";

const COLOUR: Record<Level, string> = {
  red: "bg-destructive",
  amber: "bg-warn",
  green: "bg-ok",
  unknown: "bg-muted-foreground",
};

/// A round health light. Decorative: its level is always said in text beside or around it.
export function HealthDot({ level, className }: { level: Level; className?: string }) {
  return <span aria-hidden className={cn("inline-block size-2.5 shrink-0 rounded-full", COLOUR[level], className)} />;
}
