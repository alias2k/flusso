import {
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
  type FocusEvent,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { CheckIcon, ChevronDownIcon, ChevronRight, Link2, Plus, X } from "lucide-react";
import { api, type ColumnShape, type ValueCheck, type ValueSlot } from "../api";
import { useT, type Translate } from "../i18n";
import { exactIntegers, hasRoundedInteger } from "../model/exact";
import { settlePendingValue, trackPendingValue } from "../model/pending";
import { type Generic, genericText } from "../model/generic";
import { LABEL, NO_PW_MANAGER } from "../styles";
import { typeClass } from "../theme";
import { sqlName } from "../model/names";
import { useSqlNameRefusal } from "./nameRefusal";
import { ValueTargetContext } from "./valueTarget";
import { Button } from "@flusso/ui/components/button";
import { Input } from "@flusso/ui/components/input";
import { Checkbox } from "@flusso/ui/components/checkbox";
import { Command, CommandEmpty, CommandInput, CommandItem, CommandList } from "@flusso/ui/components/command";
import { Label } from "@flusso/ui/components/label";
import { Popover, PopoverContent, PopoverTrigger } from "@flusso/ui/components/popover";
import {
  Select as SelectRoot,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@flusso/ui/components/select";
import { cn } from "@flusso/ui/cn";

/// A panel title (the top heading of a settings panel). Renders an `<h2>`.
export function PanelTitle({ children, className }: { children: ReactNode; className?: string }) {
  return <h2 className={cn("mb-3 text-lg", className)}>{children}</h2>;
}

/// A muted section sub-heading inside a panel. Renders an `<h3>`; pass
/// `className` to tweak spacing/layout (e.g. `mt-0` when it leads a block, or
/// flex utilities when it carries an inline action).
export function SectionTitle({ children, className }: { children: ReactNode; className?: string }) {
  return <h3 className={cn("mt-4 mb-2 text-sm text-muted-foreground", className)}>{children}</h3>;
}

// A div, not a <label>: it wraps Radix controls (Select is a button) where a
// wrapping label's click-to-focus would fight the control's own behaviour.
export function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="field mb-2 flex flex-col gap-1">
      <span className={cn("field-label", LABEL)}>{label}</span>
      {children}
    </div>
  );
}

/// The brand "flow dot": a conic emerald→cyan gradient with a soft glow, used
/// wherever the UI points at the global search (topbar pill, palette input).
export function GlowDot({ className }: { className?: string }) {
  return (
    <span
      className={cn("inline-block size-2.5 shrink-0 rounded-full", className)}
      style={{
        background: "conic-gradient(from 90deg, var(--accent), var(--accent-2), var(--accent))",
        boxShadow: "0 0 0 0.1875rem var(--accent-surface)",
      }}
    />
  );
}

// (the IDENTITY/SOURCE/MAPPING Section bands were replaced by the Source/
// Document Block pair below.)

/// A titled block in the inspector. `src` (warm) states where a value comes
/// from; `doc` (accent) holds what you author. The pair, with a [`Bridge`]
/// between, is the "source ⟷ document" reading the panel is built around.
export function Block({ variant, title, children }: { variant: "src" | "doc"; title: string; children: ReactNode }) {
  const src = variant === "src";
  return (
    <div
      className={cn(
        "blk mt-1 rounded-lg border border-l-2 border-border p-3 first:mt-0",
        src ? "src border-l-string" : "doc bg-card border-l-primary",
      )}
    >
      <div
        className={cn(
          "blk-h mb-2 text-3xs font-bold uppercase tracking-caps-wide",
          src ? "text-string" : "text-primary",
        )}
      >
        {src ? "◧ " : "◨ "}
        {title}
      </div>
      {children}
    </div>
  );
}

/// The rule a source imposes on a choice, shown between a [`Block`] pair —
/// e.g. "NOT NULL → required, locked". A cyan connector, cause above, effect
/// below.
/// The shared "+ add a row" button (ghost, Plus icon), for every add-another action.
export function AddButton({ label, disabled, onClick }: { label: string; disabled?: boolean; onClick: () => void }) {
  return (
    <Button variant="ghost" size="sm" className="text-primary" disabled={disabled} onClick={onClick}>
      <Plus />
      {label}
    </Button>
  );
}

