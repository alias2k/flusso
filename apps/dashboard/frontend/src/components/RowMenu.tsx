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
import type { MenuAnchor, MenuSection } from "../model/menu";
import type { Target } from "../model/operation";

/// How long after the reader's input a scroll counts as theirs.
const USER_SCROLL_MS = 1000;

/// The matrix row's one menu, opened by a right-click on the row or a `⋯` button alike: its sections
/// (`model/menu.ts`), each headed by its sink's or index's name, a separator between them, the whole
/// named `label`. It opens at `anchor`, closes on Escape, a pick, a press outside or the reader
/// scrolling the page (it would float away from its row), and hands the focus back to `returnTo` (the `⋯` pressed,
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
  onShift,
}: {
  sections: readonly MenuSection[];
  label: string;
  anchor: MenuAnchor;
  returnTo: HTMLElement | null;
  locked: boolean;
  onPick: (target: Target) => void;
  onClose: () => void;
  /// The page scrolled on its own, or the window was resized: the menu's anchor may have moved.
  onShift: () => void;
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
    // A scroll the reader makes follows their input; one the page makes (scroll anchoring as a
    // problem appears above) doesn't, and only moves the `⋯`, which the menu then follows.
    let input = -Infinity;
    const inMenu = (target: EventTarget | null) =>
      target instanceof Node && document.getElementById(id)?.contains(target) === true;
    const onInput = (event: Event) => {
      if (!inMenu(event.target)) input = performance.now();
    };
    const onScroll = (event: Event) => {
      if (!armed || inMenu(event.target)) return;
      if (performance.now() - input > USER_SCROLL_MS) {
        onShift();
        return;
      }
      if (button?.isConnected) button.focus({ preventScroll: true });
      onClose();
    };
    const inputs = ["wheel", "touchmove", "keydown", "pointerdown"] as const;
    for (const kind of inputs) window.addEventListener(kind, onInput, { capture: true, passive: true });
    window.addEventListener("scroll", onScroll, { capture: true, passive: true });
    window.addEventListener("resize", onShift);
    return () => {
      window.removeEventListener("resize", onShift);
      cancelAnimationFrame(frame);
      for (const kind of inputs) window.removeEventListener(kind, onInput, { capture: true });
      window.removeEventListener("scroll", onScroll, { capture: true });
    };
  }, [button, id, onClose, onShift]);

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
