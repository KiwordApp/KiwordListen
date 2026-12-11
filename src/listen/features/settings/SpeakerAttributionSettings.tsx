import React from "react";
import { useTranslation } from "react-i18next";
import type { SpeakerAttributionMode } from "@/bindings";
import { Dropdown } from "@/components/ui/Dropdown";
import { SettingContainer } from "@/components/ui/SettingContainer";
import { useSettings } from "@/hooks/useSettings";
import { KiwordSettingsGroup } from "@listen/ui/components/KiwordSettingsGroup";

const MODES: SpeakerAttributionMode[] = ["off", "shadow", "on"];

// Voice-based speaker labels for remote participants. `shadow` runs the analysis
// and only logs it; `on` stores "Speaker N" labels in new meetings.
export const SpeakerAttributionSettings: React.FC = () => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  const mode = getSetting("speaker_attribution_mode") ?? "shadow";
  const options = MODES.map((value) => ({
    value,
    label: t(`listen.settings.speaker_attribution.options.${value}`),
  }));

  return (
    <KiwordSettingsGroup title={t("listen.settings.speaker_attribution.group")}>
      <SettingContainer
        title={t("listen.settings.speaker_attribution.title")}
        description={t("listen.settings.speaker_attribution.description")}
        descriptionMode="inline"
        grouped={true}
      >
        <Dropdown
          options={options}
          selectedValue={mode}
          onSelect={(value) =>
            updateSetting(
              "speaker_attribution_mode",
              value as SpeakerAttributionMode,
            )
          }
          disabled={isUpdating("speaker_attribution_mode")}
        />
      </SettingContainer>
    </KiwordSettingsGroup>
  );
};
