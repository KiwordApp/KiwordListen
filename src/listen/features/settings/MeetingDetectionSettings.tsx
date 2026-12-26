import React from "react";
import { useTranslation } from "react-i18next";
import { useSettings } from "@/hooks/useSettings";
import { KiwordSettingsGroup } from "@listen/ui/components/KiwordSettingsGroup";
import { KiwordSwitch } from "@listen/ui/components/KiwordSwitch";

// FR12: automatic meeting detection toggle. Off stops the monitor entirely
// (no prompts, no end hints) on the next poll; the Meeting picker filter is
// independent and always applies.
export const MeetingDetectionSettings: React.FC = () => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  const enabled = getSetting("auto_detect_meetings") ?? true;

  return (
    <KiwordSettingsGroup title={t("listen.settings.meeting.title")}>
      <div className="flex items-center justify-between gap-4 px-4 py-4">
        <div className="min-w-0">
          <h3 className="text-sm font-medium text-kw-text-primary">
            {t("listen.settings.auto_detect_meetings.title")}
          </h3>
          <p className="mt-0.5 text-xs text-kw-text-secondary">
            {t("listen.settings.auto_detect_meetings.description")}
          </p>
        </div>
        <KiwordSwitch
          checked={enabled}
          onChange={(next) => updateSetting("auto_detect_meetings", next)}
          busy={isUpdating("auto_detect_meetings")}
          label={t("listen.settings.auto_detect_meetings.title")}
        />
      </div>
    </KiwordSettingsGroup>
  );
};
