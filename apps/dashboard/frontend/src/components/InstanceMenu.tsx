import { Check, ChevronDown, X } from "lucide-react";
import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
  type Ref,
  type RefObject,
} from "react";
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
import { problemsText, worstOf, type Troubled } from "../model/instances";
import { HealthDot } from "./HealthDot";
import { InstanceLevel } from "./InstanceLevel";

/// The header's two buttons that open the instance menu (the shown instance's name, and the other
/// instances' problems when they have any) and the menu itself, sliding in from the left. It takes
/// the focus on the shown instance's row and hands it back to the button that opened it.
export function InstanceMenu({ monitor, names, selected }: { monitor: Monitor; names: string[]; selected: string }) {
  const { t } = useT();
  const [open, setOpen] = useState(false);
  const [shown, setShown] = useState(selected);
  const buttons = useRef<HTMLDivElement>(null);
  const nameButton = useRef<HTMLButtonElement>(null);
  const opener = useRef<HTMLButtonElement | null>(null);
  const currentRow = useRef<HTMLAnchorElement>(null);
  const keepOpener = (event: MouseEvent<HTMLButtonElement>) => {
    opener.current = event.currentTarget;
  };

  // Back and forward switch the page without a pick, and never under an open menu.
  if (shown !== selected) {
    setShown(selected);
    setOpen(false);
  }

  // A menu opened again while it slides out is still mounted, so its own focus on mounting
  // (`onOpenAutoFocus`) doesn't come.
  useEffect(() => {
    if (open) currentRow.current?.focus();
  }, [open]);

  // The whole drawer is never draggable (`handleOnly`, with no handle): a drag would fight selecting
  // a name and scrolling the list. The page behind doesn't scroll on its body, so nothing of the
  // body is styled.
  //
  // HAZARD: the drawer brings no overlay of its own. The shared one locks the page's scrolling until
  // it unmounts, half a second after the menu closed.
  return (
    <Drawer open={open} onOpenChange={setOpen} direction="left" handleOnly noBodyStyles>
      <div ref={buttons} className="flex min-w-0 items-center gap-1">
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
        <OtherProblems
          monitor={monitor}
          names={names}
          selected={selected}
          nameButton={nameButton}
          onClick={keepOpener}
        />
      </div>
      <div
        aria-hidden
        className={cn(
          "fixed inset-0 z-50 transition-colors duration-500",
          open ? "pointer-events-auto bg-overlay" : "pointer-events-none",
        )}
      />
      <DrawerContent
        overlay={false}
        aria-describedby={undefined}
        className="data-[vaul-drawer-direction=left]:w-80 data-[vaul-drawer-direction=left]:max-w-[86vw] data-[state=closed]:pointer-events-none!"
        onInteractOutside={(event) => {
          // The buttons are out of reach under the open menu. A press on one comes while the menu
          // slides out and opens it again, which dismissing it would undo.
          if (buttons.current?.contains(event.target as Node)) event.preventDefault();
        }}
        onOpenAutoFocus={() => currentRow.current?.focus()}
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          // The menu hands the focus back once it slid out: by then it may be elsewhere on the page.
          if (document.activeElement !== document.body) return;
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
        <nav aria-label={t("menu.title")} className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2 pt-1 pb-4">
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
/// a phone. Nothing while none is known to have any: the focus it held then goes to the name button.
function OtherProblems({
  monitor,
  names,
  selected,
  ...button
}: { monitor: Monitor; names: string[]; selected: string } & Omit<ProblemsButtonProps, "troubled">) {
  const others = useMemo(() => names.filter((name) => name !== selected), [names, selected]);
  const troubled = worstOf(useLevels(monitor, others));
  return troubled && <ProblemsButton troubled={troubled} {...button} />;
}

interface ProblemsButtonProps {
  troubled: Troubled;
  nameButton: RefObject<HTMLButtonElement | null>;
  onClick: (event: MouseEvent<HTMLButtonElement>) => void;
}

function ProblemsButton({ troubled, nameButton, onClick }: ProblemsButtonProps) {
  const { t } = useT();
  const self = useRef<HTMLButtonElement>(null);
  // React runs this cleanup before it takes the button off the page.
  useLayoutEffect(() => {
    const button = self.current;
    const name = nameButton.current;
    return () => {
      if (document.activeElement === button) name?.focus({ preventScroll: true });
    };
  }, [nameButton]);
  const text = t("bar.others", { count: troubled.count });
  return (
    <DrawerTrigger asChild>
      <Button
        ref={self}
        variant="ghost"
        size="sm"
        className="relative px-2 text-xs font-normal text-muted-foreground"
        onClick={onClick}
      >
        <HealthDot level={troubled.level} />
        <span className="sr-only">{t(LEVEL_KEY[troubled.level])}: </span>
        <span className="sr-only md:not-sr-only">{text}</span>
        <span className="sr-only">, {t("menu.open")}</span>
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
      onClick={(event) => {
        const inAnotherTab = event.ctrlKey || event.metaKey || event.shiftKey;
        if (!inAnotherTab) onPick();
      }}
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