/// The paired "remove this row" icon button (muted, destructive on hover). For a
/// whole node's primary delete, use the inspector header action instead.
export function RemoveButton({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <Button
      variant="ghost"
      size="icon-sm"
      className="shrink-0 text-muted-foreground hover:bg-danger-surface hover:text-destructive"
      aria-label={label}
      onClick={onClick}
    >
      <X />
    </Button>
  );
}

export function Bridge({ children }: { children: ReactNode }) {
  return (
    <div className="bridge my-0.5 flex items-start gap-2 px-2.5 py-1.5 text-2xs leading-snug text-muted-foreground">
      <span className="shrink-0 font-bold text-accent2">↓</span>
      <span>{children}</span>
    </div>
  );
}

/// A collapsible "expert" drawer (advanced mapping knobs, filters): quieter
/// than the source/document blocks — slate, monospace-leaning, closed by
/// default — so secondary tuning never competes with the primary choices.
export function Drawer({
  title,
  count,
  defaultOpen,
  children,
}: {
  title: string;
  count?: number;
  defaultOpen?: boolean;
  children: ReactNode;
}) {
  return (
    <details
      className="expert-drawer group mt-2.5 w-full overflow-hidden rounded-lg border border-border"
      open={defaultOpen}
    >
      <summary className="drawer-h flex cursor-pointer list-none items-center gap-2 bg-secondary px-3 py-2 [&::-webkit-details-marker]:hidden">
        <ChevronRight className="size-3 text-slate transition-transform group-open:rotate-90" aria-hidden="true" />
        <span className="text-2xs font-bold uppercase tracking-caps-wide text-slate">{title}</span>
        {count !== undefined && <span className="count ml-auto font-mono text-2xs text-muted-foreground">{count}</span>}
      </summary>
      <div className="border-t border-border bg-panel-soft p-3">{children}</div>
    </details>
  );
}

/// The one text-input primitive — every text field in the designer goes through
/// it, so styling/behaviour stay consistent (and no raw `<input>` can drift off
/// the theme). `list` adds a datalist; `onKeyDown` covers Enter-to-submit boxes;
/// `className` lets a caller size it (e.g. a compact filter).
export function Text({
  value,
  onChange,
  placeholder,
  list,
  invalid,
  className,
  onKeyDown,
  onBlur,
}: {
  value: string;
  onChange: (v: string) => void;
  placeholder?: string;
  list?: string[];
  invalid?: boolean;
  className?: string;
  onKeyDown?: (e: KeyboardEvent<HTMLInputElement>) => void;
  onBlur?: (e: FocusEvent<HTMLInputElement>) => void;
}) {
  // A *stable* id (not the per-render counter) — otherwise every keystroke
  // re-renders with a new id, orphaning the open datalist so picks do nothing.
  const generatedId = useId();
  const id = list ? generatedId : undefined;
  return (
    <>
      <Input
        type="text"
        className={cn(invalid && "invalid", className)}
        aria-invalid={invalid ? true : undefined}
        value={value}
        placeholder={placeholder}
        list={id}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={onKeyDown}
        onBlur={onBlur}
        {...NO_PW_MANAGER}
      />
      {list && (
        <datalist id={id}>
          {list.map((o) => (
            <option key={o} value={o} />
          ))}
        </datalist>
      )}
    </>
  );
}

