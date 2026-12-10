import { Lock } from "lucide-react";
import { Fragment } from "react";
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
/// (`model/menu.ts`), each headed by its sink's or index's name, a separator between them. It opens
/// at `anchor`, closes on Escape, a pick or a press outside, and hands the focus back to `returnTo`
/// (the `⋯` pressed, or what had it before a right-click) unless something else took it meanwhile.
/// While signed out every operation is shown locked; picking one opens the login.
export function RowMenu({
  sections,
  anchor,
  returnTo,
  locked,
  onPick,
  onClose,
}: {
  sections: readonly MenuSection[];
  anchor: MenuAnchor;
  returnTo: HTMLElement | null;
  locked: boolean;
  onPick: (target: Target) => void;
  onClose: () => void;
}) {
  const { t } = useT();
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
        align="start"
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          const taken = document.activeElement !== null && document.activeElement !== document.body;
          if (!taken && returnTo?.isConnected) returnTo.focus();
        }}
        onPointerDownOutside={(event) => {
          // A press on the `⋯` that opened the menu: its click closes it, so it doesn't reopen.
          if (returnTo && event.target instanceof Node && returnTo.contains(event.target)) event.preventDefault();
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
