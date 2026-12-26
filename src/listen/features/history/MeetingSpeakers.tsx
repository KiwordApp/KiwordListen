// Speakers of one finished meeting (voice attribution `on` mode): the voice clusters
// the transcript was split into. A cluster can be named (from the roster candidates,
// an existing person or a custom name), which links it to a person so the name shows in
// every meeting of that person, or merged into another cluster when the engine split one
// person in two. A name the app guessed from the Teams mic state is marked and can be
// confirmed with one click.
//
// `useMeetingSpeakers` owns the cluster list so the transcript lines can offer the same
// rename dialog right where a line is read, instead of scrolling back to the card.

import { useCallback, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Check, ChevronDown, Merge, Pencil } from "lucide-react";
import { commands, events } from "@/bindings";
import type { ContactEntry, MeetingSpeaker, SpeakerCandidate } from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { Modal } from "@listen/ui/components/Modal";
import { cn } from "@listen/ui/utils/cn";

const FIELD_CLASS =
  "mt-1 h-9 w-full rounded-kw-md border border-kw-border bg-kw-bg-page px-3 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500";

// The row the backend keeps for speech nobody could be assigned to is the
// reserved system record. The directory listing excludes it, so the UI never
// has to filter it out by display name (a real person may share that label).

/**
 * Case-insensitive subsequence match, so a partial or slightly out-of-order
 * query still finds a name ("kwc" or "kevin" for "Kevin Cheng"). An empty query
 * matches everything, which lists the whole directory by default.
 */
export function matchesQuery(query: string, name: string): boolean {
  const q = query.toLowerCase();
  let i = 0;
  for (const ch of name.toLowerCase()) {
    if (ch === q[i]) i += 1;
    if (i === q.length) return true;
  }
  return q.length === 0;
}

// The context shown next to a directory entry when its display name is shared by
// another person: the first email, else the local id (design: names are
// searchable labels, ids are canonical identity).
function contactDisambiguator(person: ContactEntry): string {
  if (person.emails.length > 0) return person.emails[0];
  return `#${person.id}`;
}

// Names that more than one entry in the list carries, so the UI can append a
// disambiguator to those entries.
function duplicateNames(people: ContactEntry[]): Set<string> {
  const counts = new Map<string, number>();
  for (const p of people) {
    const key = p.name.toLowerCase();
    counts.set(key, (counts.get(key) ?? 0) + 1);
  }
  return new Set([...counts.entries()].filter(([, n]) => n > 1).map(([k]) => k));
}

/**
 * Load the meeting's voice clusters and keep them fresh across edits. Edits from
 * the card, the Speakers page or a running session all arrive as one event, so the
 * caller only has to pass a `onChanged` that reloads whatever resolves speaker names.
 */
export function useMeetingSpeakers(
  meetingId: number,
  onChanged: () => void,
): MeetingSpeaker[] {
  const [speakers, setSpeakers] = useState<MeetingSpeaker[]>([]);
  const onChangedRef = useRef(onChanged);
  onChangedRef.current = onChanged;

  const load = useCallback(async () => {
    const res = await commands.listenListMeetingSpeakers(meetingId);
    if (res.status === "ok") setSpeakers(res.data);
  }, [meetingId]);

  useEffect(() => {
    void load();
  }, [load]);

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

  return speakers;
}

/**
 * Name one cluster from the roster candidates, an existing person or a typed name.
 * Shared by the Speakers card and the inline control on a transcript line, which
 * is why the dialog reports its own errors instead of the caller's card.
 */