/// A JSON value box for a `GenericValue`-typed field (`options`, a column
/// `default`, a `constant`). Shows the plain decoded value, posts the tagged
/// form. The typed text is read by the backend (`/api/value`) exactly as the
/// saved file will read it in `slot`, and reaches the model only once it is
/// accepted: a number the file can't hold exactly, or a list as a `default`, is
/// refused with the reason, never rounded. It is read after a pause in typing,
/// and at once when the box loses focus or leaves the screen (see
/// `model/pending.ts`); only the newest text's reply is applied, through the
/// `onChange` of the render it was typed in, so it lands on the field it was
/// typed for (`ValueTargetContext`) even when the box shows another by then. A
/// read that fails keeps the text, marked unchecked, for the next flush. Empty
/// maps to `undefined` (a cleared default) unless `emptyTo` overrides it.
export function GenericInput({
  value,
  onChange,
  slot,
  optionKey,
  row,
  placeholder,
  invalid,
  emptyTo,
}: {
  // Generic is `unknown` (any JSON value, incl. undefined), so no `| undefined`.
  value: Generic;
  /// Writes the value to its field as of now; must not depend on what the box shows.
  onChange: (v: Generic) => void;
  slot: ValueSlot;
  /// The option this box edits, for an `option` slot.
  optionKey?: string;
  /// The option's row id: what a waiting value is filed under, since the key can be renamed meanwhile.
  row?: string;
  placeholder?: string;
  invalid?: boolean;
  emptyTo?: Generic;
}) {
  const { t } = useT();
  const field = useContext(ValueTargetContext);
  const where =
    slot === "constant"
      ? ""
      : slot === "default" || slot === "array_default" || slot === "json_array_default"
        ? ".default"
        : `.options.${optionKey ?? ""}`;
  const target = { id: `${field.id}/${slot}/${row ?? optionKey ?? ""}`, label: `${field.label}${where}` };
  const external = value === undefined ? "" : genericText(value);
  const [text, setText] = useState(external);
  const [problem, setProblem] = useState<ValueProblem | undefined>(undefined);
  const [accepted, setAccepted] = useState<{ text: string; savedAs?: string } | null>(null);
  // How a reply shows in this box; unset once the box left the screen.
  const show = useRef<((shown: Shown) => void) | undefined>(undefined);
  const [box] = useState(() => new ValueBox(slot, show));
  // The text of the value this box last committed: the model coming back with
  // it keeps what was typed (`1e3` stays, with a "saved as 1000.0" note).
  const committed = useRef(external);
  useEffect(() => {
    show.current = (shown) => {
      setProblem(shown.problem);
      if (shown.accepted) {
        committed.current = shown.accepted.committed;
        setAccepted({ text: shown.accepted.text, savedAs: shown.accepted.savedAs });
      }
      if (shown.reset) {
        setText(external);
        setAccepted(null);
      }
    };
  });
  useEffect(() => {
    if (external === committed.current) return;
    committed.current = external;
    box.drop(false);
    setText(external);
    setProblem(undefined);
    setAccepted(null);
  }, [external, box]);
  useEffect(
    () => () => {
      show.current = undefined;
      void box.flush();
    },
    [box],
  );
  const handle = (s: string) => {
    setText(s);
    box.drop(false);
    if (s.trim() === "") {
      setProblem(undefined);
      committed.current = emptyTo === undefined ? "" : genericText(emptyTo);
      return onChange(emptyTo);
    }
    box.wait({ text: s, ...target, apply: onChange });
  };
  const savedAs = accepted?.text === text ? accepted.savedAs : undefined;
  return (
    <div className="min-w-0">
      <Text
        value={text}
        onChange={handle}
        onBlur={() => void box.flush()}
        placeholder={placeholder}
        invalid={!!invalid || !!problem}
      />
      {problem && (
        <p className="mt-1 flex items-start gap-1 text-2xs text-warn" role="alert">
          <span aria-hidden>⚠</span>
          <span>{valueProblem(t, problem)}</span>
        </p>
      )}
      {savedAs !== undefined && (
        <p className="mt-1 text-2xs text-muted-foreground">{t("value.savedAs", { value: savedAs })}</p>
      )}
    </div>
  );
}

/// What a `ValueBox` shows in its box while it is on the screen.
interface Shown {
  problem?: ValueProblem;
  /// A reply that reached the model: the text it was read from, its saved
  /// spelling when that differs, and the model value's text.
  accepted?: { text: string; savedAs?: string; committed: string };
  /// Show the model's value again (Reset).
  reset?: boolean;
}

/// One text waiting to be read, with the target it was typed for.
interface Waiting {
  text: string;
  id: string;
  label: string;
  /// The setter of the render the text was typed in.
  apply: (v: Generic) => void;
}

/// The text one `GenericInput` is waiting to have read, outliving the box: a
/// reply for a box that left the screen still reaches the field it was typed for.
class ValueBox {
  constructor(
    private readonly slot: ValueSlot,
    private readonly shown: { readonly current: ((shown: Shown) => void) | undefined },
  ) {}

