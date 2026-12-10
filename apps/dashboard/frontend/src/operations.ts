// The private operations and the login, as the page runs them: one store of logins and one of
// marks, both per instance and outside React, so leaving an instance's page and coming back keeps
// what was asked there.
//
// A component re-renders only when its instance's login or marks change (`useSession`,
// `useMarks`); the elapsed time on a requested mark ticks in its own small component.
//
//   const answer = await operations.run("prod", { op: "reindex", index: "users", sink: null }, cells);
//   if (answer.kind === "signedOut") openLogin();

import { useSyncExternalStore } from "react";
import type { Cell } from "./model/matrix.ts";
import { marksAfter, readAnswer, targetKey, type Answer, type Mark, type Target } from "./model/operation.ts";
import { basicAuthorization, browserSessionStorage, Sessions, type Session } from "./model/session.ts";

/// Longer than the proxy's own wait on a reattach (35 s), so its `502` comes back, not ours.
const CALL_TIMEOUT_MS = 40_000;

/// Every instance's login.
export const sessions = new Sessions(browserSessionStorage());

const base = (instance: string) => `/api/instances/${encodeURIComponent(instance)}`;

async function call(url: string, method: string, authorization: string): Promise<{ status: number; body: unknown }> {
  let response: Response;
  try {
    response = await fetch(url, {
      method,
      headers: { Authorization: authorization },
      cache: "no-store",
      signal: AbortSignal.timeout(CALL_TIMEOUT_MS),
    });
  } catch (error) {
    return { status: 0, body: { error: error instanceof Error ? error.message : String(error) } };
  }
  let body: unknown = null;
  try {
    body = await response.json();
  } catch {
    // No JSON body: the status alone decides.
  }
  return { status: response.status, body };
}

/// Check `user`'s credentials on `instance` and sign in with them when flusso takes them.
export async function signIn(instance: string, user: string, password: string): Promise<void> {
  const authorization = basicAuthorization(user, password);
  sessions.begin(instance, user);
  const { status, body } = await call(`${base(instance)}/indexes`, "GET", authorization);
  const error =
    typeof body === "object" && body !== null && typeof (body as { error?: unknown }).error === "string"
      ? (body as { error: string }).error
      : status === 0
        ? null
        : `HTTP ${status}`;
  sessions.finish(instance, user, authorization, status, error);
}

/// The marks of every instance, each keyed by `targetKey`/`cellKey`.
class Operations {
  private readonly marks = new Map<string, ReadonlyMap<string, Mark>>();
  private readonly listeners = new Map<string, Set<() => void>>();
  private static readonly NONE: ReadonlyMap<string, Mark> = new Map();

  /// `instance`'s marks; the same map until one changes.
  of(instance: string): ReadonlyMap<string, Mark> {
    return this.marks.get(instance) ?? Operations.NONE;
  }

  /// Send `target`'s operation with `instance`'s login, given the matrix's cells as they are now,
  /// and leave its marks. Signed out, or once flusso refuses the login, the instance is signed out
  /// and nothing is marked.
  async run(instance: string, target: Target, cells: ReadonlyMap<string, Cell>): Promise<Answer> {
    const authorization = sessions.authorization(instance);
    if (authorization === null) return { kind: "signedOut" };
    this.update(instance, new Map([[targetKey(target), { kind: "sending", op: target.op }]]));
    const path = `${base(instance)}/indexes/${encodeURIComponent(target.index)}/${target.op}`;
    const query = new URLSearchParams();
    if (target.sink !== null) query.set("sink", target.sink);
    if (target.op === "reattach") query.set("accept_gap", "true");
    const search = query.toString() === "" ? "" : `?${query.toString()}`;
    const { status, body } = await call(`${path}${search}`, "POST", authorization);
    const answer = readAnswer(target.op, target.sink, status, body);
    if (answer.kind === "signedOut") sessions.signOut(instance, true);
    this.update(instance, marksAfter(target, answer, cells, performance.now()));
    return answer;
  }

  /// Take the mark at `key` away.
  dismiss(instance: string, key: string): void {
    this.update(instance, new Map([[key, null]]));
  }

  subscribe(instance: string, listener: () => void): () => void {
    let set = this.listeners.get(instance);
    if (!set) {
      set = new Set();
      this.listeners.set(instance, set);
    }
    set.add(listener);
    return () => set.delete(listener);
  }

  private update(instance: string, changes: ReadonlyMap<string, Mark | null>): void {
    const next = new Map(this.of(instance));
    for (const [key, mark] of changes) {
      if (mark === null) next.delete(key);
      else next.set(key, mark);
    }
    this.marks.set(instance, next);
    for (const listener of this.listeners.get(instance) ?? []) listener();
  }
}

/// Every instance's marks.
export const operations = new Operations();

/// `instance`'s login, re-rendering the caller when it changes.
export function useSession(instance: string): Session {
  return useSyncExternalStore(
    (listener) => sessions.subscribe(instance, listener),
    () => sessions.get(instance),
  );
}

/// `instance`'s marks, re-rendering the caller when one changes.
export function useMarks(instance: string): ReadonlyMap<string, Mark> {
  return useSyncExternalStore(
    (listener) => operations.subscribe(instance, listener),
    () => operations.of(instance),
  );
}
