import { Lock } from "lucide-react";
import { Fragment, useEffect, useId } from "react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@flusso/ui/components/dropdown-menu";
import { cn } from "@flusso/ui/cn";
import { useT } from "../i18n";
import type { MenuSection } from "../model/menu";
import type { Target } from "../model/operation";

/// Where the menu opens from, in viewport pixels: a `⋯` button's box, or the pointer of a
/// right-click (no size).
export interface MenuAnchor {
  left: number;
  top: number;
  width: number;
  height: number;
}

/// The matrix row's one menu, opened by a right-click on the row or a `⋯` button alike: its sections
/// (`model/menu.ts`), each headed by its sink's or index's name, a separator between them, the whole
/// named `label`. It opens at `anchor`, closes on Escape, a pick, a press outside or a scroll of the
/// page (it would float away from its row), and hands the focus back to `returnTo` (the `⋯` pressed,
/// or what had it before a right-click) unless something else took it meanwhile. A `⋯` that opened
/// it says so (`aria-expanded`, `aria-controls`) while it is open, and a second press on it closes
/// it. While signed out every operation is shown locked; picking one opens the login.
export function RowMenu({
  sections,
  label,
  anchor,
  returnTo,
  locked,
  onPick,
  onClose,
}: {
  sections: readonly MenuSection[];
  label: string;
  anchor: MenuAnchor;
  returnTo: HTMLElement | null;
  locked: boolean;
  onPick: (target: Target) => void;
  onClose: () => void;
}) {
  const { t } = useT();
  const id = useId();
  const button = returnTo?.getAttribute("aria-haspopup") === "menu" ? returnTo : null;

  // The `⋯` lives in a memoised row, which doesn't re-render for the menu, so its state is set here.
  useEffect(() => {
    if (button === null) return;
    button.setAttribute("aria-expanded", "true");
    button.setAttribute("aria-controls", id);
    return () => {
      button.setAttribute("aria-expanded", "false");
      button.removeAttribute("aria-controls");
    };
  }, [button, id]);

  useEffect(() => {
    // Scroll events are sent at the next frame: one from scrolling the `⋯` into view just before it
    // was pressed must not close the menu it opened.
    let armed = false;
    const frame = requestAnimationFrame(() => {
      armed = true;
    });
    const onScroll = (event: Event) => {
      if (!armed) return;
      if (event.target instanceof Node && document.getElementById(id)?.contains(event.target)) return;
      if (button?.isConnected) button.focus({ preventScroll: true });
      onClose();
    };
    window.addEventListener("scroll", onScroll, { capture: true, passive: true });
    return () => {
      cancelAnimationFrame(frame);
      window.removeEventListener("scroll", onScroll, { capture: true });
    };
  }, [button, id, onClose]);

  const insideReturnTo = (target: EventTarget | null) =>
    returnTo !== null && target instanceof Node && returnTo.contains(target);
  return (
    <DropdownMenu
      open
      modal={false}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DropdownMenuTrigger asChild>
        <span aria-hidden tabIndex={-1} className="pointer-events-none fixed" style={anchor} />
      </DropdownMenuTrigger>
      <DropdownMenuContent
        id={id}
        aria-label={label}
        aria-labelledby={undefined}
        align="start"
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          const taken = document.activeElement !== null && document.activeElement !== document.body;
          if (!taken && returnTo?.isConnected) returnTo.focus({ preventScroll: true });
        }}
        onInteractOutside={(event) => {
          // A press on, or focus moving to, the `⋯` that opened the menu: its click closes it, so
          // the menu mustn't close first and be reopened by that click.
          if (insideReturnTo(event.target)) event.preventDefault();
        }}
      >
        {sections.map((section, i) => (
          <Fragment key={section.kind}>
            {i > 0 && <DropdownMenuSeparator />}
            <DropdownMenuGroup aria-label={section.title}>
              <DropdownMenuLabel className="max-w-64 truncate">{section.title}</DropdownMenuLabel>
              {section.items.map((target) => (
                <DropdownMenuItem
                  key={target.op}
                  className={cn(locked && "text-muted-foreground")}
                  onSelect={() => onPick(target)}
                >
                  {locked && <Lock aria-hidden />}
                  {target.op === "reattach"
                    ? t("op.reattach")
                    : target.sink === null
                      ? t("op.reindexEverySink")
                      : t("op.reindex")}
                  {locked && <span className="sr-only">{t("login.needed")}</span>}
                </DropdownMenuItem>
              ))}
            </DropdownMenuGroup>
          </Fragment>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
