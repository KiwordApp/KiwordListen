// Speakers of one finished meeting (voice attribution `on` mode): the voice clusters
// the transcript was split into. A cluster can be named, which links it to a person so
// the name shows in every meeting of that person, or merged into another cluster when
// the engine split one person in two.

import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Merge, Pencil } from "lucide-react";
import { commands, events } from "@/bindings";
import type { MeetingSpeaker } from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { Modal } from "@listen/ui/components/Modal";

type Dialog =
  | { kind: "rename"; target: MeetingSpeaker; name: string }
  | { kind: "merge"; target: MeetingSpeaker; into: string };

const FIELD_CLASS =
  "mt-1 h-9 w-full rounded-kw-md border border-kw-border bg-kw-bg-page px-3 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500";

export function MeetingSpeakers({
  meetingId,
  onChanged,
}: {
  meetingId: number;
  onChanged: () => void;
}) {
  const { t } = useTranslation();
  const [speakers, setSpeakers] = useState<MeetingSpeaker[]>([]);
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const [error, setError] = useState<string | null>(null);
  const onChangedRef = useRef(onChanged);
  onChangedRef.current = onChanged;

  const load = useCallback(async () => {
    const res = await commands.listenListMeetingSpeakers(meetingId);
    if (res.status === "ok") setSpeakers(res.data);
  }, [meetingId]);

  useEffect(() => {
    void load();
  }, [load]);

  // Edits from here, the Speakers page or a running session all arrive as this
  // event: refresh the chips and let the parent reload the transcript names.
  useEffect(() => {
    const unlisten = events.listenSpeakersChangedEvent.listen((event) => {
      if (event.payload.meeting_id !== meetingId) return;
      void load();
      onChangedRef.current();
    });
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, [meetingId, load]);

  const submit = async () => {
    if (dialog === null) return;
    const res =
      dialog.kind === "rename"
        ? await commands.listenRenameMeetingSpeaker(
            meetingId,
            dialog.target.cluster_key,
            dialog.name.trim(),
          )
        : await commands.listenMergeMeetingSpeakers(
            meetingId,
            dialog.target.cluster_key,
            dialog.into,
          );
    setDialog(null);
    if (res.status === "error") {
      setError(`${t("listen.history.speakers.error")} (${res.error})`);
      return;
    }
    setError(null);
  };

  const startMerge = (target: MeetingSpeaker) => {
    const other = speakers.find((s) => s.cluster_key !== target.cluster_key);
    if (other) setDialog({ kind: "merge", target, into: other.cluster_key });
  };

  if (speakers.length === 0) return null;
  const mergeTargets =
    dialog === null
      ? []
      : speakers.filter((s) => s.cluster_key !== dialog.target.cluster_key);
  const dialogTitle = t(
    dialog?.kind === "merge"
      ? "listen.history.speakers.merge"
      : "listen.history.speakers.rename",
  );

  return (
    <div className="mx-auto mb-4 max-w-3xl">
      <KiwordCard className="p-4">
        <h3 className="text-sm font-medium text-kw-text-primary">
          {t("listen.history.speakers.title")}
        </h3>
        <p className="mt-1 text-xs text-kw-text-secondary">
          {t("listen.history.speakers.hint")}
        </p>
        {error && (
          <p role="alert" className="mt-2 text-xs text-kw-error">
            {error}
          </p>
        )}
        <ul className="mt-3 flex flex-wrap gap-2">
          {speakers.map((speaker) => (
            <li
              key={speaker.cluster_key}
              className="flex items-center gap-1 rounded-kw-full bg-kw-bg-hover py-1 pl-3 pr-1 text-sm text-kw-text-primary"
            >
              <span
                className={
                  speaker.speaker_id === null
                    ? "text-kw-text-secondary"
                    : "font-medium"
                }
              >
                {speaker.display_name}
              </span>
              <KiwordButton
                variant="ghost"
                size="sm"
                className="h-6 w-6 px-0"
                aria-label={t("listen.history.speakers.rename")}
                onClick={() =>
                  setDialog({
                    kind: "rename",
                    target: speaker,
                    name: speaker.speaker_id === null ? "" : speaker.display_name,
                  })
                }
              >
                <Pencil className="h-3.5 w-3.5" aria-hidden="true" />
              </KiwordButton>
              {speakers.length > 1 && (
                <KiwordButton
                  variant="ghost"
                  size="sm"
                  className="h-6 w-6 px-0"
                  aria-label={t("listen.history.speakers.merge")}
                  onClick={() => startMerge(speaker)}
                >
                  <Merge className="h-3.5 w-3.5" aria-hidden="true" />
                </KiwordButton>
              )}
            </li>
          ))}
        </ul>
      </KiwordCard>

      <Modal
        isOpen={dialog !== null}
        label={dialogTitle}
        onClose={() => setDialog(null)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {dialogTitle}
          </h3>
          {dialog?.kind === "rename" && (
            <>
              <label
                htmlFor="listen-meeting-speaker-name"
                className="mt-4 block text-sm text-kw-text-secondary"
              >
                {t("listen.speakers.nameLabel")}
              </label>
              <input
                id="listen-meeting-speaker-name"
                type="text"
                value={dialog.name}
                onChange={(e) => setDialog({ ...dialog, name: e.target.value })}
                placeholder={t("listen.speakers.namePlaceholder")}
                autoFocus
                className={FIELD_CLASS}
              />
            </>
          )}
          {dialog?.kind === "merge" && (
            <>
              <p className="mt-2 text-sm text-kw-text-secondary">
                {t("listen.history.speakers.mergeBody", {
                  name: dialog.target.display_name,
                })}
              </p>
              <label
                htmlFor="listen-meeting-speaker-into"
                className="mt-4 block text-sm text-kw-text-secondary"
              >
                {t("listen.history.speakers.mergeLabel")}
              </label>
              <select
                id="listen-meeting-speaker-into"
                value={dialog.into}
                onChange={(e) => setDialog({ ...dialog, into: e.target.value })}
                className={FIELD_CLASS}
              >
                {mergeTargets.map((s) => (
                  <option key={s.cluster_key} value={s.cluster_key}>
                    {s.display_name}
                  </option>
                ))}
              </select>
            </>
          )}
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton variant="outline" onClick={() => setDialog(null)}>
              {t("listen.speakers.cancel")}
            </KiwordButton>
            <KiwordButton
              variant={dialog?.kind === "merge" ? "danger" : "default"}
              onClick={() => void submit()}
              disabled={dialog?.kind === "rename" && dialog.name.trim().length === 0}
            >
              {t(
                dialog?.kind === "merge"
                  ? "listen.history.speakers.mergeAction"
                  : "listen.speakers.renameAction",
              )}
            </KiwordButton>
          </div>
        </div>
      </Modal>
    </div>
  );
}
