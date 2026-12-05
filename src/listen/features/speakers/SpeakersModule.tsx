// Speakers module (FR-12): local speaker directory with create, rename and
// delete, all behind the ContactProvider abstraction. Deleting a speaker
// re-attributes their segments to the Unknown Speaker (P4), so refreshing
// the list afterwards is all the UI needs to do.

import { useCallback, useState } from "react";
import { useTranslation } from "react-i18next";
import { Pencil, Trash2, UserPlus } from "lucide-react";
import { commands } from "@/bindings";
import type { ContactEntry } from "@/bindings";
import { Modal } from "@listen/ui/components/Modal";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";

// Storage owns this row (P4); it is displayed but never editable.
const UNKNOWN_SPEAKER = "Unknown Speaker";

type Dialog =
  | { kind: "create"; name: string }
  | { kind: "rename"; target: ContactEntry; name: string }
  | { kind: "delete"; target: ContactEntry };

function SpeakerList({
  speakers,
  onRename,
  onDelete,
}: {
  speakers: ContactEntry[] | null;
  onRename: (speaker: ContactEntry) => void;
  onDelete: (speaker: ContactEntry) => void;
}) {
  const { t } = useTranslation();
  if (speakers === null) return null;
  if (speakers.length === 0) {
    return (
      <p className="py-16 text-center text-sm text-kw-text-secondary">
        {t("listen.speakers.empty")}
      </p>
    );
  }
  return (
    <div className="mx-auto flex max-w-3xl flex-col gap-3">
      {speakers.map((speaker) => {
        const isUnknown = speaker.name === UNKNOWN_SPEAKER;
        return (
          <KiwordCard key={speaker.id} className="flex items-center gap-2 p-2">
            <div className="min-w-0 flex-1 px-3 py-2">
              <span className="block truncate text-sm font-medium text-kw-text-primary">
                {isUnknown ? t("listen.speakers.unknownSpeaker") : speaker.name}
              </span>
              {isUnknown && (
                <span className="text-xs text-kw-text-secondary">
                  {t("listen.speakers.unknownHint")}
                </span>
              )}
            </div>
            {!isUnknown && (
              <>
                <KiwordButton
                  variant="ghost"
                  size="icon"
                  onClick={() => onRename(speaker)}
                  aria-label={t("listen.speakers.rename")}
                  className="shrink-0"
                >
                  <Pencil className="h-4 w-4" aria-hidden="true" />
                </KiwordButton>
                <KiwordButton
                  variant="ghost"
                  size="icon"
                  onClick={() => onDelete(speaker)}
                  aria-label={t("listen.speakers.delete")}
                  className="shrink-0"
                >
                  <Trash2 className="h-4 w-4" aria-hidden="true" />
                </KiwordButton>
              </>
            )}
          </KiwordCard>
        );
      })}
    </div>
  );
}

export function SpeakersModule() {
  const { t } = useTranslation();
  const [speakers, setSpeakers] = useState<ContactEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [dialog, setDialog] = useState<Dialog | null>(null);

  const refresh = useCallback(async () => {
    const res = await commands.listListenSpeakers();
    if (res.status === "error") {
      setError(`${t("listen.speakers.loadError")} (${res.error})`);
      setSpeakers([]);
      return;
    }
    setError(null);
    setSpeakers(res.data);
  }, [t]);

  void refresh();

  const submit = async () => {
    if (dialog === null) return;
    const res =
      dialog.kind === "create"
        ? await commands.createListenSpeaker(dialog.name.trim())
        : dialog.kind === "rename"
          ? await commands.renameListenSpeaker(dialog.target.id, dialog.name.trim())
          : await commands.deleteListenSpeaker(dialog.target.id);
    setDialog(null);
    if (res.status === "error") {
      const failureKey =
        dialog.kind === "create"
          ? "listen.speakers.createError"
          : dialog.kind === "rename"
            ? "listen.speakers.renameError"
            : "listen.speakers.loadError";
      setError(`${t(failureKey)} (${res.error})`);
      return;
    }
    void refresh();
  };

  const editing = dialog !== null && dialog.kind !== "delete";

  return (
    <div className="flex h-full flex-col">
      <header className="flex shrink-0 items-center gap-3 border-b border-kw-border bg-kw-bg-card px-6 py-4">
        <h2 className="font-kw-display text-lg font-semibold text-kw-text-primary">
          {t("listen.app.nav.speakers")}
        </h2>
        <KiwordButton
          className="ml-auto"
          onClick={() => setDialog({ kind: "create", name: "" })}
        >
          <UserPlus className="h-4 w-4" aria-hidden="true" />
          {t("listen.speakers.add")}
        </KiwordButton>
      </header>

      <div className="flex-1 overflow-y-auto p-6">
        {error && (
          <p
            role="alert"
            className="mx-auto mb-4 max-w-3xl rounded-kw-md bg-kw-error/10 p-3 text-sm text-kw-error"
          >
            {error}
          </p>
        )}
        <SpeakerList
          speakers={speakers}
          onRename={(target) => setDialog({ kind: "rename", target, name: target.name })}
          onDelete={(target) => setDialog({ kind: "delete", target })}
        />
      </div>

      <Modal
        isOpen={editing}
        label={t(dialog?.kind === "rename" ? "listen.speakers.rename" : "listen.speakers.add")}
        onClose={() => setDialog(null)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {dialog?.kind === "rename"
              ? t("listen.speakers.rename")
              : t("listen.speakers.add")}
          </h3>
          <label
            htmlFor="listen-speaker-name"
            className="mt-4 block text-sm text-kw-text-secondary"
          >
            {t("listen.speakers.nameLabel")}
          </label>
          <input
            id="listen-speaker-name"
            type="text"
            value={
              dialog?.kind === "create" || dialog?.kind === "rename"
                ? dialog.name
                : ""
            }
            onChange={(e) =>
              setDialog((d) => (d && d.kind !== "delete" ? { ...d, name: e.target.value } : d))
            }
            placeholder={t("listen.speakers.namePlaceholder")}
            autoFocus
            className="mt-1 h-9 w-full rounded-kw-md border border-kw-border bg-kw-bg-page px-3 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500"
          />
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton variant="outline" onClick={() => setDialog(null)}>
              {t("listen.speakers.cancel")}
            </KiwordButton>
            <KiwordButton
              onClick={() => void submit()}
              disabled={
                (dialog?.kind === "create" || dialog?.kind === "rename") &&
                dialog.name.trim().length === 0
              }
            >
              {dialog?.kind === "rename"
                ? t("listen.speakers.renameAction")
                : t("listen.speakers.createAction")}
            </KiwordButton>
          </div>
        </div>
      </Modal>

      <Modal
        isOpen={dialog?.kind === "delete"}
        label={t("listen.speakers.deleteConfirmTitle")}
        onClose={() => setDialog(null)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.speakers.deleteConfirmTitle")}
          </h3>
          <p className="mt-2 text-sm text-kw-text-secondary">
            {t("listen.speakers.deleteConfirmBody", {
              name: dialog?.kind === "delete" ? dialog.target.name : "",
            })}
          </p>
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton variant="outline" onClick={() => setDialog(null)}>
              {t("listen.speakers.cancel")}
            </KiwordButton>
            <KiwordButton variant="danger" onClick={() => void submit()}>
              {t("listen.speakers.deleteConfirmAction")}
            </KiwordButton>
          </div>
        </div>
      </Modal>
    </div>
  );
}
