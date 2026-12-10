import { useT } from "../i18n";
import { useInstance, type Monitor } from "../monitor";
import { Charts } from "./Charts";
import { HeaderStrip } from "./HeaderStrip";
import { Matrix } from "./Matrix";
import { ProblemList } from "./ProblemList";

/// One instance's page, one section under another: the header strip, its problems, the sinks ×
/// indexes matrix, then its charts.
export function InstancePage({ monitor, name }: { monitor: Monitor; name: string }) {
  const { t } = useT();
  const view = useInstance(monitor, name);
  if (!view) return null;
  return (
    <div className="flex flex-col gap-4 p-4 lg:p-6">
      <h1 className="sr-only">{t("page.title", { name })}</h1>
      <HeaderStrip name={name} view={view} />
      <ProblemList problems={view.health.problems} />
      <Matrix name={name} view={view} />
      <Charts view={view} />
    </div>
  );
}