  private show(shown: Shown) {
    this.shown.current?.(shown);
  }
  private timer: ReturnType<typeof setTimeout> | undefined;
  private waiting: Waiting | null = null;
  private inFlight: Promise<void> | null = null;
  private ticket = 0;

  /// Read `waiting.text` after a pause in typing.
  wait(waiting: Waiting) {
    this.waiting = waiting;
    this.timer = setTimeout(() => void this.flush(), VALUE_CHECK_DELAY_MS);
    this.track(waiting);
  }

  private track({ id, label }: Waiting) {
    trackPendingValue(this, { target: id, label, flush: () => this.flush(), drop: () => this.drop() });
  }

  /// Read the waiting text now; resolves once its reply was applied, refused,
  /// or failed (then the text waits for the next flush).
  flush(): Promise<void> {
    clearTimeout(this.timer);
    const waiting = this.waiting;
    if (waiting === null) return this.inFlight ?? Promise.resolve();
    this.waiting = null;
    const mine = ++this.ticket;
    const request = api
      .value(waiting.text, this.slot)
      .then(
        (result) => {
          if (mine !== this.ticket) return;
          const problem: ValueProblem | undefined =
            result.error ??
            (!exactIntegers && hasRoundedInteger(result.value) ? { code: "browser_precision" } : undefined);
          if (problem) return this.show({ problem });
          const value: Generic = result.value;
          this.show({ accepted: { text: waiting.text, savedAs: result.saved_as, committed: genericText(value) } });
          waiting.apply(value);
        },
        () => {
          if (mine !== this.ticket) return;
          this.waiting ??= waiting;
          this.show({ problem: { code: "unchecked" } });
        },
      )
      .finally(() => {
        if (this.inFlight !== request) return;
        this.inFlight = null;
        if (this.waiting === null) settlePendingValue(this);
      });
    this.inFlight = request;
    return request;
  }

  /// Forget the waiting text and any reply still out; `reset` shows the
  /// model's value again (Reset), typing over it doesn't.
  drop(reset = true) {
    clearTimeout(this.timer);
    const had = this.waiting !== null || this.inFlight !== null;
    this.waiting = null;
    this.inFlight = null;
    this.ticket += 1;
    settlePendingValue(this);
    if (had && reset) this.show({ reset: true });
  }
}

/// How long typing pauses before a value is read.
const VALUE_CHECK_DELAY_MS = 250;

/// Why a typed value was refused: the backend's reasons, a browser that would
/// round an integer the file holds exactly, or a read that got no answer.
type ValueProblem = NonNullable<ValueCheck["error"]> | { code: "browser_precision" } | { code: "unchecked" };

function valueProblem(t: Translate, problem: ValueProblem): string {
  switch (problem.code) {
    case "syntax":
      return t("value.syntax", { position: problem.position });
    case "inexact":
      return t("value.inexact", { number: problem.number });
    case "out_of_range":
      return t("value.outOfRange", { number: problem.number });
    case "too_deep":
      return t("value.tooDeep", { limit: problem.limit });
    case "not_scalar":
      return t("value.notScalar");
    case "not_a_list":
      return t("value.notAList");
    case "null_element":
      return t("value.nullElement");
    case "not_scalar_element":
      return t("value.notScalarElement");
    case "reads_back_differently":
      return t("value.readsBack");
    case "unchecked":
      return t("value.unchecked");
    case "browser_precision":
      return t("value.browserPrecision");
  }
}

/// A number box. An integer a JS number can't hold exactly (past 2^53) is
/// refused rather than rounded: the box turns red and the model keeps its value.
/// `above` refuses that value and anything below it (an exclusive minimum);
/// `step` is the input's step (`"any"` for fractions).
export function Num({
  value,
  onChange,
  placeholder,
  min,
  max,
  above,
  step,
}: {
  value: number | undefined;
  onChange: (v: number | undefined) => void;
  placeholder?: string;
  min?: number;
  max?: number;
  above?: number;
  step?: string;
}) {
  const [refused, setRefused] = useState<string | null>(null);
  return (
    <Input
      type="number"
      value={refused ?? value ?? ""}
      placeholder={placeholder}
      min={min ?? above}
      max={max}
      step={step}
      className={cn(refused !== null && "invalid")}
      aria-invalid={refused !== null ? true : undefined}
      onChange={(e) => {
        const n = e.target.value === "" ? undefined : Number(e.target.value);
        const rounded = n !== undefined && Number.isInteger(n) && !Number.isSafeInteger(n);
        const outside =
          n !== undefined &&
          (Number.isNaN(n) ||
            (min !== undefined && n < min) ||
            (above !== undefined && n <= above) ||
            (max !== undefined && n > max));
        const kept = rounded || outside;
        setRefused(kept ? e.target.value : null);
        if (!kept) onChange(n);
      }}
    />
  );
}

