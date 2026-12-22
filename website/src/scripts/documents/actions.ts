/** The changes a visitor can commit, each worked out from the tables as they stand, with the SQL that makes it. */
import { money, type Change, type Order, type Tables } from "./model";

export const ACTIONS = ["pay", "insert", "move", "remove", "rename", "relocate", "unread"] as const;
export type Action = (typeof ACTIONS)[number];

export type ActionLabel = Action | "moveBack";

export interface Commit {
  readonly label: ActionLabel;
  readonly sql: string;
  /** `null` when the action no longer applies: its row is gone, or already there. */
  readonly change: Change | null;
}

const RAISE = 600;
const ADA = 1;
const GRACE = 2;

export function commitFor(action: Action, tables: Tables): Commit {
  switch (action) {
    case "pay": {
      const total = (order: Order): number => order.cents + RAISE;
      return updateOrder(
        tables,
        11,
        "pay",
        (order) => ({ ...order, cents: total(order) }),
        "total",
        (after) => money(after.cents),
      );
    }
    case "move": {
      const isAdas = tables.orders.some((order) => order.id === 12 && order.userId === ADA);
      const owner = isAdas ? GRACE : ADA;
      const label = isAdas ? "moveBack" : "move";
      return updateOrder(
        tables,
        12,
        label,
        (order) => ({ ...order, userId: owner }),
        "user_id",
        () => `${owner}`,
      );
    }
    case "unread": {
      const next = (order: Order): string => (order.note === "gift" ? "call first" : "gift");
      return updateOrder(
        tables,
        11,
        "unread",
        (order) => ({ ...order, note: next(order) }),
        "note",
        (after) => quoted(after.note ?? ""),
      );
    }
    case "insert":
      return insertOrder(tables);
    case "remove": {
      const before = tables.orders.find((order) => order.id === 10);
      return {
        label: "remove",
        sql: "DELETE FROM orders WHERE id = 10;",
        change: before ? { table: "orders", before, after: null } : null,
      };
    }
    case "rename":
      return renameAda(tables);
    case "relocate":
      return relocateGrace(tables);
  }
}

function updateOrder(
  tables: Tables,
  id: number,
  label: ActionLabel,
  edit: (order: Order) => Order,
  column: string,
  value: (after: Order) => string,
): Commit {
  const before = tables.orders.find((order) => order.id === id);
  if (!before) return { label, sql: "", change: null };
  const after = edit(before);
  return {
    label,
    sql: `UPDATE orders SET ${column} = ${value(after)} WHERE id = ${id};`,
    change: { table: "orders", before, after },
  };
}

function insertOrder(tables: Tables): Commit {
  const after: Order = { id: 13, userId: GRACE, status: "pending", cents: 1850, note: null };
  const exists = tables.orders.some((order) => order.id === after.id);
  return {
    label: "insert",
    sql: `INSERT INTO orders VALUES (13, ${GRACE}, 'pending', ${money(after.cents)});`,
    change: exists ? null : { table: "orders", before: null, after },
  };
}

function renameAda(tables: Tables): Commit {
  const before = tables.users.find((user) => user.id === ADA) ?? null;
  const fullName = before?.fullName === "Ada King" ? "Ada Lovelace" : "Ada King";
  return {
    label: "rename",
    sql: `UPDATE users SET full_name = ${quoted(fullName)} WHERE id = ${ADA};`,
    change: before && { table: "users", before, after: { ...before, fullName } },
  };
}

function relocateGrace(tables: Tables): Commit {
  const before = tables.addresses.find((address) => address.userId === GRACE) ?? null;
  const city = before?.city === "New York" ? "Arlington" : "New York";
  return {
    label: "relocate",
    sql: `UPDATE addresses SET city = ${quoted(city)} WHERE id = ${before?.id ?? ""};`,
    change: before && { table: "addresses", before, after: { ...before, city } },
  };
}

function quoted(text: string): string {
  return `'${text}'`;
}
