import { useT } from "../i18n";
import { useInstance, type Monitor } from "../monitor";
import { Charts } from "./Charts";
import { HeaderStrip } from "./HeaderStrip";
import { Matrix } from "./Matrix";
import { PageGrid } from "./PageGrid";
import { ProblemList } from "./ProblemList";

/// One instance's page, its blocks on the page grid (`PageGrid`): the header strip, its problems,
/// its charts, then the sink cards and the sinks × indexes matrix. The parts of known height come
/// first; the matrix, which grows with the index count, ends the page.
export function InstancePage({ monitor, name }: { monitor: Monitor; name: string }) {
  const { t } = useT();
  const view = useInstance(monitor, name);
  if (!view) return null;
  return (
    <div className="p-4 lg:p-6">
      <h1 className="sr-only">{t("page.title", { name })}</h1>
      <PageGrid>
        <HeaderStrip name={name} view={view} />
        <ProblemList problems={view.health.problems} />
        <Charts view={view} />
        <Matrix name={name} view={view} />
      </PageGrid>
    </div>
  );
}
