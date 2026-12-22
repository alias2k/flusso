/**
 * flusso in miniature: three Postgres tables, the document built from them, and the two questions flusso answers for
 * every change. Which documents does it reach (`resolve`), and what do they say now (`build`)?
 *
 * Money is held in cents, so a total never picks up a binary fraction.
 */
export interface User {
  readonly id: number;
  readonly fullName: string;
}

export interface Address {
  readonly id: number;
  readonly userId: number;
  readonly city: string;
}

export interface Order {
  readonly id: number;
  readonly userId: number;
  readonly status: string;
  readonly cents: number;
  readonly note: string | null;
}

export interface Tables {
  readonly users: readonly User[];
  readonly addresses: readonly Address[];
  readonly orders: readonly Order[];
}

export type TableName = keyof Tables;
type Row<Name extends TableName> = Tables[Name][number];

/** One committed row change, with the row before and after it as the write-ahead log carries them. */
export type Change = {
  [Name in TableName]: { readonly table: Name; readonly before: Row<Name> | null; readonly after: Row<Name> | null };
}[TableName];

export interface UserDocument {
  readonly fullName: string;
  readonly cities: readonly string[];
  readonly orders: readonly Order[];
  readonly orderCount: number;
  /** `null` with no orders, as `SUM` answers over no rows. */
  readonly lifetimeCents: number | null;
}

export const START: Tables = {
  users: [
    { id: 1, fullName: "Ada Lovelace" },
    { id: 2, fullName: "Grace Hopper" },
  ],
  addresses: [
    { id: 1, userId: 1, city: "London" },
    { id: 3, userId: 2, city: "Arlington" },
  ],
  orders: [
    { id: 10, userId: 1, status: "delivered", cents: 25399, note: null },
    { id: 11, userId: 1, status: "pending", cents: 5400, note: null },
    { id: 12, userId: 2, status: "shipped", cents: 24900, note: "gift" },
  ],
};

export function money(cents: number): string {
  return `${Math.floor(cents / 100)}.${String(cents % 100).padStart(2, "0")}`;
}

/** Builds one user's whole document from the rows as they are now. */
export function build(tables: Tables, userId: number): UserDocument | null {
  const user = tables.users.find((row) => row.id === userId);
  if (!user) return null;

  const orders = tables.orders.filter((row) => row.userId === userId);
  return {
    fullName: user.fullName,
    cities: tables.addresses.filter((row) => row.userId === userId).map((row) => row.city),
    orders,
    orderCount: orders.length,
    lifetimeCents: orders.length === 0 ? null : orders.reduce((sum, order) => sum + order.cents, 0),
  };
}

/** The ids of the users whose documents a change reaches, the parent the row is leaving included. */
export function resolve(change: Change): readonly number[] {
  switch (change.table) {
    case "users":
      return reached(change.before, change.after, ["fullName"], (row) => row.id);
    case "addresses":
      return reached(change.before, change.after, ["userId", "city"], (row) => row.userId);
    case "orders":
      return reached(change.before, change.after, ["userId", "status", "cents"], (row) => row.userId);
  }
}

function reached<R>(
  before: R | null,
  after: R | null,
  read: readonly (keyof R)[],
  owner: (row: R) => number,
): number[] {
  if (before && after && read.every((column) => before[column] === after[column])) return [];
  const owners = [before, after].filter((row) => row !== null).map(owner);
  return [...new Set(owners)].sort((a, b) => a - b);
}

export function apply(tables: Tables, change: Change): Tables {
  switch (change.table) {
    case "users":
      return { ...tables, users: replaced(tables.users, change.before, change.after) };
    case "addresses":
      return { ...tables, addresses: replaced(tables.addresses, change.before, change.after) };
    case "orders":
      return { ...tables, orders: replaced(tables.orders, change.before, change.after) };
  }
}

function replaced<R extends { readonly id: number }>(rows: readonly R[], before: R | null, after: R | null): R[] {
  const kept = rows.filter((row) => row.id !== before?.id);
  return (after ? [...kept, after] : kept).sort((a, b) => a.id - b.id);
}
