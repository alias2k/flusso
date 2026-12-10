import { useT } from "../i18n";
import { LEVEL_KEY } from "../model/health";
import { useLevel, type Monitor } from "../monitor";
import { HealthDot } from "./HealthDot";

/// The dot of `name`'s health, its level in words for a screen reader.
export function InstanceLevel({ monitor, name }: { monitor: Monitor; name: string }) {
  const { t } = useT();
  const level = useLevel(monitor, name);
  return (
    <>
      <HealthDot level={level} />
      <span className="sr-only">{t(LEVEL_KEY[level])}: </span>
    </>
  );
}
