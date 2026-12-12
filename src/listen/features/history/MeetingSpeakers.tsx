// Speakers of one finished meeting (voice attribution `on` mode): the voice clusters
// the transcript was split into. A cluster can be named (from the roster candidates,
// an existing person or a custom name), which links it to a person so the name shows in
// every meeting of that person, or merged into another cluster when the engine split one
// person in two. A name the app guessed from the Teams mic state is marked and can be
// confirmed with one click.

import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Check, Merge, Pencil } from "lucide-react";
import { commands, events } from "@/bindings";
import type { ContactEntry, MeetingSpeaker, SpeakerCandidate } from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { Modal } from "@listen/ui/components/Modal";

interface RenameDialog {
  kind: "rename";
  target: MeetingSpeaker;
  name: string;
  /** The roster candidate the user picked; kept as an alias when the final name differs. */
  uiaName: string | null;
  candidates: SpeakerCandidate[];
  people: ContactEntry[];
}

type Dialog =
  | RenameDialog
  | { kind: "merge"; target: MeetingSpeaker; into: string };

const FIELD_CLASS =
  "mt-1 h-9 w-full rounded-kw-md border border-kw-border bg-kw-bg-page px-3 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500";

// The row the backend keeps for speech nobody could be assigned to; not a person to pick.
const UNKNOWN_SPEAKER = "Unknown Speaker";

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

  const report = (res: { status: string; error?: unknown }) => {
    if (res.status === "error") {
      setError(`${t("listen.history.speakers.error")} (${String(res.error)})`);
      return;
    }
    setError(null);
  };

  const openRename = (speaker: MeetingSpeaker) => {
    setDialog({
      kind: "rename",
      target: speaker,
      name: speaker.speaker_id === null ? "" : speaker.display_name,
      uiaName: null,
      candidates: [],
      people: [],
    });
    // The lists arrive after the dialog opens; a different dialog by then keeps its own.
    void (async () => {
      const [candidates, people] = await Promise.all([
        commands.listenListSpeakerCandidates(meetingId, speaker.cluster_key),
        commands.listListenSpeakers(),
      ]);
      setDialog((current) =>
        current?.kind === "rename" &&
        current.target.cluster_key === speaker.cluster_key
          ? {
              ...current,
              candidates: candidates.status === "ok" ? candidates.data : [],
              people:
                people.status === "ok"
                  ? people.data.filter((p) => p.name !== UNKNOWN_SPEAKER)
                  : [],
            }
          : current,
      );
    })();
  };

  const submit = async () => {
    if (dialog === null) return;
    const target = dialog;
    setDialog(null);
    if (target.kind === "rename") {
      const name = target.name.trim();
      const uiaName =
        target.uiaName !== null && target.uiaName !== name
          ? target.uiaName
          : null;
      report(
        await commands.listenRenameMeetingSpeaker(
          meetingId,
          target.target.cluster_key,
          name,
          uiaName,
        ),
      );
    } else {
      report(
        await commands.listenMergeMeetingSpeakers(
          meetingId,
          target.target.cluster_key,
          target.into,
        ),
      );
    }
  };

  const confirm = async (speaker: MeetingSpeaker) => {
    report(
      await commands.listenConfirmMeetingSpeaker(
        meetingId,
        speaker.cluster_key,
      ),
    );
  };

  const clear = async (speaker: MeetingSpeaker) => {
    setDialog(null);
    report(
      await commands.listenClearMeetingSpeaker(meetingId, speaker.cluster_key),
    );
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
              {speaker.name_source === "uia" && (
                <>
                  <span
                    className="rounded-kw-full bg-kw-primary-500/10 px-2 text-xs text-kw-primary-500"
                    title={t("listen.history.speakers.autoHint")}
                  >
                    {t("listen.history.speakers.auto")}
                  </span>
                  <KiwordButton
                    variant="ghost"
                    size="sm"
                    className="h-6 w-6 px-0"
                    aria-label={t("listen.history.speakers.confirm")}
                    onClick={() => void confirm(speaker)}
                  >
                    <Check className="h-3.5 w-3.5" aria-hidden="true" />
                  </KiwordButton>
                </>
              )}
              <KiwordButton
                variant="ghost"
                size="sm"
                className="h-6 w-6 px-0"
                aria-label={t("listen.history.speakers.rename")}
                onClick={() => openRename(speaker)}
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
              <p className="mt-4 text-sm text-kw-text-secondary">
                {t("listen.history.speakers.candidates")}
              </p>
              {dialog.candidates.length === 0 ? (
                <p className="mt-1 text-xs text-kw-text-secondary">
                  {t("listen.history.speakers.noCandidates")}
                </p>
              ) : (
                <>
                  <p className="mt-1 text-xs text-kw-text-secondary">
                    {t("listen.history.speakers.candidatesHint")}
                  </p>
                  <ul className="mt-2 flex flex-wrap gap-2">
                    {dialog.candidates.map((candidate) => (
                      <li key={candidate.name}>
                        <KiwordButton
                          variant={
                            dialog.uiaName === candidate.name
                              ? "default"
                              : "outline"
                          }
                          size="sm"
                          onClick={() =>
                            setDialog({
                              ...dialog,
                              name: candidate.name,
                              uiaName: candidate.name,
                            })
                          }
                        >
                          {candidate.name}
                          <span className="ml-2 text-xs opacity-70">
                            {t("listen.history.speakers.coverage", {
                              percent: Math.round(candidate.coverage * 100),
                            })}
                          </span>
                          {candidate.shared && (
                            <span className="ml-2 rounded-kw-full border border-kw-border px-2 text-xs opacity-80">
                              {t("listen.history.speakers.shared")}
                            </span>
                          )}
                        </KiwordButton>
                      </li>
                    ))}
                  </ul>
                </>
              )}
              {dialog.people.length > 0 && (
                <>
                  <label
                    htmlFor="listen-meeting-speaker-person"
                    className="mt-4 block text-sm text-kw-text-secondary"
                  >
                    {t("listen.history.speakers.existing")}
                  </label>
                  <select
                    id="listen-meeting-speaker-person"
                    value=""
                    onChange={(e) => {
                      const person = dialog.people.find(
                        (p) => String(p.id) === e.target.value,
                      );
                      if (person) setDialog({ ...dialog, name: person.name });
                    }}
                    className={FIELD_CLASS}
                  >
                    <option value="">
                      {t("listen.history.speakers.existingPlaceholder")}
                    </option>
                    {dialog.people.map((person) => (
                      <option key={person.id} value={String(person.id)}>
                        {person.name}
                      </option>
                    ))}
                  </select>
                </>
              )}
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
          <div className="mt-6 flex items-center justify-end gap-2">
            {dialog?.kind === "rename" && dialog.target.speaker_id !== null && (
              <KiwordButton
                variant="ghost"
                className="mr-auto"
                onClick={() => void clear(dialog.target)}
              >
                {t("listen.history.speakers.clear")}
              </KiwordButton>
            )}
            <KiwordButton variant="outline" onClick={() => setDialog(null)}>
              {t("listen.speakers.cancel")}
            </KiwordButton>
            <KiwordButton
              variant={dialog?.kind === "merge" ? "danger" : "default"}
              onClick={() => void submit()}
              disabled={
                dialog?.kind === "rename" && dialog.name.trim().length === 0
              }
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
