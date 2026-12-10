// The marks of every instance's operations, outside React: one map per instance, keyed by
// `targetKey`/`cellKey`, replaced (never mutated) on each change so a reader can compare by
// identity.
//
// A requested mark goes from the store once `/status` shows it done (`settle`): the window it was
// judged on moves on, and a mark judged on a later window must not come back.
//
//   const marks = new MarkStore();
//   marks.update("prod", new Map([[cellKey("users", "primary"), mark]]));
//   marks.settle("prod", window.samples());
//   useSyncExternalStore(marks.subscriber("prod"), () => marks.of("prod"));

import { requestDone, type Mark } from "./operation.ts";
import type { Sample } from "./window.ts";

const NONE: ReadonlyMap<string, Mark> = new Map();

/// Every instance's marks.
export class MarkStore {
  private readonly marks = new Map<string, ReadonlyMap<string, Mark>>();
  private readonly listeners = new Map<string, Set<() => void>>();
  private readonly subscribers = new Map<string, (listener: () => void) => () => void>();

  /// `instance`'s marks; the same map until one changes.
  of(instance: string): ReadonlyMap<string, Mark> {
    return this.marks.get(instance) ?? NONE;
  }

  /// Set each mark of `changes` at its key, `null` taking the key's mark away.
  update(instance: string, changes: ReadonlyMap<string, Mark | null>): void {
    const next = new Map(this.of(instance));
    for (const [key, mark] of changes) {
      if (mark === null) next.delete(key);
      else next.set(key, mark);
    }
    this.marks.set(instance, next);
    for (const listener of this.listeners.get(instance) ?? []) listener();
  }

  /// Take away every requested mark `samples` (the window, oldest first) shows done.
  settle(instance: string, samples: readonly Sample[]): void {
    const done = new Map<string, null>();
    for (const [key, mark] of this.of(instance)) {
      if (mark.kind === "requested" && requestDone(mark.request, samples)) done.set(key, null);
    }
    if (done.size > 0) this.update(instance, done);
  }

  /// The `subscribe` of `instance`'s marks, the same function on every call, so a reader
  /// subscribes once per instance.
  subscriber(instance: string): (listener: () => void) => () => void {
    let subscribe = this.subscribers.get(instance);
    if (!subscribe) {
      subscribe = (listener) => {
        let set = this.listeners.get(instance);
        if (!set) {
          set = new Set();
          this.listeners.set(instance, set);
        }
        set.add(listener);
        return () => set.delete(listener);
      };
      this.subscribers.set(instance, subscribe);
    }
    return subscribe;
  }
}