export function SpeakerRenameDialog({
  meetingId,
  speaker,
  onClose,
}: {
  meetingId: number;
  speaker: MeetingSpeaker;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [name, setName] = useState(
    speaker.speaker_id === null ? "" : speaker.display_name,
  );
  /** The roster candidate the user picked; kept as an alias when the final name differs. */
  const [uiaName, setUiaName] = useState<string | null>(null);
  /**
   * The person the cluster is bound to, from its current binding or the one
   * picked below. Sent so the backend binds that exact person: with two people
   * sharing a name, resolving the name alone would be ambiguous.
   */
  const [personId, setPersonId] = useState<number | null>(speaker.speaker_id);
  const [candidates, setCandidates] = useState<SpeakerCandidate[]>([]);
  const [people, setPeople] = useState<ContactEntry[]>([]);
  const [error, setError] = useState<string | null>(null);

  // The lists arrive after the dialog opens; a different speaker by then keeps its own.
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      const [roster, directory] = await Promise.all([
        commands.listenListSpeakerCandidates(meetingId, speaker.cluster_key),
        commands.listListenSpeakers(),
      ]);
      if (cancelled) return;
      setCandidates(roster.status === "ok" ? roster.data : []);
      setPeople(directory.status === "ok" ? directory.data : []);
    })();
    return () => {
      cancelled = true;
    };
  }, [meetingId, speaker.cluster_key]);

  const fail = (res: { status: string; error?: unknown }) => {
    setError(`${t("listen.history.speakers.error")} (${String(res.error)})`);
  };

  const submit = async () => {
    const trimmed = name.trim();
    const alias = uiaName !== null && uiaName !== trimmed ? uiaName : null;
    const res = await commands.listenRenameMeetingSpeaker(
      meetingId,
      speaker.cluster_key,
      trimmed,
      personId,
      alias,
    );
    if (res.status === "error") {
      fail(res);
      return;
    }
    onClose();
  };

  const clear = async () => {
    const res = await commands.listenClearMeetingSpeaker(
      meetingId,
      speaker.cluster_key,
    );
    if (res.status === "error") {
      fail(res);
      return;
    }
    onClose();
  };

  return (
    <Modal
      isOpen
      label={t("listen.history.speakers.rename")}
      onClose={onClose}
      className="w-full max-w-md"
    >
      <div className="p-6">
        <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
          {t("listen.history.speakers.rename")}
        </h3>
        {error && (
          <p role="alert" className="mt-2 text-xs text-kw-error">
            {error}
          </p>
        )}
        <p className="mt-4 text-sm text-kw-text-secondary">
          {t("listen.history.speakers.candidates")}
        </p>
        {candidates.length === 0 ? (
          <p className="mt-1 text-xs text-kw-text-secondary">
            {t("listen.history.speakers.noCandidates")}
          </p>
        ) : (
          <>
            <p className="mt-1 text-xs text-kw-text-secondary">
              {t("listen.history.speakers.candidatesHint")}
            </p>
            <ul className="mt-2 flex flex-wrap gap-2">
              {candidates.map((candidate) => (
                <li key={candidate.name}>
                  <KiwordButton
                    variant={uiaName === candidate.name ? "default" : "outline"}
                    size="sm"
                    onClick={() => {
                      setName(candidate.name);
                      setUiaName(candidate.name);
                      setPersonId(null);
                    }}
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
        {people.length > 0 && (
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
                const person = people.find(
                  (p) => String(p.id) === e.target.value,
                );
                if (person) {
                  setName(person.name);
                  setPersonId(person.id);
                }
              }}
              className={FIELD_CLASS}
            >
              <option value="">
                {t("listen.history.speakers.existingPlaceholder")}
              </option>
              {(() => {
                const dupes = duplicateNames(people);
                return people.map((person) => {
                  const label = dupes.has(person.name.toLowerCase())
                    ? `${person.name} · ${contactDisambiguator(person)}`
                    : person.name;
                  return (
                    <option key={person.id} value={String(person.id)}>
                      {label}
                    </option>
                  );
                });
              })()}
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
          value={name}
          onChange={(e) => {
            setName(e.target.value);
            setPersonId(null);
          }}
          placeholder={t("listen.speakers.namePlaceholder")}
          autoFocus
          className={FIELD_CLASS}
        />
        <div className="mt-6 flex items-center justify-end gap-2">
          {speaker.speaker_id !== null && (
            <KiwordButton
              variant="ghost"
              className="mr-auto"
              onClick={() => void clear()}
            >
              {t("listen.history.speakers.clear")}
            </KiwordButton>
          )}
          <KiwordButton variant="outline" onClick={onClose}>
            {t("listen.speakers.cancel")}
          </KiwordButton>
          <KiwordButton
            onClick={() => void submit()}
            disabled={name.trim().length === 0}
          >
            {t("listen.speakers.renameAction")}
          </KiwordButton>
        </div>
      </div>
    </Modal>
  );
}

/**
 * Attribute the transcript lines the live clustering left unresolved to a person.
 * Offered inline on a line and on a multi-line selection, so a far-side line can
 * be named while it is read instead of scrolling back to the Speakers card. The
 * people are listed by default and filtered as the user types; a name that is not
 * a person yet can be added on the spot. The chosen name becomes (or joins) that
 * person's cluster, so the lines read as their name and the Speakers card lists
 * them too.
 */
export function SpeakerAssignDialog({
  meetingId,
  segmentIds,
  onClose,
}: {
  meetingId: number;
  segmentIds: number[];
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [people, setPeople] = useState<ContactEntry[]>([]);
  const [query, setQuery] = useState("");
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      const directory = await commands.listListenSpeakers();
      if (cancelled) return;
      setPeople(directory.status === "ok" ? directory.data : []);
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const choose = async (name: string, personId: number | null) => {
    const res = await commands.listenAssignMeetingSegments(
      meetingId,
      segmentIds,
      name,
      personId,
    );
    if (res.status === "error") {
      setError(`${t("listen.history.speakers.error")} (${String(res.error)})`);
      return;
    }
    onClose();
  };

  const typed = query.trim();
  const matches = people.filter((p) => matchesQuery(typed, p.name));
  // A typed name that is not already a person can still be attributed, creating it.
  const canCreate =
    typed.length > 0 &&
    !matches.some((p) => p.name.toLowerCase() === typed.toLowerCase());

  return (
    <Modal
      isOpen
      label={t("listen.history.speakers.assign")}
      onClose={onClose}
      className="w-full max-w-md"
    >
      <div className="p-6">
        <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
          {t("listen.history.speakers.assign")}
        </h3>
        <p className="mt-2 text-sm text-kw-text-secondary">
          {segmentIds.length > 1
            ? t("listen.history.speakers.assignManyBody", {
                count: segmentIds.length,
              })
            : t("listen.history.speakers.assignBody")}
        </p>
        {error && (
          <p role="alert" className="mt-2 text-xs text-kw-error">
            {error}
          </p>
        )}
        <input
          type="text"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder={t("listen.history.speakers.searchPlaceholder")}
          autoFocus
          className={FIELD_CLASS}
        />
        {matches.length === 0 ? (
          <p className="mt-3 text-xs text-kw-text-secondary">
            {t("listen.history.speakers.noMatch")}
          </p>
        ) : (
          <ul className="mt-2 flex max-h-64 flex-col gap-1 overflow-y-auto">
            {(() => {
              const dupes = duplicateNames(matches);
              return matches.map((person) => {
                const showContext = dupes.has(person.name.toLowerCase());
                return (
                  <li key={person.id}>
                    <KiwordButton
                      variant="ghost"
                      onClick={() => void choose(person.name, person.id)}
                      className="h-auto w-full justify-start rounded-kw-md px-3 py-2 text-sm font-normal text-kw-text-primary"
                    >
                      <span className="truncate">{person.name}</span>
                      {showContext && (
                        <span className="ml-2 shrink-0 text-xs text-kw-primary-600 dark:text-kw-primary-400">
                          {contactDisambiguator(person)}
                        </span>
                      )}
                    </KiwordButton>
                  </li>
                );
              });
            })()}
          </ul>
        )}
        {canCreate && (
          <KiwordButton
            variant="outline"
            onClick={() => void choose(typed, null)}
            className="mt-2 h-auto w-full justify-start rounded-kw-md px-3 py-2 text-sm font-normal text-kw-text-primary"
          >
            {t("listen.history.speakers.createNew", { name: typed })}
          </KiwordButton>
        )}
        <div className="mt-6 flex justify-end">
          <KiwordButton variant="outline" onClick={onClose}>
            {t("listen.speakers.cancel")}
          </KiwordButton>
        </div>
      </div>
    </Modal>
  );
}

/**
 * The Speakers card: the meeting's clusters with a name, a confirm action for an
 * automatic guess and a merge action. The cluster list is owned by the caller so
 * the transcript lines share it; only merge stays here (it needs the other clusters).
 *
 * `onReview` (optional) makes the chip's name clickable: the caller then walks
 * the transcript through only that speaker's lines so the name can be checked
 * by ear. `reviewingKey` marks the cluster currently under review.
 */
export function MeetingSpeakers({
  meetingId,
  speakers,
  onReview,
  reviewingKey = null,
  actions,
}: {
  meetingId: number;
  speakers: MeetingSpeaker[];
  onReview?: (speaker: MeetingSpeaker) => void;
  reviewingKey?: string | null;
  /** Controls about the speakers, shown at the right of the header (the history
   *  detail puts its line-selection controls here). */
  actions?: ReactNode;
}) {
  const { t } = useTranslation();
  const [renameTarget, setRenameTarget] = useState<MeetingSpeaker | null>(null);
  const [mergeDialog, setMergeDialog] = useState<{
    target: MeetingSpeaker;
    into: string;
  } | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Collapsed by default: the names alone are enough to recognise who spoke,
  // and the naming/merging tools are one click away when they are needed, so
  // the transcript above gets the height back.
  const [expanded, setExpanded] = useState(false);

  const confirm = async (speaker: MeetingSpeaker) => {
    const res = await commands.listenConfirmMeetingSpeaker(
      meetingId,
      speaker.cluster_key,
    );
    setError(
      res.status === "error"
        ? `${t("listen.history.speakers.error")} (${String(res.error)})`
        : null,
    );
  };

  const submitMerge = async () => {
    if (mergeDialog === null) return;
    const dialog = mergeDialog;
    setMergeDialog(null);
    const res = await commands.listenMergeMeetingSpeakers(
      meetingId,
      dialog.target.cluster_key,
      dialog.into,
    );
    setError(
      res.status === "error"
        ? `${t("listen.history.speakers.error")} (${String(res.error)})`
        : null,
    );
  };

  const startMerge = (target: MeetingSpeaker) => {
    const other = speakers.find((s) => s.cluster_key !== target.cluster_key);
    if (other) setMergeDialog({ target, into: other.cluster_key });
  };

  if (speakers.length === 0) return null;
  const mergeTargets =
    mergeDialog === null
      ? []
      : speakers.filter((s) => s.cluster_key !== mergeDialog.target.cluster_key);

  return (
    <div>
      <KiwordCard className="p-4">
        <div className="flex w-full items-center gap-2">
          {/* The header toggles the body: it always shows who spoke, and reveals
              the hint and the per-speaker tools only when opened. */}
          <button
            type="button"
            onClick={() => setExpanded((prev) => !prev)}
            aria-expanded={expanded}
            className="flex min-w-0 flex-1 items-center gap-2 text-left"
          >
            <ChevronDown
              className={cn(
                "h-4 w-4 shrink-0 text-kw-text-secondary transition-transform",
                !expanded && "-rotate-90",
              )}
              aria-hidden="true"
            />
            <span className="shrink-0 text-sm font-medium text-kw-text-primary">
              {t("listen.history.speakers.title")}
            </span>
            <span className="min-w-0 flex-1 truncate text-xs text-kw-text-secondary">
              {speakers.map((speaker) => speaker.display_name).join(" · ")}
            </span>
          </button>
          {/* Controls that act on the speakers stay on the header (outside the
              toggle), so they remain reachable while the body is collapsed. */}
          {actions && (
            <div className="flex shrink-0 flex-wrap items-center justify-end gap-2">
              {actions}
            </div>
          )}
        </div>
        {expanded && (
          <>
            <p className="mt-2 text-xs text-kw-text-secondary">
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
                  className={cn(
                    "flex items-center gap-1 rounded-kw-full bg-kw-bg-hover py-1 pl-3 pr-1 text-sm text-kw-text-primary",
                    reviewingKey === speaker.cluster_key &&
                      "ring-1 ring-kw-primary-500",
                  )}
                >
                  {onReview ? (
                    <button
                      type="button"
                      onClick={() => onReview(speaker)}
                      title={t("listen.history.speakers.review")}
                      aria-pressed={reviewingKey === speaker.cluster_key}
                      className={cn(
                        "hover:underline",
                        speaker.speaker_id === null
                          ? "text-kw-text-secondary"
                          : "font-medium",
                        reviewingKey === speaker.cluster_key &&
                          "text-kw-primary-600 dark:text-kw-primary-400",
                      )}
                    >
                      {speaker.display_name}
                    </button>
                  ) : (
                    <span
                      className={
                        speaker.speaker_id === null
                          ? "text-kw-text-secondary"
                          : "font-medium"
                      }
                    >
                      {speaker.display_name}
                    </span>
                  )}
                  {speaker.name_source === "uia" && (
                    <>
                      <span
                        className="rounded-kw-full bg-kw-primary-500/10 px-2 text-xs text-kw-primary-600 dark:bg-kw-primary-500/20 dark:text-kw-primary-400"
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
                    onClick={() => setRenameTarget(speaker)}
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
          </>
        )}
      </KiwordCard>

      {renameTarget && (
        <SpeakerRenameDialog
          meetingId={meetingId}
          speaker={renameTarget}
          onClose={() => setRenameTarget(null)}
        />
      )}

      <Modal
        isOpen={mergeDialog !== null}
        label={t("listen.history.speakers.merge")}
        onClose={() => setMergeDialog(null)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.history.speakers.merge")}
          </h3>
          <p className="mt-2 text-sm text-kw-text-secondary">
            {t("listen.history.speakers.mergeBody", {
              name: mergeDialog?.target.display_name ?? "",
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
            value={mergeDialog?.into ?? ""}
            onChange={(e) =>
              setMergeDialog((current) =>
                current === null ? current : { ...current, into: e.target.value },
              )
            }
            className={FIELD_CLASS}
          >
            {mergeTargets.map((s) => (
              <option key={s.cluster_key} value={s.cluster_key}>
                {s.display_name}
              </option>
            ))}
          </select>
          <div className="mt-6 flex items-center justify-end gap-2">
            <KiwordButton variant="outline" onClick={() => setMergeDialog(null)}>
              {t("listen.speakers.cancel")}
            </KiwordButton>
            <KiwordButton variant="danger" onClick={() => void submitMerge()}>
              {t("listen.history.speakers.mergeAction")}
            </KiwordButton>
          </div>
        </div>
      </Modal>
    </div>
  );
}
