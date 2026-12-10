import * as React from "react";

import { cn } from "../cn";

function Input({ className, type, ...props }: React.ComponentProps<"input">) {
  return (
    <input
      type={type}
      data-slot="input"
      className={cn(
        "h-8 w-full min-w-0 rounded-md border border-border bg-secondary px-2.5 py-1 text-sm transition-[color,box-shadow] outline-none selection:bg-primary selection:text-primary-foreground placeholder:text-muted-foreground disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50", // colours: state fade
        "focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-focus",
        "aria-invalid:border-destructive aria-invalid:ring-danger-border",
        className,
      )}
      {...props}
    />
  );
}

export { Input };
