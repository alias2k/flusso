import { type ReactNode, useCallback, useEffect, useState } from "react";
import { Button } from "@flusso/ui/components/button";
import { InstancePage } from "./components/InstancePage";
import { TopBar } from "./components/TopBar";
import { useT } from "./i18n";
import { Monitor } from "./monitor";
import { replaceRoute, useRoute } from "./route";

type Instances = { kind: "loading" } | { kind: "failed"; error: string } | { kind: "ready"; names: string[] };

async function loadInstances(): Promise<string[]> {
  const response = await fetch("/api/instances", { cache: "no-store" });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const body = (await response.json()) as { instances: { name: string }[] };
  return body.instances.map((instance) => instance.name);
}

export default function App() {
  const { t } = useT();
  const [instances, setInstances] = useState<Instances>({ kind: "loading" });

  const load = useCallback(() => {
    setInstances({ kind: "loading" });
    loadInstances().then(
      (names) => setInstances({ kind: "ready", names }),
      (error: unknown) =>
        setInstances({ kind: "failed", error: error instanceof Error ? error.message : String(error) }),
    );
  }, []);
  useEffect(load, [load]);

  if (instances.kind === "loading") return <Notice>{t("app.loading")}</Notice>;
  if (instances.kind === "failed") {
    return (
      <Notice>
        <p>{t("app.loadFailed", { error: instances.error })}</p>
        <Button variant="secondary" onClick={load}>
          {t("app.retry")}
        </Button>
      </Notice>
    );
  }
  if (instances.names.length === 0) return <Notice>{t("app.noInstances")}</Notice>;
  return <Dashboard names={instances.names} />;
}

function Dashboard({ names }: { names: string[] }) {
  const [monitor] = useState(() => new Monitor(names));
  const route = useRoute();
  const selected = route !== null && names.includes(route) ? route : (names[0] ?? "");

  useEffect(() => {
    if (route !== selected) replaceRoute(selected);
    monitor.select(selected);
  }, [monitor, route, selected]);

  useEffect(() => {
    monitor.start();
    return () => monitor.stop();
  }, [monitor]);

  return (
    // `main` reserves its scrollbar's width whether it scrolls or not, and the header the same width,
    // so one centred column ends at the same place in both.
    //
    // HAZARD: `main` is positioned so that it clips the absolutely positioned (`sr-only`) text in it;
    // otherwise that text makes the whole document scroll, the header with it.
    <div className="flex h-dvh flex-col overflow-hidden bg-background text-foreground">
      <TopBar monitor={monitor} names={names} selected={selected} />
      <main className="relative min-h-0 flex-1 scrollbar-gutter-stable overflow-y-auto">
        <InstancePage key={selected} monitor={monitor} name={selected} />
      </main>
    </div>
  );
}

function Notice({ children }: { children: ReactNode }) {
  return (
    <div className="flex h-screen flex-col items-center justify-center gap-4 bg-background p-4 text-center text-muted-foreground">
      {children}
    </div>
  );
}
