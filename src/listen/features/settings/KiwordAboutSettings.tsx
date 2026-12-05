import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { getVersion } from "@tauri-apps/api/app";
import { openUrl } from "@tauri-apps/plugin-opener";
import { SettingsGroup } from "@/components/ui/SettingsGroup";
import { SettingContainer } from "@/components/ui/SettingContainer";
import { AppDataDirectory } from "@/components/settings/AppDataDirectory";
import { AppLanguageSelector } from "@/components/settings/AppLanguageSelector";
import { ShowWhatsNewOnUpdate } from "@/components/settings/ShowWhatsNewOnUpdate";
import { ThemeSelector } from "@/components/settings/ThemeSelector";
import { LogDirectory } from "@/components/settings/debug";
import { KiwordButton } from "@listen/ui/components/KiwordButton";

// kiword-branded endpoints; Handy itself is credited in the acknowledgments
// group below (FR-5/6/7).
const DONATE_URL = "https://www.creem.io/payment/prod_6A7egNKQORl6kA6X4kdUu7";
const SOURCE_CODE_URL = "https://github.com/KiwordApp/KiwordListen";

// Listen's About page: mirrors the structure of Handy's AboutSettings but
// swaps in kiword branding for the page-level content (donation, source code,
// acknowledgments). Upstream widgets (language/theme/version/directories) are
// reused as-is; their colors come from the kiword-legacy-override wrapper.
export function KiwordAboutSettings() {
  const { t } = useTranslation();
  const [version, setVersion] = useState("");

  useEffect(() => {
    getVersion()
      .then(setVersion)
      .catch((error: unknown) => {
        console.error("Failed to get app version:", error);
      });
  }, []);

  return (
    <div className="mx-auto w-full max-w-3xl space-y-6">
      <SettingsGroup title={t("settings.about.title")}>
        <AppLanguageSelector descriptionMode="tooltip" grouped={true} />
        <ThemeSelector descriptionMode="tooltip" grouped={true} />
        <SettingContainer
          title={t("listen.settings.about.version.title")}
          description={t("listen.settings.about.version.description")}
          grouped={true}
        >
          {/* eslint-disable-next-line i18next/no-literal-string */}
          <span className="text-sm font-mono">v{version}</span>
        </SettingContainer>

        <ShowWhatsNewOnUpdate descriptionMode="tooltip" grouped={true} />

        <SettingContainer
          title={t("listen.settings.about.supportDevelopment.title")}
          description={t(
            "listen.settings.about.supportDevelopment.description",
          )}
          grouped={true}
        >
          <KiwordButton
            variant="default"
            size="sm"
            onClick={() => openUrl(DONATE_URL)}
          >
            {t("listen.settings.about.supportDevelopment.button")}
          </KiwordButton>
        </SettingContainer>

        <SettingContainer
          title={t("listen.settings.about.sourceCode.title")}
          description={t("listen.settings.about.sourceCode.description")}
          grouped={true}
        >
          <KiwordButton
            variant="secondary"
            size="sm"
            onClick={() => openUrl(SOURCE_CODE_URL)}
          >
            {t("listen.settings.about.sourceCode.button")}
          </KiwordButton>
        </SettingContainer>

        <AppDataDirectory descriptionMode="tooltip" grouped={true} />
        <LogDirectory grouped={true} />
      </SettingsGroup>

      <SettingsGroup title={t("settings.about.acknowledgments.title")}>
        <SettingContainer
          title={t("listen.settings.about.acknowledgments.handy.title")}
          description={t(
            "listen.settings.about.acknowledgments.handy.description",
          )}
          grouped={true}
          layout="stacked"
        >
          <div className="text-sm text-mid-gray">
            {t("listen.settings.about.acknowledgments.handy.details")}
          </div>
        </SettingContainer>

        <SettingContainer
          title={t("settings.about.acknowledgments.ggml.title")}
          description={t("settings.about.acknowledgments.ggml.description")}
          grouped={true}
          layout="stacked"
        >
          <div className="text-sm text-mid-gray">
            {t("listen.settings.about.acknowledgments.ggml.details")}
          </div>
        </SettingContainer>
      </SettingsGroup>
    </div>
  );
}
