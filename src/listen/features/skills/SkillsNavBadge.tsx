import { useTranslation } from "react-i18next";
import { useSkillCatalog } from "./skillCatalogStore";

export function SkillsNavBadge() {
  const { t } = useTranslation();
  const { snapshot } = useSkillCatalog();
  const count = snapshot?.updates.length;
  if (!count) return null;

  return (
    <span
      role="status"
      aria-label={t("listen.skills.updatesAvailable", { count })}
      className="ms-auto min-w-5 rounded-full bg-kw-primary-600 px-1.5 text-center text-xs font-semibold text-white"
    >
      {count}
    </span>
  );
}
