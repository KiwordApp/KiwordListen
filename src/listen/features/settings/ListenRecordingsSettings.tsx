import React from "react";
import { useTranslation } from "react-i18next";
import { Dropdown } from "@/components/ui/Dropdown";
import { SettingContainer } from "@/components/ui/SettingContainer";
import { ToggleSwitch } from "@/components/ui/ToggleSwitch";
import { useSettings } from "@/hooks/useSettings";
import { KiwordSettingsGroup } from "@listen/ui/components/KiwordSettingsGroup";

// Recording control (D9): a master switch for saving a session's audio and a
// retention window that prunes older recordings at startup. "Unlimited" is
// persisted as `null`; every other choice is a positive day count.
const RETENTION_DAYS: number[] = [7, 30, 90, 365];

export const ListenRecordingsSettings: React.FC = () => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  const enabled = getSetting("save_recordings") ?? true;
  const retention = getSetting("retention_days") ?? null;

  const options = [
    {
      value: "unlimited",
      label: t("listen.settings.recordings.retention.unlimited"),
    },
    ...RETENTION_DAYS.map((days) => ({
      value: String(days),
      label: t("listen.settings.recordings.retention.days", { count: days }),
    })),
  ];

  return (
    <KiwordSettingsGroup title={t("listen.settings.recordings.group")}>
      <ToggleSwitch
        checked={enabled}
        onChange={(next) => updateSetting("save_recordings", next)}
        isUpdating={isUpdating("save_recordings")}
        label={t("listen.settings.recordings.save.title")}
        description={t("listen.settings.recordings.save.description")}
        descriptionMode="inline"
        grouped={true}
      />
      <SettingContainer
        title={t("listen.settings.recordings.retention.title")}
        description={t("listen.settings.recordings.retention.description")}
        descriptionMode="inline"
        grouped={true}
      >
        <Dropdown
          options={options}
          selectedValue={retention === null ? "unlimited" : String(retention)}
          onSelect={(value) =>
            updateSetting(
              "retention_days",
              value === "unlimited" ? null : Number(value),
            )
          }
          disabled={isUpdating("retention_days")}
        />
      </SettingContainer>
    </KiwordSettingsGroup>
  );
};