export function Check({ value, onChange, label }: { value: boolean; onChange: (v: boolean) => void; label: string }) {
  const id = useId();
  return (
    <div className="check inline-flex items-center gap-1.5 text-xs">
      <Checkbox id={id} checked={value} onCheckedChange={(c) => onChange(c === true)} />
      <Label htmlFor={id} className="cursor-pointer font-normal">
        {label}
      </Label>
    </div>
  );
}

/// A select. Keeps its plain `{ value, onChange, options }` API while rendering
/// shadcn's Radix select underneath (portalled list). `placeholder` shows when
/// `value` is empty (also makes it an action-menu: a `value=""` + `onChange`
/// picks without storing). `className` sizes the trigger (defaults full-width).
interface Opt<T extends string> {
  label: string;
  value: T;
  description?: string;
  className?: string;
  /// A leading glyph for the row (e.g. a junction marker in a table picker).
  icon?: ReactNode;
}

export function Select<T extends string>({
  value,
  onChange,
  options,
  placeholder,
  className,
}: {
  value: T;
  onChange: (v: T) => void;
  // Plain string options, or rich ones with a per-item `description` (shown
  // under the label) and `className` (e.g. a type-family colour).
  options: readonly T[] | Opt<T>[];
  placeholder?: string;
  className?: string;
}) {
  const opts: Opt<T>[] = options.map((o) => (typeof o === "string" ? { label: o, value: o } : o));
  return (
    <SelectRoot value={value || undefined} onValueChange={(v) => onChange(v as T)}>
      <SelectTrigger className={cn("w-full", className)}>
        <SelectValue placeholder={placeholder} />
      </SelectTrigger>
      <SelectContent>
        {opts.map((o) => (
          <SelectItem key={o.value} value={o.value} description={o.description}>
            <span className={o.className}>{o.label}</span>
          </SelectItem>
        ))}
      </SelectContent>
    </SelectRoot>
  );
}

