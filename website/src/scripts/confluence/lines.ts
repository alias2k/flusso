/** What the sheet prints: table cells and lines of JSON, as data that both the server's markup and the page draw. */
import { money, type Address, type Order, type TableName, type Tables, type User, type UserDocument } from "./model";

export const TABLES = ["users", "addresses", "orders"] as const satisfies readonly TableName[];
export const DOCUMENTS = [1, 2] as const;

export const COLUMNS: Record<TableName, readonly string[]> = {
  users: ["id", "full_name"],
  addresses: ["id", "user_id", "city"],
  orders: ["id", "user_id", "status", "total", "note"],
};

/** Every table keeps room for its fullest state, so a commit never moves the page. */
export const ROOM: Record<TableName, number> = { users: 2, addresses: 2, orders: 4 };

/** The one column no document reads. */
export const UNREAD_COLUMN = "note";

export interface PrintedRow {
  readonly id: number;
  readonly cells: readonly string[];
}

export function printedRows(tables: Tables, table: TableName): readonly PrintedRow[] {
  switch (table) {
    case "users":
      return tables.users.map((row: User) => ({ id: row.id, cells: [`${row.id}`, row.fullName] }));
    case "addresses":
      return tables.addresses.map((row: Address) => ({ id: row.id, cells: [`${row.id}`, `${row.userId}`, row.city] }));
    case "orders":
      return tables.orders.map((row: Order) => ({
        id: row.id,
        cells: [`${row.id}`, `${row.userId}`, row.status, money(row.cents), row.note ?? "null"],
      }));
  }
}

export type Ink = "plain" | "key" | "string" | "number";
export type Part = readonly [Ink, string];

export interface Line {
  /** Names the same line across two builds, so the page can tell which lines changed. */
  readonly name: string;
  readonly depth: number;
  readonly parts: readonly Part[];
  readonly comma: boolean;
}

export function printedDocument(document: UserDocument): readonly Line[] {
  const orders = document.orders.map((order, index) => orderLine(order, index < document.orders.length - 1));
  const total = document.lifetimeCents;
  return [
    line("open", 0, [["plain", "{"]]),
    line("fullName", 1, [...key("fullName"), string(document.fullName)], true),
    line(
      "addresses",
      1,
      [...key("addresses"), ["plain", "["], ...document.cities.flatMap(cityParts), ["plain", "]"]],
      true,
    ),
    ...(orders.length === 0
      ? [line("orders", 1, [...key("orders"), ["plain", "[]"]], true)]
      : [
          line("orders", 1, [...key("orders"), ["plain", "["]]),
          ...orders,
          line("orders.end", 1, [["plain", "]"]], true),
        ]),
    line("orderCount", 1, [...key("orderCount"), ["number", `${document.orderCount}`]], true),
    line("lifetimeValue", 1, [...key("lifetimeValue"), ["number", total === null ? "null" : money(total)]]),
    line("close", 0, [["plain", "}"]]),
  ];
}

export function lineText(printed: Line): string {
  return printed.parts.map(([, text]) => text).join("");
}

function line(name: string, depth: number, parts: readonly Part[], comma = false): Line {
  return { name, depth, parts, comma };
}

function orderLine(order: Order, comma: boolean): Line {
  const parts: Part[] = [
    ["plain", "{"],
    ...key("status"),
    string(order.status),
    ["plain", ", "],
    ...key("total"),
    ["number", money(order.cents)],
    ["plain", "}"],
  ];
  return line(`order.${order.id}`, 2, parts, comma);
}

function cityParts(city: string): Part[] {
  return [["plain", "{"], ...key("city"), string(city), ["plain", "}"]];
}

function key(name: string): Part[] {
  return [
    ["key", `"${name}"`],
    ["plain", ": "],
  ];
}

function string(text: string): Part {
  return ["string", `"${text}"`];
}
