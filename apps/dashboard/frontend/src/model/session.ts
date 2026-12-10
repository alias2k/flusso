// The login to each instance's private operations, one per instance.
//
// The credentials are checked with `GET /api/instances/<instance>/indexes`: `200` signs in, `401`
// means they are wrong, anything else that the check couldn't be made. Signed in, the
// `Authorization` header is kept in `sessionStorage` (never `localStorage`, never a cookie), so it
// lives as long as the tab and is sent only by the page itself. A `401` on any operation signs
// that instance out. Of two logins checked at once on one instance, the later one decides: the
// earlier one's answer is dropped.
//
//   const sessions = new Sessions(browserSessionStorage());
//   const attempt = sessions.begin("prod", "admin");
//   sessions.finish("prod", attempt, "admin", basicAuthorization("admin", password), response.status, null);
//   sessions.authorization("prod"); // "Basic …" once signed in

/// Why the latest login didn't sign in, or why the instance was signed out.
export type LoginFailure = { kind: "wrong" } | { kind: "unavailable"; error: string | null } | { kind: "expired" };

/// One instance's login.
export type Session =
  | { kind: "signedOut"; failure: LoginFailure | null }
  | { kind: "checking"; user: string }
  | { kind: "signedIn"; user: string };

/// The part of `Storage` the sessions use.
export interface KeyValueStore {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

interface Stored {
  user: string;
  authorization: string;
}

const PREFIX = "flusso-dashboard.auth.";

/// The `sessionStorage` key of `instance`'s credentials.
export function storageKey(instance: string): string {
  return `${PREFIX}${instance}`;
}

/// The `Authorization` header for HTTP Basic auth, the name and password encoded as UTF-8.
export function basicAuthorization(user: string, password: string): string {
  const bytes = new TextEncoder().encode(`${user}:${password}`);
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return `Basic ${btoa(binary)}`;
}

/// The browser's `sessionStorage`, or `null` where the page may not use it.
export function browserSessionStorage(): KeyValueStore | null {
  try {
    return window.sessionStorage;
  } catch {
    return null;
  }
}

/// What a login check that failed says, read off its answer: the proxy's `error` with its `reason`
/// beside it when the proxy couldn't reach the instance, else `HTTP <status>`; `null` when no
/// answer came (`status` 0).
export function loginError(status: number, body: unknown): string | null {
  const b = typeof body === "object" && body !== null ? (body as Record<string, unknown>) : {};
  const error = typeof b.error === "string" ? b.error : null;
  const reason = typeof b.reason === "string" ? b.reason : null;
  if (status === 502 && error !== null && reason !== null) return `${error}: ${reason}`;
  return error ?? (status === 0 ? null : `HTTP ${status}`);
}

const SIGNED_OUT: Session = { kind: "signedOut", failure: null };

/// Every instance's login, kept in `store` (`null`: nowhere, so a login lasts until the page
/// reloads).
export class Sessions {
  private readonly memory = new Map<string, Stored>();
  private readonly views = new Map<string, Session>();
  private readonly listeners = new Map<string, Set<() => void>>();
  private readonly subscribers = new Map<string, (listener: () => void) => () => void>();
  private readonly attempts = new Map<string, number>();
  private readonly store: KeyValueStore | null;

  constructor(store: KeyValueStore | null) {
    this.store = store;
  }

  /// `instance`'s login; the same object until it changes.
  get(instance: string): Session {
    let view = this.views.get(instance);
    if (!view) {
      const stored = this.read(instance);
      view = stored ? { kind: "signedIn", user: stored.user } : SIGNED_OUT;
      this.views.set(instance, view);
    }
    return view;
  }

  /// The header to send on `instance`'s private routes, `null` while signed out.
  authorization(instance: string): string | null {
    return this.get(instance).kind === "signedIn" ? (this.read(instance)?.authorization ?? null) : null;
  }

  /// A login as `user` is being checked: the attempt's number, which its answer hands back.
  begin(instance: string, user: string): number {
    const attempt = (this.attempts.get(instance) ?? 0) + 1;
    this.attempts.set(instance, attempt);
    this.set(instance, { kind: "checking", user });
    return attempt;
  }

  /// The check's answer to `attempt`: `status` (0: none came) and, when it failed, its `error`.
  /// An answer to an attempt a later one replaced is dropped.
  finish(
    instance: string,
    attempt: number,
    user: string,
    authorization: string,
    status: number,
    error: string | null,
  ): void {
    if (attempt !== this.attempts.get(instance)) return;
    if (status === 200) {
      this.write(instance, { user, authorization });
      this.set(instance, { kind: "signedIn", user });
    } else {
      this.forget(instance);
      this.set(instance, {
        kind: "signedOut",
        failure: status === 401 ? { kind: "wrong" } : { kind: "unavailable", error },
      });
    }
  }

  /// Sign `instance` out: by the reader (`expired` false), or because flusso refused the
  /// credentials on an operation.
  signOut(instance: string, expired = false): void {
    this.forget(instance);
    this.set(instance, expired ? { kind: "signedOut", failure: { kind: "expired" } } : SIGNED_OUT);
  }

  /// The `subscribe` of `instance`'s login, the same function on every call, so a reader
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

  private set(instance: string, session: Session): void {
    this.views.set(instance, session);
    for (const listener of this.listeners.get(instance) ?? []) listener();
  }

  private read(instance: string): Stored | null {
    const remembered = this.memory.get(instance);
    if (remembered !== undefined || this.store === null) return remembered ?? null;
    let text: string | null;
    try {
      text = this.store.getItem(storageKey(instance));
    } catch {
      return null;
    }
    if (text === null) return null;
    try {
      const value = JSON.parse(text) as unknown;
      if (
        typeof value === "object" &&
        value !== null &&
        typeof (value as Stored).user === "string" &&
        typeof (value as Stored).authorization === "string"
      ) {
        return value as Stored;
      }
    } catch {
      // Unreadable: dropped below, as if signed out.
    }
    this.forget(instance);
    return null;
  }

  private write(instance: string, stored: Stored): void {
    if (this.store === null) {
      this.memory.set(instance, stored);
      return;
    }
    try {
      this.store.setItem(storageKey(instance), JSON.stringify(stored));
    } catch {
      this.memory.set(instance, stored);
    }
  }

  private forget(instance: string): void {
    this.memory.delete(instance);
    try {
      this.store?.removeItem(storageKey(instance));
    } catch {
      // Nothing more to forget where the store refuses.
    }
  }
}