/// A searchable dropdown (shadcn combobox: Popover + cmdk). Like [`Select`] but
/// type-to-filter, and — with `allowCustom` — you can enter a value the list
/// doesn't have (so it replaces a free-text + datalist field). Options carry the
/// same `description`/`className` as `Select`, shown as a trailing detail and a
/// label colour. A typed value is offered as `normalize` reads it (the spelling
/// the model will hold), and not at all when `refuse` gives a reason, which
/// then shows in its place; a current value `refuse` refuses marks the box.
export function Combobox({
  value,
  onChange,
  options,
  placeholder,
  allowCustom = false,
  normalize,
  refuse,
  className,
}: {
  value: string;
  onChange: (v: string) => void;
  options: Opt<string>[];
  placeholder?: string;
  allowCustom?: boolean;
  normalize?: (v: string) => string;
  refuse?: (v: string) => string | null;
  className?: string;
}) {
  const { t } = useT();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const selected = options.find((o) => o.value === value);
  const custom = normalize ? normalize(query) : query;
  const customRefused = custom ? (refuse?.(query) ?? null) : null;
  const valueRefused = value && !selected ? (refuse?.(value) ?? null) : null;
  const pick = (v: string) => {
    onChange(v);
    setOpen(false);
    setQuery("");
  };
  return (
    // `modal` so the list scrolls even inside a Dialog — a non-modal popover is
    // portalled outside the Dialog's scroll-lock, which would eat its wheel.
    <Popover open={open} onOpenChange={setOpen} modal>
      <PopoverTrigger asChild>
        <button
          type="button"
          title={valueRefused ?? undefined}
          className={cn(
            "flex w-full cursor-pointer items-center justify-between gap-2 rounded-md border border-border bg-secondary px-2.5 py-1 text-sm whitespace-nowrap transition-colors outline-none hover:border-muted-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-focus",
            valueRefused && "border-destructive",
            className,
          )}
        >
          <span className={cn("truncate", selected?.className)}>
            {selected?.label ?? value ?? ""}
            {!selected && !value && <span className="text-muted-foreground">{placeholder}</span>}
          </span>
          <ChevronDownIcon className="size-3.5 shrink-0 text-muted-foreground" />
        </button>
      </PopoverTrigger>
      <PopoverContent className="w-(--radix-popover-trigger-width) max-w-[92vw] p-0">
        <Command>
          <CommandInput value={query} onValueChange={setQuery} placeholder={placeholder} />
          <CommandList>
            <CommandEmpty>{allowCustom ? "" : t("common.noMatch")}</CommandEmpty>
            {allowCustom &&
              custom &&
              !options.some((o) => o.value === custom) &&
              (customRefused ? (
                <CommandItem value={query} forceMount disabled className="text-destructive">
                  {customRefused}
                </CommandItem>
              ) : (
                <CommandItem value={query} forceMount onSelect={() => pick(custom)}>
                  {t("common.useValue", { v: custom })}
                </CommandItem>
              ))}
            {options.map((o) => (
              <CommandItem key={o.value} value={o.value} onSelect={() => pick(o.value)}>
                {o.icon && <span className="shrink-0 text-muted-foreground">{o.icon}</span>}
                <span className={cn("min-w-0 flex-1 truncate font-mono", o.className)}>{o.label}</span>
                {o.description && (
                  <span className="pl-2 font-mono text-2xs whitespace-nowrap text-muted-foreground">
                    {o.description}
                  </span>
                )}
                <CheckIcon
                  className={cn(
                    "ml-auto size-3.5 shrink-0 text-primary",
                    value === o.value ? "opacity-100" : "opacity-0", // colours: state fade
                  )}
                />
              </CommandItem>
            ))}
          </CommandList>
        </Command>
      </PopoverContent>
    </Popover>
  );
}

/// The shared column picker: a [`Combobox`] over catalog columns, coloured by
/// type family, `allowCustom` for offline / hand-typed names, read as flusso
/// reads a column name (lowercased; one it can't read is refused).
export function ColumnPicker({
  value,
  columns,
  onChange,
  placeholder,
  className,
}: {
  value: string;
  columns: ColumnShape[];
  onChange: (v: string) => void;
  placeholder?: string;
  className?: string;
}) {
  const options = columns.map((c) => ({
    value: c.name,
    label: c.name,
    description: c.sql_type,
    className: typeClass((c.suggested_type ?? c.sql_type) as string),
  }));
  const refuse = useSqlNameRefusal();
  return (
    <Combobox
      value={value}
      options={options}
      allowCustom
      normalize={sqlName}
      refuse={refuse}
      onChange={onChange}
      placeholder={placeholder}
      className={className}
    />
  );
}

/// The shared table picker: a [`Combobox`] over catalog table names, marking
/// junction tables with a link glyph so many-to-many `through` picks are
/// obvious. `allowCustom` for offline / hand-typed names, read as flusso reads
/// a table name (as [`ColumnPicker`] reads a column).
export function TablePicker({
  value,
  tables,
  junctions,
  onChange,
  placeholder,
  className,
}: {
  value: string;
  tables: string[];
  junctions?: ReadonlySet<string>;
  onChange: (v: string) => void;
  placeholder?: string;
  className?: string;
}) {
  const { t } = useT();
  const options = tables.map((name) => ({
    value: name,
    label: name,
    icon: junctions?.has(name) ? <Link2 className="size-3.5" /> : undefined,
    description: junctions?.has(name) ? t("catalog.junction") : undefined,
  }));
  const refuse = useSqlNameRefusal();
  return (
    <Combobox
      value={value}
      options={options}
      allowCustom
      normalize={sqlName}
      refuse={refuse}
      onChange={onChange}
      placeholder={placeholder}
      className={className}
    />
  );
}
