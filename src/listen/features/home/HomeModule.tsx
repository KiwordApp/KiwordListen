// Home page (default landing): currently hosts the custom-vocabulary
// (dictionary) editor that helps supported models recognise names and
// domain-specific terms. The editor was moved here from Settings → Advanced
// so the dictionary is reachable without digging into settings; the underlying
// `custom_words` setting and the recognition pipeline are unchanged.

import { useState } from "react";
import { useTranslation } from "react-i18next";
import { X } from "lucide-react";
import { useSettings } from "@/hooks/useSettings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";

const MAX_WORD_LENGTH = 50;

const FIELD_CLASS =
  "h-9 min-w-0 flex-1 rounded-kw-md border border-kw-border bg-kw-bg-page px-3 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500 disabled:opacity-50";

// Strip characters that are unsafe to feed the model prompt and collapse
// whitespace; mirrors the upstream CustomWords component.
const normalizeCustomWord = (word: string) =>
  word.replace(/[<>"']/g, "").replace(/\s+/g, " ").trim();

export function HomeModule() {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  const [newWord, setNewWord] = useState("");
  const [error, setError] = useState<string | null>(null);

  const customWords = getSetting("custom_words") ?? [];
  const normalizedWord = normalizeCustomWord(newWord);
  const saving = isUpdating("custom_words");

  const addWord = () => {
    if (!normalizedWord || normalizedWord.length > MAX_WORD_LENGTH) return;
    if (customWords.includes(normalizedWord)) {
      setError(
        t("settings.advanced.customWords.duplicate", { word: normalizedWord }),
      );
      return;
    }
    setError(null);
    setNewWord("");
    void updateSetting("custom_words", [...customWords, normalizedWord]);
  };

  const removeWord = (word: string) => {
    setError(null);
    void updateSetting(
      "custom_words",
      customWords.filter((existing) => existing !== word),
    );
  };

  return (
    <div className="flex h-full flex-col">
      <header className="flex shrink-0 items-center gap-3 border-b border-kw-border bg-kw-bg-card px-6 py-4">
        <h2 className="font-kw-display text-lg font-semibold text-kw-text-primary">
          {t("listen.app.nav.home")}
        </h2>
      </header>

      <div className="flex-1 overflow-y-auto p-6">
        <div className="mx-auto flex max-w-3xl flex-col gap-4">
          <KiwordCard className="p-4">
            <h3 className="text-sm font-medium text-kw-text-primary">
              {t("settings.advanced.customWords.title")}
            </h3>
            <p className="mt-1 text-xs text-kw-text-secondary">
              {t("settings.advanced.customWords.description")}
            </p>
            <div className="mt-3 flex items-center gap-2">
              <input
                type="text"
                value={newWord}
                onChange={(e) => setNewWord(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    addWord();
                  }
                }}
                placeholder={t("settings.advanced.customWords.placeholder")}
                aria-label={t("settings.advanced.customWords.placeholder")}
                disabled={saving}
                className={FIELD_CLASS}
              />
              <KiwordButton
                onClick={addWord}
                disabled={
                  !normalizedWord ||
                  normalizedWord.length > MAX_WORD_LENGTH ||
                  saving
                }
              >
                {t("settings.advanced.customWords.add")}
              </KiwordButton>
            </div>
            {error && (
              <p role="alert" className="mt-2 text-xs text-kw-error">
                {error}
              </p>
            )}
            {customWords.length > 0 && (
              <div className="mt-3 flex flex-wrap gap-1">
                {customWords.map((word) => (
                  <span
                    key={word}
                    className="flex items-center gap-1 rounded-kw-full bg-kw-bg-page px-2 py-0.5 text-xs text-kw-text-primary"
                  >
                    {word}
                    <button
                      type="button"
                      onClick={() => removeWord(word)}
                      disabled={saving}
                      aria-label={t("settings.advanced.customWords.remove", {
                        word,
                      })}
                      className="rounded-kw-full text-kw-text-secondary hover:text-kw-error disabled:opacity-50"
                    >
                      <X className="h-3 w-3" aria-hidden="true" />
                    </button>
                  </span>
                ))}
              </div>
            )}
          </KiwordCard>
        </div>
      </div>
    </div>
  );
}
