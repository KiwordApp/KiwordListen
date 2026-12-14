// Speakers module (FR-12): local speaker directory with create, rename and
// delete, all behind the ContactProvider abstraction. Deleting a speaker
// re-attributes their segments to the Unknown Speaker (P4), so refreshing
// the list afterwards is all the UI needs to do.

import { useCallback, useState } from "react";
import { useTranslation } from "react-i18next";
import { Mail, Pencil, Trash2, UserPlus, X } from "lucide-react";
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
  | { kind: "email"; target: ContactEntry; email: string }
  | { kind: "delete"; target: ContactEntry };

const FIELD_CLASS =
  "mt-1 h-9 w-full rounded-kw-md border border-kw-border bg-kw-bg-page px-3 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500";

function SpeakerList({
  speakers,
  onRename,
  onDelete,
  onToggleShared,
  onToggleSelf,
  onAddEmail,
  onRemoveEmail,
}: {
  speakers: ContactEntry[] | null;
  onRename: (speaker: ContactEntry) => void;
  onDelete: (speaker: ContactEntry) => void;
  onToggleShared: (speaker: ContactEntry) => void;
  onToggleSelf: (speaker: ContactEntry) => void;
  onAddEmail: (speaker: ContactEntry) => void;
  onRemoveEmail: (speaker: ContactEntry, email: string) => void;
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
              {(speaker.kind === "shared" || speaker.is_self) && (
                <span className="mt-1 flex flex-wrap gap-1">
                  {speaker.kind === "shared" && (
                    <span className="rounded-kw-full bg-kw-primary-500/10 px-2 text-xs text-kw-primary-500">
                      {t("listen.speakers.sharedBadge")}
                    </span>
                  )}
                  {speaker.is_self && (
                    <span className="rounded-kw-full bg-kw-primary-500/10 px-2 text-xs text-kw-primary-500">
                      {t("listen.speakers.selfBadge")}
                    </span>
                  )}
                </span>
              )}
              {!isUnknown && speaker.emails.length > 0 && (
                <span className="mt-1 flex flex-wrap gap-1">
                  {speaker.emails.map((email) => (
                    <span
                      key={email}
                      className="flex items-center gap-1 rounded-kw-full bg-kw-bg-page px-2 py-0.5 text-xs text-kw-text-secondary"
                    >
                      {email}
                      <button
                        type="button"
                        onClick={() => onRemoveEmail(speaker, email)}
                        aria-label={t("listen.speakers.removeEmail")}
                        className="rounded-kw-full text-kw-text-secondary hover:text-kw-error"
                      >
                        <X className="h-3 w-3" aria-hidden="true" />
                      </button>
                    </span>
                  ))}
                </span>
              )}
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
                  size="sm"
                  onClick={() => onToggleShared(speaker)}
                  className="shrink-0"
                >
                  {speaker.kind === "shared"
                    ? t("listen.speakers.unmarkShared")
                    : t("listen.speakers.markShared")}
                </KiwordButton>
                <KiwordButton
                  variant="ghost"
                  size="sm"
                  onClick={() => onToggleSelf(speaker)}
                  className="shrink-0"
                >
                  {speaker.is_self
                    ? t("listen.speakers.unmarkSelf")
                    : t("listen.speakers.markSelf")}
                </KiwordButton>
                <KiwordButton
                  variant="ghost"
                  size="icon"
                  onClick={() => onAddEmail(speaker)}
                  aria-label={t("listen.speakers.addEmail")}
                  className="shrink-0"
                >
                  <Mail className="h-4 w-4" aria-hidden="true" />
                </KiwordButton>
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
          : dialog.kind === "email"
            ? await commands.addListenPersonEmail(dialog.target.id, dialog.email.trim())
            : await commands.deleteListenSpeaker(dialog.target.id);
    setDialog(null);
    if (res.status === "error") {
      const failureKey =
        dialog.kind === "create"
          ? "listen.speakers.createError"
          : dialog.kind === "rename"
            ? "listen.speakers.renameError"
            : dialog.kind === "email"
              ? "listen.speakers.emailError"
              : "listen.speakers.loadError";
      setError(`${t(failureKey)} (${res.error})`);
      return;
    }
    void refresh();
  };

  // Marking a person as a shared account (or back) stops the automatic naming
  // from offering them as a cluster's name (D3); the backend re-emits the
  // affected meetings so we only refresh the list here.
  const toggleShared = async (speaker: ContactEntry) => {
    const res = await commands.setListenPersonKind(
      speaker.id,
      speaker.kind === "shared" ? "person" : "shared",
    );
    if (res.status === "error") {
      setError(`${t("listen.speakers.markError")} (${res.error})`);
      return;
    }
    void refresh();
  };

  // Only one person can be the local user; passing null clears the mark.
  const toggleSelf = async (speaker: ContactEntry) => {
    const res = await commands.setListenPersonSelf(speaker.is_self ? null : speaker.id);
    if (res.status === "error") {
      setError(`${t("listen.speakers.markError")} (${res.error})`);
      return;
    }
    void refresh();
  };

  // Emails are only ever added or removed by hand (D4); the backend never
  // touches them while a meeting runs.
  const removeEmail = async (speaker: ContactEntry, email: string) => {
    const res = await commands.removeListenPersonEmail(speaker.id, email);
    if (res.status === "error") {
      setError(`${t("listen.speakers.emailError")} (${res.error})`);
      return;
    }
    void refresh();
  };

  const editing = dialog?.kind === "create" || dialog?.kind === "rename";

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
          onToggleShared={(target) => void toggleShared(target)}
          onToggleSelf={(target) => void toggleSelf(target)}
          onAddEmail={(target) => setDialog({ kind: "email", target, email: "" })}
          onRemoveEmail={(target, email) => void removeEmail(target, email)}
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
              setDialog((d) =>
                d && (d.kind === "create" || d.kind === "rename")
                  ? { ...d, name: e.target.value }
                  : d,
              )
            }
            placeholder={t("listen.speakers.namePlaceholder")}
            autoFocus
            className={FIELD_CLASS}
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

      <Modal
        isOpen={dialog?.kind === "email"}
        label={t("listen.speakers.emailTitle")}
        onClose={() => setDialog(null)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.speakers.emailTitle")}
          </h3>
          <label
            htmlFor="listen-speaker-email"
            className="mt-4 block text-sm text-kw-text-secondary"
          >
            {t("listen.speakers.emailLabel")}
          </label>
          <input
            id="listen-speaker-email"
            type="email"
            value={dialog?.kind === "email" ? dialog.email : ""}
            onChange={(e) =>
              setDialog((d) => (d && d.kind === "email" ? { ...d, email: e.target.value } : d))
            }
            placeholder={t("listen.speakers.emailPlaceholder")}
            autoFocus
            className={FIELD_CLASS}
          />
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton variant="outline" onClick={() => setDialog(null)}>
              {t("listen.speakers.cancel")}
            </KiwordButton>
            <KiwordButton
              onClick={() => void submit()}
              disabled={dialog?.kind !== "email" || dialog.email.trim().length === 0}
            >
              {t("listen.speakers.emailAction")}
            </KiwordButton>
          </div>
        </div>
      </Modal>
    </div>
  );
}
