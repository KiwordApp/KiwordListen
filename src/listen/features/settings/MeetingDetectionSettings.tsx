import React from "react";
import { useTranslation } from "react-i18next";
import { ToggleSwitch } from "@/components/ui/ToggleSwitch";
import { useSettings } from "@/hooks/useSettings";
import { KiwordSettingsGroup } from "@listen/ui/components/KiwordSettingsGroup";

// FR12: automatic meeting detection toggle. Off stops the monitor entirely
// (no prompts, no end hints) on the next poll; the Meeting picker filter is
// independent and always applies.
export const MeetingDetectionSettings: React.FC = () => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  const enabled = getSetting("auto_detect_meetings") ?? true;

  return (
    <KiwordSettingsGroup title={t("listen.settings.meeting.title")}>
      <ToggleSwitch
        checked={enabled}
        onChange={(next) => updateSetting("auto_detect_meetings", next)}
        isUpdating={isUpdating("auto_detect_meetings")}
        label={t("listen.settings.auto_detect_meetings.title")}
        description={t("listen.settings.auto_detect_meetings.description")}
        descriptionMode="inline"
        grouped={true}
      />
    </KiwordSettingsGroup>
  );
};
