import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ListenCorrectionBackend } from "@/bindings";
import { ModelSelect } from "@/components/settings/PostProcessingSettingsApi/ModelSelect";
import type { ModelOption } from "@/components/settings/PostProcessingSettingsApi/types";
import { Dropdown } from "@/components/ui/Dropdown";
import { SettingContainer } from "@/components/ui/SettingContainer";
import { useSettings } from "@/hooks/useSettings";
import {
  availableAgents,
  loadCatalog,
  useAgentChat,
} from "@listen/features/agent-chat/agentChatStore";
import { CustomWordsCard } from "@listen/features/meeting/CustomWords";
import { KiwordSettingsGroup } from "@listen/ui/components/KiwordSettingsGroup";
import { KiwordSwitch } from "@listen/ui/components/KiwordSwitch";

const BACKENDS: ListenCorrectionBackend[] = ["agent", "byok"];
const BATCH_LINE_COUNTS = [1, 2, 3, 4, 5, 6, 7, 8];

// Paragraph correction settings (openspec: add-listen-paragraph-correction,
// task 4.2). The pipeline snapshots these fields when a session starts, so a
// change only affects later sessions — the timing note below says so. The
// agent backend runs the CLI with its default model, so only the BYOK
// backend exposes a model picker (`listen_correction_models[providerId]`).
export const ParagraphCorrectionSettings: React.FC = () => {
  const { t } = useTranslation();
  const {
    getSetting,
    updateSetting,
    isUpdating,
    fetchPostProcessModels,
  } = useSettings();
  const { catalog, catalogStatus } = useAgentChat();

  const enabled = getSetting("listen_correction_enabled") ?? false;
  const backend = getSetting("listen_correction_backend") ?? "agent";
  const agentId = getSetting("listen_correction_agent_id") ?? "claude";
  const providerId = getSetting("listen_correction_provider_id") ?? "openai";
  const correctionModels = getSetting("listen_correction_models") ?? {};
  const prompts = getSetting("listen_correction_prompts") ?? [];
  const selectedPromptId =
    getSetting("listen_correction_selected_prompt_id") ?? null;
  const batchLines = getSetting("listen_correction_batch_lines") ?? 5;
  const providers = getSetting("post_process_providers") ?? [];

  const [byokModels, setByokModels] = useState<ModelOption[]>([]);

  useEffect(() => {
    if (catalogStatus === "idle") void loadCatalog();
  }, [catalogStatus]);

  useEffect(() => {
    if (backend !== "byok") return;
    let cancelled = false;
    // Reuse the post-processing model catalog; a stored value not in the
    // fetched list stays selectable through the creatable input.
    fetchPostProcessModels(providerId)
      .then((models) => {
        if (!cancelled) {
          setByokModels(
            models.map((model) => ({ value: model, label: model })),
          );
        }
      })
      .catch(() => {
        if (!cancelled) setByokModels([]);
      });
    return () => {
      cancelled = true;
    };
  }, [backend, providerId, fetchPostProcessModels]);

  const setCorrectionModel = (model: string) =>
    updateSetting("listen_correction_models", {
      ...correctionModels,
      [providerId]: model,
    });

  return (
    <KiwordSettingsGroup
      title={t("listen.settings.paragraph_correction.group")}
    >
      <div className="flex items-center justify-between gap-4 px-4 py-4">
        <div className="min-w-0">
          <h3 className="text-sm font-medium text-kw-text-primary">
            {t("listen.settings.paragraph_correction.enable.title")}
          </h3>
          <p className="mt-0.5 text-xs text-kw-text-secondary">
            {t("listen.settings.paragraph_correction.enable.description")}
          </p>
        </div>
        <KiwordSwitch
          checked={enabled}
          onChange={(next) => updateSetting("listen_correction_enabled", next)}
          busy={isUpdating("listen_correction_enabled")}
          label={t("listen.settings.paragraph_correction.enable.title")}
        />
      </div>

      {enabled && (
        <>
          <SettingContainer
            title={t("listen.settings.paragraph_correction.backend.title")}
            description={t("listen.settings.paragraph_correction.backend.description")}
            descriptionMode="inline"
            grouped={true}
          >
            <Dropdown
              options={BACKENDS.map((value) => ({
                value,
                label: t(
                  `listen.settings.paragraph_correction.backend.options.${value}`,
                ),
              }))}
              selectedValue={backend}
              onSelect={(value) =>
                updateSetting(
                  "listen_correction_backend",
                  value as ListenCorrectionBackend,
                )
              }
              disabled={isUpdating("listen_correction_backend")}
            />
          </SettingContainer>

          {backend === "agent" ? (
            <SettingContainer
              title={t("listen.settings.paragraph_correction.agent.title")}
              description={t("listen.settings.paragraph_correction.agent.description")}
              descriptionMode="inline"
              grouped={true}
            >
              <Dropdown
                options={availableAgents(catalog).map((item) => ({
                  value: item.entry.id,
                  label: item.entry.displayName,
                }))}
                selectedValue={agentId}
                onSelect={(value) =>
                  updateSetting("listen_correction_agent_id", value)
                }
                disabled={isUpdating("listen_correction_agent_id")}
                placeholder={t(
                  "listen.settings.paragraph_correction.agent.placeholder",
                )}
              />
            </SettingContainer>
          ) : (
            <>
              <SettingContainer
                title={t("listen.settings.paragraph_correction.provider.title")}
                description={t(
                  "listen.settings.paragraph_correction.provider.description",
                )}
                descriptionMode="inline"
                grouped={true}
              >
                <Dropdown
                  options={providers.map((provider) => ({
                    value: provider.id,
                    label: provider.label,
                  }))}
                  selectedValue={providerId}
                  onSelect={(value) =>
                    updateSetting("listen_correction_provider_id", value)
                  }
                  disabled={isUpdating("listen_correction_provider_id")}
                />
              </SettingContainer>
              <SettingContainer
                title={t("listen.settings.paragraph_correction.model.title")}
                description={t("listen.settings.paragraph_correction.model.description")}
                descriptionMode="inline"
                layout="stacked"
                grouped={true}
              >
                <ModelSelect
                  value={correctionModels[providerId] ?? ""}
                  options={byokModels}
                  disabled={isUpdating("listen_correction_models")}
                  placeholder={t(
                    "listen.settings.paragraph_correction.model.placeholder",
                  )}
                  onSelect={setCorrectionModel}
                  onCreate={setCorrectionModel}
                  onBlur={() => {}}
                  className="w-full"
                />
              </SettingContainer>
            </>
          )}

          <SettingContainer
            title={t("listen.settings.paragraph_correction.template.title")}
            description={t("listen.settings.paragraph_correction.template.description")}
            descriptionMode="inline"
            grouped={true}
          >
            <Dropdown
              options={[
                {
                  value: "",
                  label: t("listen.settings.paragraph_correction.template.default"),
                },
                ...prompts.map((prompt) => ({
                  value: prompt.id,
                  label: prompt.name,
                })),
              ]}
              selectedValue={selectedPromptId ?? ""}
              onSelect={(value) =>
                updateSetting(
                  "listen_correction_selected_prompt_id",
                  value === "" ? null : value,
                )
              }
              disabled={isUpdating("listen_correction_selected_prompt_id")}
            />
          </SettingContainer>

          <SettingContainer
            title={t("listen.settings.paragraph_correction.batch.title")}
            description={t("listen.settings.paragraph_correction.batch.description")}
            descriptionMode="inline"
            grouped={true}
          >
            <Dropdown
              options={BATCH_LINE_COUNTS.map((count) => ({
                value: String(count),
                label: t("listen.settings.paragraph_correction.batch.option", {
                  count,
                }),
              }))}
              selectedValue={String(batchLines)}
              onSelect={(value) =>
                updateSetting("listen_correction_batch_lines", Number(value))
              }
              disabled={isUpdating("listen_correction_batch_lines")}
            />
          </SettingContainer>

          <p className="px-4 pb-4 text-xs text-kw-text-secondary">
            {t("listen.settings.paragraph_correction.timing")}
          </p>
        </>
      )}

      {/* Dictionary entry (design decision 5): the correction prompts protect
          these words and send them with every request, so expose the existing
          card instead of building a second word-list UI. */}
      <CustomWordsCard />
    </KiwordSettingsGroup>
  );
};
