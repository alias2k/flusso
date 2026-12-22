/** Writes the tables, the documents and the buttons as they stand after a change, with what the change touched marked. */
import { commitFor, type Action, type ActionLabel } from "./actions";
import { COLUMNS, ROOM, UNREAD_COLUMN, lineText, printedDocument, printedRows, type Line } from "./lines";
import { build, type TableName, type Tables } from "./model";

export function find(within: ParentNode, selector: string): HTMLElement {
  const element = within.querySelector<HTMLElement>(selector);
  if (!element) throw new Error(`The documents section has no ${selector}`);
  return element;
}

export function clearMarks(stage: HTMLElement): void {
  for (const marked of stage.querySelectorAll(".changed")) marked.classList.remove("changed");
}

export function printTable(stage: HTMLElement, table: TableName, before: Tables, after: Tables): void {
  const old = new Map(printedRows(before, table).map((row) => [row.id, row.cells]));
  const rows = printedRows(after, table).map(({ id, cells }) => {
    const row = document.createElement("tr");
    row.dataset["row"] = `${id}`;
    const was = old.get(id);
    row.append(
      ...cells.map((text, index) => {
        const cell = document.createElement("td");
        cell.textContent = text;
        cell.classList.toggle("unread", COLUMNS[table][index] === UNREAD_COLUMN);
        cell.classList.toggle("changed", was?.[index] !== text);
        return cell;
      }),
    );
    return row;
  });
  const blanks = Array.from({ length: ROOM[table] - rows.length }, () => blankRow(COLUMNS[table].length));
  find(stage, `[data-table="${table}"] tbody`).replaceChildren(...rows, ...blanks);
}

function blankRow(columns: number): HTMLElement {
  const row = document.createElement("tr");
  row.setAttribute("aria-hidden", "true");
  const cell = document.createElement("td");
  cell.colSpan = columns;
  cell.textContent = "\u00a0";
  row.append(cell);
  return row;
}

export function printDocument(stage: HTMLElement, before: Tables, after: Tables, user: number): void {
  const next = build(after, user);
  if (!next) return;
  const previous = build(before, user);
  const old = new Map((previous ? printedDocument(previous) : []).map((line) => [line.name, lineText(line)]));
  const lines = printedDocument(next).map((line) => {
    const element = printLine(line);
    // The brackets around the orders come and go with the first order, and say nothing by themselves.
    const isBracket = line.name === "orders.end";
    element.classList.toggle("changed", !isBracket && old.get(line.name) !== lineText(line));
    return element;
  });
  find(stage, `[data-document="${user}"] code`).replaceChildren(...lines);
}

function printLine({ name, depth, parts, comma }: Line): HTMLElement {
  const element = document.createElement("span");
  element.className = "line";
  element.dataset["line"] = name;
  element.style.setProperty("--depth", `${depth}`);
  for (const [ink, text] of parts) {
    const part = document.createElement("span");
    part.className = ink;
    part.textContent = text;
    element.append(part);
  }
  if (comma) element.append(",");
  return element;
}

export function printActions(
  buttons: ReadonlyMap<Action, HTMLElement>,
  tables: Tables,
  labels: Record<ActionLabel, string>,
): void {
  for (const [action, button] of buttons) {
    const { label, sql, change } = commitFor(action, tables);
    find(button, "[data-label]").textContent = labels[label];
    if (sql) find(button, "[data-sql]").textContent = sql;
    // `disabled` would drop the keyboard focus of whoever just pressed it.
    button.setAttribute("aria-disabled", `${!change}`);
  }
}
