import { Check, ChevronDown, X } from "lucide-react";
import { useMemo, useRef, useState, type MouseEvent, type Ref } from "react";
import { Button } from "@flusso/ui/components/button";
import {
  Drawer,
  DrawerClose,
  DrawerContent,
  DrawerHeader,
  DrawerTitle,
  DrawerTrigger,
} from "@flusso/ui/components/drawer";
import { cn } from "@flusso/ui/cn";
import { useT } from "../i18n";
import { useInstance, useLevels, type Monitor } from "../monitor";
import { hrefOf } from "../route";
import { LEVEL_KEY } from "../model/health";
import { problemsText, worstOf } from "../model/instances";
import { HealthDot } from "./HealthDot";
import { InstanceLevel } from "./InstanceLevel";

/// The header's two buttons that open the instance menu (the shown instance's name, and the other
/// instances' problems when they have any) and the menu itself, sliding in from the left. It takes
/// the focus on the shown instance's row and hands it back to the button that opened it.
export function InstanceMenu({ monitor, names, selected }: { monitor: Monitor; names: string[]; selected: string }) {
  const { t } = useT();
  const [open, setOpen] = useState(false);
  const nameButton = useRef<HTMLButtonElement>(null);
  const opener = useRef<HTMLButtonElement | null>(null);
  const currentRow = useRef<HTMLAnchorElement>(null);
  const keepOpener = (event: MouseEvent<HTMLButtonElement>) => {
    opener.current = event.currentTarget;
  };

  // The whole drawer is never draggable (`handleOnly`, with no handle): a drag would fight selecting
  // a name and scrolling the list. The page behind doesn't scroll on its body, so nothing of the
  // body is styled.
  return (
    <Drawer open={open} onOpenChange={setOpen} direction="left" handleOnly noBodyStyles>
      <nav aria-label={t("menu.title")} className="flex min-w-0 items-center gap-1">
        <DrawerTrigger asChild>
          <Button
            ref={nameButton}
            variant="secondary"
            size="sm"
            className="min-w-0 shrink"
            title={selected}
            onClick={keepOpener}
          >
            <InstanceLevel monitor={monitor} name={selected} />
            <span className="relative truncate">
              {selected}
              <span className="sr-only">, {t("menu.open")}</span>
            </span>
            <ChevronDown aria-hidden />
          </Button>
        </DrawerTrigger>
        <OtherProblems monitor={monitor} names={names} selected={selected} onClick={keepOpener} />
      </nav>
      <DrawerContent
        aria-describedby={undefined}
        className="data-[vaul-drawer-direction=left]:w-80 data-[vaul-drawer-direction=left]:max-w-[86vw]"
        onOpenAutoFocus={() => currentRow.current?.focus()}
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          const back = opener.current?.isConnected ? opener.current : nameButton.current;
          back?.focus({ preventScroll: true });
        }}
      >
        <DrawerHeader className="flex-row items-center justify-between py-3 pr-2">
          <DrawerTitle>{t("menu.title")}</DrawerTitle>
          <DrawerClose asChild>
            <Button variant="ghost" size="icon-sm" aria-label={t("dialog.close")} title={t("dialog.close")}>
              <X />
            </Button>
          </DrawerClose>
        </DrawerHeader>
        <nav aria-label={t("menu.title")} className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2 pb-4">
          <ul className="flex flex-col gap-0.5">
            {names.map((name) => (
              <li key={name}>
                <InstanceRow
                  monitor={monitor}
                  name={name}
                  current={name === selected}
                  ref={name === selected ? currentRow : undefined}
                  onPick={() => setOpen(false)}
                />
              </li>
            ))}
          </ul>
        </nav>
      </DrawerContent>
    </Drawer>
  );
}

/// How many of the other instances have problems, and the worst level among them: the dot alone on
/// a phone. Nothing while none is known to have any.
function OtherProblems({
  monitor,
  names,
  selected,
  onClick,
}: {
  monitor: Monitor;
  names: string[];
  selected: string;
  onClick: (event: MouseEvent<HTMLButtonElement>) => void;
}) {
  const { t } = useT();
  const others = useMemo(() => names.filter((name) => name !== selected), [names, selected]);
  const troubled = worstOf(useLevels(monitor, others));
  if (troubled === null) return null;
  const text = t("bar.others", { count: troubled.count });
  return (
    <DrawerTrigger asChild>
      <Button
        variant="ghost"
        size="sm"
        className="px-2 text-xs font-normal text-muted-foreground"
        title={text}
        onClick={onClick}
      >
        <HealthDot level={troubled.level} />
        <span className="sr-only">{t(LEVEL_KEY[troubled.level])}: </span>
        <span className="sr-only md:not-sr-only">{text}</span>
      </Button>
    </DrawerTrigger>
  );
}

function InstanceRow({
  monitor,
  name,
  current,
  ref,
  onPick,
}: {
  monitor: Monitor;
  name: string;
  current: boolean;
  ref?: Ref<HTMLAnchorElement>;
  onPick: () => void;
}) {
  const { t } = useT();
  const view = useInstance(monitor, name);
  if (!view) return null;
  const { key, vars } = problemsText(view.health);
  return (
    <a
      ref={ref}
      href={hrefOf(name)}
      aria-current={current ? "page" : undefined}
      onClick={onPick}
      className={cn(
        "flex items-start gap-2.5 rounded-md px-2 py-2 outline-none hover:bg-row-hover focus-visible:ring-[3px] focus-visible:ring-focus",
        current && "bg-accent hover:bg-accent",
      )}
    >
      <HealthDot level={view.health.level} className="mt-1.5" />
      <span className="min-w-0 flex-1">
        <span className="block text-sm font-medium break-words">
          {name}
          <span className="sr-only">: </span>
        </span>
        <span className="block text-xs text-muted-foreground">{t(key, vars)}</span>
      </span>
      {current && <Check aria-hidden className="mt-0.5 size-4 shrink-0 text-muted-foreground" />}
    </a>
  );
}
