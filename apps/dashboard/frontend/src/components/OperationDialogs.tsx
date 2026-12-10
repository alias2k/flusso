import { useEffect, useState, type FormEvent } from "react";
import { Button } from "@flusso/ui/components/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@flusso/ui/components/dialog";
import { Input } from "@flusso/ui/components/input";
import { Label } from "@flusso/ui/components/label";
import { formatInstant } from "../format";
import { useT } from "../i18n";
import type { Cell } from "../model/matrix";
import type { Target } from "../model/operation";
import { signIn, useSession } from "../operations";

/// The login to one instance's private operations. The credentials are checked before the dialog
/// closes; wrong ones, a check that couldn't be made, and a login flusso refused since are said.
export function LoginDialog({
  instance,
  onClose,
  onSignedIn,
}: {
  instance: string;
  onClose: () => void;
  onSignedIn: () => void;
}) {
  const { t } = useT();
  const session = useSession(instance);
  const [user, setUser] = useState("");
  const [password, setPassword] = useState("");
  const [asked, setAsked] = useState(false);

  useEffect(() => {
    if (asked && session.kind === "signedIn") onSignedIn();
  }, [asked, session, onSignedIn]);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    setAsked(true);
    void signIn(instance, user, password);
  };
  const checking = session.kind === "checking";
  const shown = session.kind === "signedOut" ? session.failure : null;
  const failure = asked || shown?.kind === "expired" ? shown : null;

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent closeLabel={t("dialog.close")}>
        <form onSubmit={submit} className="grid gap-4">
          <DialogHeader>
            <DialogTitle>{t("login.title", { instance })}</DialogTitle>
            <DialogDescription>{t("login.description")}</DialogDescription>
          </DialogHeader>
          <div className="grid gap-2">
            <Label htmlFor="login-user">{t("login.user")}</Label>
            <Input
              id="login-user"
              autoComplete="username"
              value={user}
              onChange={(e) => setUser(e.target.value)}
              required
            />
          </div>
          <div className="grid gap-2">
            <Label htmlFor="login-password">{t("login.password")}</Label>
            <Input
              id="login-password"
              type="password"
              autoComplete="current-password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
          </div>
          {failure && (
            <p role="alert" className="text-sm text-destructive">
              {failure.kind === "wrong"
                ? t("login.wrong")
                : failure.kind === "expired"
                  ? t("login.expired")
                  : t("login.unavailable", { error: failure.error ?? t("problem.timeout") })}
            </p>
          )}
          <DialogFooter showCloseButton closeLabel={t("dialog.cancel")}>
            <Button type="submit" disabled={checking}>
              {checking ? t("login.checking") : t("login.signIn")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

/// The confirmation before an operation is sent, naming the index and the sinks it goes to. A
/// reattach states the gap it accepts.
export function ConfirmDialog({
  target,
  sinks,
  cell,
  onCancel,
  onConfirm,
}: {
  target: Target;
  sinks: string[];
  cell: Cell | null;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { t, lang } = useT();
  const reattach = target.op === "reattach";
  const since = cell?.lane?.parked_since;
  const vars = { index: target.index, sinks: sinks.join(", "), count: sinks.length };
  return (
    <Dialog open onOpenChange={(open) => !open && onCancel()}>
      <DialogContent closeLabel={t("dialog.close")}>
        <DialogHeader>
          <DialogTitle>{reattach ? t("confirm.reattachTitle", vars) : t("confirm.reindexTitle", vars)}</DialogTitle>
          <DialogDescription>
            {reattach ? t("confirm.reattachBody", vars) : t("confirm.reindexBody", vars)}
          </DialogDescription>
        </DialogHeader>
        {reattach && (
          <p className="rounded-md bg-warn-surface px-3 py-2 text-sm text-warn">
            {since === undefined
              ? t("confirm.gap", vars)
              : t("confirm.gapSince", { ...vars, time: formatInstant(since, lang) })}
          </p>
        )}
        <DialogFooter showCloseButton closeLabel={t("dialog.cancel")}>
          <Button onClick={onConfirm} variant={reattach ? "destructive" : "default"}>
            {reattach ? t("op.reattach") : t("op.reindex")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
