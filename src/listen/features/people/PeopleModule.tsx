// People page (D): the person-centric directory. The list shows every person
// with their companies, participation count and open action-item count, filtered
// by company; opening one shows their identifiers, the meetings they attended
// (including silently present ones), their open action items and the people they
// meet most, plus rename / merge (with an impact preview) / shared-account and
// self marks / manual email add and remove. Every edit is emitted per affected
// meeting as ListenSpeakersChangedEvent, so the page reloads on that instead of
// polling.

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowLeft,
  Building2,
  Mail,
  Merge,
  Pencil,
  Trash2,
  UserPlus,
  X,
} from "lucide-react";
import { commands, events } from "@/bindings";
import type {
  CompanyDetail,
  MergePreview,
  PersonDetail,
  PersonOverview,
} from "@/bindings";
import { Modal } from "@listen/ui/components/Modal";
import { AppWindowControls } from "@listen/ui/components/AppWindowChrome";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";

const FIELD_CLASS =
  "mt-1 h-9 w-full rounded-kw-md border border-kw-border bg-kw-bg-page px-3 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500";

// The mode strings stored in the DB reuse the status overlay's labels instead of
// a second set of keys.
function modeLabelKey(mode: string): string {
  const pascal = mode.charAt(0).toUpperCase() + mode.slice(1);
  return `listen.statusOverlay.mode${pascal}`;
}

function formatDateTime(ms: number): string {
  return new Date(ms).toLocaleString(undefined, {
    dateStyle: "medium",
    timeStyle: "short",
  });
}

// The strongest available context that tells two same-name people apart: the
// first company domain, else the first email, else the local id as a last
// resort (design: names are searchable labels, ids are canonical identity).
function disambiguator(person: PersonOverview): string {
  if (person.companies.length > 0) return person.companies[0];
  if (person.emails.length > 0) return person.emails[0];
  return `#${person.id}`;
}

// Dialogs always act on the person whose detail is open, except "create".
type Dialog =
  | { kind: "create"; name: string }
  | { kind: "rename"; name: string }
  | { kind: "email"; email: string }
  | { kind: "merge"; intoId: number; preview: MergePreview | null }
  | { kind: "delete" };

function Badges({ kind, isSelf }: { kind: string; isSelf: boolean }) {
  const { t } = useTranslation();
  if (kind !== "shared" && !isSelf) return null;
  return (
    <span className="flex flex-wrap gap-1">
      {kind === "shared" && (
        <span className="rounded-kw-full bg-kw-primary-500/10 px-2 text-xs text-kw-primary-600 dark:bg-kw-primary-500/20 dark:text-kw-primary-400">
          {t("listen.speakers.sharedBadge")}
        </span>
      )}
      {isSelf && (
        <span className="rounded-kw-full bg-kw-primary-500/10 px-2 text-xs text-kw-primary-600 dark:bg-kw-primary-500/20 dark:text-kw-primary-400">
          {t("listen.speakers.selfBadge")}
        </span>
      )}
    </span>
  );
}

function PeopleList({
  people,
  onOpen,
  onOpenCompany,
}: {
  people: PersonOverview[];
  onOpen: (personId: number) => void;
  onOpenCompany: (domain: string) => void;
}) {
  const { t } = useTranslation();
  // Names held by more than one person need an extra disambiguator so the user
  // can tell them apart before opening either one.
  const nameCounts = new Map<string, number>();
  for (const person of people) {
    const key = person.name.toLowerCase();
    nameCounts.set(key, (nameCounts.get(key) ?? 0) + 1);
  }
  return (
    <div className="mx-auto flex max-w-3xl flex-col gap-3">
      {people.map((person) => {
        const isDuplicate =
          (nameCounts.get(person.name.toLowerCase()) ?? 0) > 1;
        return (
          <KiwordCard key={person.id} className="flex flex-col gap-1 p-2">
            <KiwordButton
              variant="ghost"
              onClick={() => onOpen(person.id)}
              className="h-auto w-full min-w-0 flex-col items-start gap-1 rounded-kw-lg px-3 py-2 text-left"
            >
              <span className="flex w-full items-center gap-2">
                <span className="truncate text-sm font-medium text-kw-text-primary">
                  {person.name}
                </span>
                <Badges kind={person.kind} isSelf={person.is_self} />
              </span>
              <span className="text-xs text-kw-text-secondary">
                {t("listen.people.meetingsCount", {
                  count: person.meeting_count,
                })}
                {" · "}
                {t("listen.people.tasksCount", {
                  count: person.open_task_count,
                })}
                {isDuplicate && (
                  <>
                    {" · "}
                    <span className="text-kw-primary-600 dark:text-kw-primary-400">
                      {disambiguator(person)}
                    </span>
                  </>
                )}
              </span>
            </KiwordButton>
            {/* Chips sit alongside the person button, never inside it: a button
                cannot nest another button. */}
            {person.companies.length > 0 && (
              <div className="flex flex-wrap gap-1 px-3 pb-1">
                {person.companies.map((domain) => (
                  <button
                    key={domain}
                    type="button"
                    onClick={() => onOpenCompany(domain)}
                    className="rounded-kw-full bg-kw-bg-page px-2 py-0.5 text-xs text-kw-text-secondary hover:text-kw-primary-600 dark:hover:text-kw-primary-400"
                  >
                    {domain}
                  </button>
                ))}
              </div>
            )}
          </KiwordCard>
        );
      })}
    </div>
  );
}

function PersonDetailView({
  detail,
  mergeTargets,
  onRename,
  onMerge,
  onToggleShared,
  onToggleSelf,
  onAddEmail,
  onRemoveEmail,
  onDelete,
  onOpenMeeting,
}: {
  detail: PersonDetail;
  mergeTargets: PersonOverview[];
  onRename: () => void;
  onMerge: () => void;
  onToggleShared: () => void;
  onToggleSelf: () => void;
  onAddEmail: () => void;
  onRemoveEmail: (email: string) => void;
  onDelete: () => void;
  onOpenMeeting: (meetingId: number) => void;
}) {
  const { t } = useTranslation();
  const names = detail.identifiers.filter((i) => i.kind === "name");
  const emails = detail.identifiers.filter((i) => i.kind === "email");
  return (
    <div className="mx-auto flex max-w-3xl flex-col gap-4">
      <div className="flex flex-wrap gap-2">
        <KiwordButton variant="outline" size="sm" onClick={onRename}>
          <Pencil className="h-4 w-4" aria-hidden="true" />
          {t("listen.speakers.rename")}
        </KiwordButton>
        <KiwordButton
          variant="outline"
          size="sm"
          onClick={onMerge}
          disabled={mergeTargets.length === 0}
        >
          <Merge className="h-4 w-4" aria-hidden="true" />
          {t("listen.people.merge")}
        </KiwordButton>
        <KiwordButton variant="outline" size="sm" onClick={onToggleShared}>
          {detail.kind === "shared"
            ? t("listen.speakers.unmarkShared")
            : t("listen.speakers.markShared")}
        </KiwordButton>
        <KiwordButton variant="outline" size="sm" onClick={onToggleSelf}>
          {detail.is_self
            ? t("listen.speakers.unmarkSelf")
            : t("listen.speakers.markSelf")}
        </KiwordButton>
        <KiwordButton
          variant="outline"
          size="sm"
          className="ml-auto"
          onClick={onDelete}
        >
          <Trash2 className="h-4 w-4" aria-hidden="true" />
          {t("listen.speakers.delete")}
        </KiwordButton>
      </div>

      <KiwordCard className="p-4">
        <h3 className="text-sm font-medium text-kw-text-primary">
          {t("listen.people.identifiers")}
        </h3>
        {names.length > 0 && (
          <div className="mt-3">
            <p className="text-xs text-kw-text-secondary">
              {t("listen.people.namesLabel")}
            </p>
            <div className="mt-1 flex flex-wrap gap-1">
              {names.map((name) => (
                <span
                  key={name.value}
                  className="rounded-kw-full bg-kw-bg-page px-2 py-0.5 text-xs text-kw-text-primary"
                >
                  {name.value}
                </span>
              ))}
            </div>
          </div>
        )}
        <div className="mt-3">
          <p className="text-xs text-kw-text-secondary">
            {t("listen.people.emailsLabel")}
          </p>
          {emails.length === 0 ? (
            <p className="mt-1 text-xs text-kw-text-secondary">
              {t("listen.people.noEmails")}
            </p>
          ) : (
            <div className="mt-1 flex flex-wrap gap-1">
              {emails.map((email) => (
                <span
                  key={email.value}
                  className="flex items-center gap-1 rounded-kw-full bg-kw-bg-page px-2 py-0.5 text-xs text-kw-text-secondary"
                >
                  {email.value}
                  <button
                    type="button"
                    onClick={() => onRemoveEmail(email.value)}
                    aria-label={t("listen.speakers.removeEmail")}
                    className="rounded-kw-full text-kw-text-secondary hover:text-kw-error"
                  >
                    <X className="h-3 w-3" aria-hidden="true" />
                  </button>
                </span>
              ))}
            </div>
          )}
          <KiwordButton
            variant="ghost"
            size="sm"
            className="mt-2"
            onClick={onAddEmail}
          >
            <Mail className="h-4 w-4" aria-hidden="true" />
            {t("listen.speakers.addEmail")}
          </KiwordButton>
        </div>
        {detail.companies.length > 0 && (
          <div className="mt-3">
            <p className="text-xs text-kw-text-secondary">
              {t("listen.people.companiesLabel")}
            </p>
            <div className="mt-1 flex flex-wrap gap-1">
              {detail.companies.map((company) => (
                <span
                  key={company.domain}
                  className="rounded-kw-full bg-kw-primary-500/10 px-2 py-0.5 text-xs text-kw-primary-600 dark:bg-kw-primary-500/20 dark:text-kw-primary-400"
                >
                  {company.name}
                </span>
              ))}
            </div>
          </div>
        )}
      </KiwordCard>

      <KiwordCard className="p-4">
        <h3 className="text-sm font-medium text-kw-text-primary">
          {t("listen.people.meetingsLabel")}
        </h3>
        {detail.meetings.length === 0 ? (
          <p className="mt-2 text-xs text-kw-text-secondary">
            {t("listen.people.noMeetings")}
          </p>
        ) : (
          <ul className="mt-2 flex flex-col gap-1">
            {detail.meetings.map((meeting) => (
              <li key={meeting.id}>
                <KiwordButton
                  variant="ghost"
                  onClick={() => onOpenMeeting(meeting.id)}
                  className="h-auto w-full flex-col items-start gap-0.5 rounded-kw-md px-2 py-1.5 text-left"
                >
                  <span className="w-full truncate text-sm text-kw-text-primary">
                    {meeting.title}
                  </span>
                  <span className="text-xs text-kw-text-secondary">
                    {t(modeLabelKey(meeting.mode))}
                    {" · "}
                    {formatDateTime(meeting.started_at)}
                  </span>
                </KiwordButton>
              </li>
            ))}
          </ul>
        )}
      </KiwordCard>

      <KiwordCard className="p-4">
        <h3 className="text-sm font-medium text-kw-text-primary">
          {t("listen.people.tasksLabel")}
        </h3>
        {detail.tasks.length === 0 ? (
          <p className="mt-2 text-xs text-kw-text-secondary">
            {t("listen.people.noTasks")}
          </p>
        ) : (
          <ul className="mt-2 flex flex-col gap-1">
            {detail.tasks.map((task) => (
              <li
                key={task.id}
                className="flex items-start gap-2 text-sm text-kw-text-primary"
              >
                <span className="min-w-0 flex-1">{task.text}</span>
                {(task.assignee ?? task.requester) && (
                  <span className="shrink-0 text-xs text-kw-text-secondary">
                    {task.assignee ?? task.requester}
                  </span>
                )}
              </li>
            ))}
          </ul>
        )}
      </KiwordCard>

      <KiwordCard className="p-4">
        <h3 className="text-sm font-medium text-kw-text-primary">
          {t("listen.people.cooccurrencesLabel")}
        </h3>
        {detail.cooccurrences.length === 0 ? (
          <p className="mt-2 text-xs text-kw-text-secondary">
            {t("listen.people.noCooccurrences")}
          </p>
        ) : (
          <ul className="mt-2 flex flex-wrap gap-2">
            {detail.cooccurrences.map((other) => (
              <li
                key={other.person_id}
                className="flex items-center gap-2 rounded-kw-full bg-kw-bg-hover px-3 py-1 text-sm text-kw-text-primary"
              >
                {other.name}
                <span className="text-xs text-kw-text-secondary">
                  {t("listen.people.togetherCount", { count: other.meetings })}
                </span>
              </li>
            ))}
          </ul>
        )}
      </KiwordCard>
    </div>
  );
}

// The company view groups everything a company is known by: the people linked
// through its email domain, the meetings those people attended and the open
// action items assigned to them.
function CompanyView({
  detail,
  onEdit,
  onOpenPerson,
  onOpenMeeting,
}: {
  detail: CompanyDetail;
  onEdit: () => void;
  onOpenPerson: (personId: number) => void;
  onOpenMeeting: (meetingId: number) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="mx-auto flex max-w-3xl flex-col gap-4">
      <div className="flex flex-wrap gap-2">
        <KiwordButton variant="outline" size="sm" onClick={onEdit}>
          <Pencil className="h-4 w-4" aria-hidden="true" />
          {t("listen.company.edit")}
        </KiwordButton>
      </div>

      {detail.notes && (
        <KiwordCard className="p-4">
          <h3 className="text-sm font-medium text-kw-text-primary">
            {t("listen.company.notesLabel")}
          </h3>
          <p className="mt-2 whitespace-pre-wrap text-sm text-kw-text-primary">
            {detail.notes}
          </p>
        </KiwordCard>
      )}

      <KiwordCard className="p-4">
        <h3 className="text-sm font-medium text-kw-text-primary">
          {t("listen.company.peopleLabel")}
        </h3>
        {detail.people.length === 0 ? (
          <p className="mt-2 text-xs text-kw-text-secondary">
            {t("listen.company.noPeople")}
          </p>
        ) : (
          <ul className="mt-2 flex flex-wrap gap-2">
            {detail.people.map((person) => (
              <li key={person.id}>
                <KiwordButton
                  variant="ghost"
                  size="sm"
                  onClick={() => onOpenPerson(person.id)}
                  className="rounded-kw-full bg-kw-bg-hover px-3 py-1 text-sm text-kw-text-primary"
                >
                  {person.name}
                </KiwordButton>
              </li>
            ))}
          </ul>
        )}
      </KiwordCard>

      <KiwordCard className="p-4">
        <h3 className="text-sm font-medium text-kw-text-primary">
          {t("listen.people.meetingsLabel")}
        </h3>
        {detail.meetings.length === 0 ? (
          <p className="mt-2 text-xs text-kw-text-secondary">
            {t("listen.people.noMeetings")}
          </p>
        ) : (
          <ul className="mt-2 flex flex-col gap-1">
            {detail.meetings.map((meeting) => (
              <li key={meeting.id}>
                <KiwordButton
                  variant="ghost"
                  onClick={() => onOpenMeeting(meeting.id)}
                  className="h-auto w-full flex-col items-start gap-0.5 rounded-kw-md px-2 py-1.5 text-left"
                >
                  <span className="w-full truncate text-sm text-kw-text-primary">
                    {meeting.title}
                  </span>
                  <span className="text-xs text-kw-text-secondary">
                    {t(modeLabelKey(meeting.mode))}
                    {" · "}
                    {formatDateTime(meeting.started_at)}
                  </span>
                </KiwordButton>
              </li>
            ))}
          </ul>
        )}
      </KiwordCard>

      <KiwordCard className="p-4">
        <h3 className="text-sm font-medium text-kw-text-primary">
          {t("listen.people.tasksLabel")}
        </h3>
        {detail.tasks.length === 0 ? (
          <p className="mt-2 text-xs text-kw-text-secondary">
            {t("listen.people.noTasks")}
          </p>
        ) : (
          <ul className="mt-2 flex flex-col gap-1">
            {detail.tasks.map((task) => (
              <li
                key={task.id}
                className="flex items-start gap-2 text-sm text-kw-text-primary"
              >
                <span className="min-w-0 flex-1">{task.text}</span>
                {(task.assignee ?? task.requester) && (
                  <span className="shrink-0 text-xs text-kw-text-secondary">
                    {task.assignee ?? task.requester}
                  </span>
                )}
              </li>
            ))}
          </ul>
        )}
      </KiwordCard>
    </div>
  );
}

export function PeopleModule({
  onOpenMeeting,
  onImmersiveChange,
}: {
  onOpenMeeting?: (meetingId: number) => void;
  /** Reports whether a person detail is open, so the shell can hide its
   *  navigation for a focused, full-width view. */
  onImmersiveChange?: (immersive: boolean) => void;
}) {
  const { t } = useTranslation();
  const [people, setPeople] = useState<PersonOverview[] | null>(null);
  const [detail, setDetail] = useState<PersonDetail | null>(null);
  const [companyDetail, setCompanyDetail] = useState<CompanyDetail | null>(
    null,
  );
  const [companyEdit, setCompanyEdit] = useState<{
    name: string;
    notes: string;
  } | null>(null);
  const [company, setCompany] = useState("all");
  const [dialog, setDialog] = useState<Dialog | null>(null);
  // A create whose name already exists is held here until the user confirms they
  // want a separate same-name person; never create silently (design: ambiguous
  // names require an explicit choice).
  const [pendingCreate, setPendingCreate] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const selectedId = detail?.id ?? null;

  useLayoutEffect(() => {
    onImmersiveChange?.(detail !== null || companyDetail !== null);
  }, [detail, companyDetail, onImmersiveChange]);

  const loadList = useCallback(async () => {
    const res = await commands.listListenPeople();
    if (res.status === "error") {
      setError(`${t("listen.people.loadError")} (${res.error})`);
      setPeople([]);
      return;
    }
    setError(null);
    setPeople(res.data);
  }, [t]);

  const openDetail = useCallback(
    async (personId: number) => {
      const res = await commands.getListenPerson(personId);
      if (res.status === "error") {
        setError(`${t("listen.people.loadError")} (${res.error})`);
        return;
      }
      setError(null);
      setDetail(res.data);
    },
    [t],
  );

  const openCompany = useCallback(
    async (domain: string) => {
      const res = await commands.getListenCompany(domain);
      if (res.status === "error") {
        setError(`${t("listen.company.loadError")} (${res.error})`);
        return;
      }
      setError(null);
      setCompanyDetail(res.data);
    },
    [t],
  );

  // Opening a company from a person replaces the person detail: watching one
  // entity at a time keeps the back button's meaning unambiguous.
  const openCompanyFromList = useCallback(
    async (domain: string) => {
      setDetail(null);
      await openCompany(domain);
    },
    [openCompany],
  );

  const reload = useCallback(() => {
    void loadList();
    if (selectedId !== null) void openDetail(selectedId);
  }, [loadList, openDetail, selectedId]);

  useEffect(() => {
    void loadList();
  }, [loadList]);

  // Edits from here, the meeting transcript panel or anywhere else arrive as
  // this event; reload the list and the open detail. Kept in a ref so the
  // subscription never re-binds when the open person changes. No polling.
  const reloadRef = useRef(reload);
  reloadRef.current = reload;
  useEffect(() => {
    const unlisten = events.listenSpeakersChangedEvent.listen(() => {
      reloadRef.current();
    });
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, []);

  const report = (res: { status: string; error?: unknown }, key: string) => {
    if (res.status === "error") {
      setError(`${t(key)} (${String(res.error)})`);
      return false;
    }
    setError(null);
    return true;
  };

  const submit = async () => {
    if (dialog === null) return;
    const current = dialog;
    setDialog(null);
    if (current.kind === "create") {
      const name = current.name.trim();
      // If the name is already in use, ask before creating a second person with
      // the same label; the create only proceeds after explicit confirmation.
      const duplicate = (people ?? []).some(
        (p) => p.name.toLowerCase() === name.toLowerCase(),
      );
      if (duplicate) {
        setPendingCreate(name);
        return;
      }
      if (
        report(
          await commands.createListenSpeaker(name),
          "listen.speakers.createError",
        )
      ) {
        void loadList();
      }
      return;
    }
    if (selectedId === null) return;
    if (current.kind === "rename") {
      if (
        report(
          await commands.renameListenSpeaker(selectedId, current.name.trim()),
          "listen.speakers.renameError",
        )
      ) {
        reload();
      }
    } else if (current.kind === "email") {
      if (
        report(
          await commands.addListenPersonEmail(selectedId, current.email.trim()),
          "listen.speakers.emailError",
        )
      ) {
        reload();
      }
    } else if (current.kind === "delete") {
      if (
        report(
          await commands.deleteListenSpeaker(selectedId),
          "listen.speakers.markError",
        )
      ) {
        setDetail(null);
        void loadList();
      }
    }
  };

  // The user confirmed they want a separate person sharing an existing name.
  const confirmCreate = async () => {
    const name = pendingCreate;
    setPendingCreate(null);
    if (name === null) return;
    if (
      report(
        await commands.createListenSpeaker(name),
        "listen.speakers.createError",
      )
    ) {
      void loadList();
    }
  };

  // The domain is the company's immutable key; only the display name and notes
  // are editable. An empty notes field clears the notes.
  const submitCompanyEdit = async () => {
    if (companyEdit === null || companyDetail === null) return;
    const current = companyEdit;
    const domain = companyDetail.domain;
    setCompanyEdit(null);
    if (
      report(
        await commands.updateListenCompany(
          domain,
          current.name.trim(),
          current.notes.trim() === "" ? null : current.notes.trim(),
        ),
        "listen.company.editError",
      )
    ) {
      await openCompany(domain);
    }
  };

  // Marking a shared account (or back) stops the automatic naming from offering
  // them as a cluster's name (D3); the backend re-emits the affected meetings.
  const toggleShared = async () => {
    if (detail === null) return;
    if (
      report(
        await commands.setListenPersonKind(
          detail.id,
          detail.kind === "shared" ? "person" : "shared",
        ),
        "listen.speakers.markError",
      )
    ) {
      reload();
    }
  };

  // Only one person can be the local user; passing null clears the mark.
  const toggleSelf = async () => {
    if (detail === null) return;
    if (
      report(
        await commands.setListenPersonSelf(detail.is_self ? null : detail.id),
        "listen.speakers.markError",
      )
    ) {
      reload();
    }
  };

  // Emails are only ever added or removed by hand (D4).
  const removeEmail = async (email: string) => {
    if (detail === null) return;
    if (
      report(
        await commands.removeListenPersonEmail(detail.id, email),
        "listen.speakers.emailError",
      )
    ) {
      reload();
    }
  };

  const mergeTargets = (people ?? []).filter(
    (person) => person.id !== selectedId,
  );

  // Load the impact preview as the merge target changes, so the confirm dialog
  // shows what is about to move before anything is written (D4).
  const chooseMergeTarget = async (intoId: number) => {
    if (selectedId === null) return;
    setDialog({ kind: "merge", intoId, preview: null });
    const res = await commands.previewListenMerge(selectedId, intoId);
    setDialog((current) =>
      current?.kind === "merge" && current.intoId === intoId
        ? { ...current, preview: res.status === "ok" ? res.data : null }
        : current,
    );
  };

  const openMerge = () => {
    const first = mergeTargets[0];
    if (first) void chooseMergeTarget(first.id);
  };

  const confirmMerge = async () => {
    if (dialog?.kind !== "merge" || selectedId === null) return;
    const res = await commands.listenMergeSpeakers(selectedId, dialog.intoId);
    setDialog(null);
    if (res.status === "error") {
      setError(`${t("listen.speakers.markError")} (${res.error})`);
      return;
    }
    // The merged person no longer exists; drop the detail and reload the list.
    setDetail(null);
    void loadList();
  };

  const companies = Array.from(
    new Set((people ?? []).flatMap((person) => person.companies)),
  ).sort();
  const visible = (people ?? []).filter(
    (person) => company === "all" || person.companies.includes(company),
  );

  const editing = dialog?.kind === "create" || dialog?.kind === "rename";

  return (
    <div className="flex h-full flex-col">
      <header
        data-tauri-drag-region="deep"
        className="flex h-14 shrink-0 items-center gap-3 border-b border-kw-border bg-kw-bg-card pl-6"
      >
        {companyDetail ? (
          <>
            <KiwordButton
              variant="ghost"
              size="sm"
              onClick={() => setCompanyDetail(null)}
              aria-label={t("listen.people.back")}
            >
              <ArrowLeft className="h-4 w-4" aria-hidden="true" />
              {t("listen.people.back")}
            </KiwordButton>
            <div className="flex min-w-0 items-center gap-2">
              <Building2
                className="h-5 w-5 shrink-0 text-kw-text-secondary"
                aria-hidden="true"
              />
              <h2 className="truncate font-kw-display text-lg font-semibold text-kw-text-primary">
                {companyDetail.name}
              </h2>
              <span className="shrink-0 rounded-kw-full bg-kw-bg-page px-2 py-0.5 text-xs text-kw-text-secondary">
                {companyDetail.domain}
              </span>
            </div>
          </>
        ) : detail ? (
          <>
            <KiwordButton
              variant="ghost"
              size="sm"
              onClick={() => setDetail(null)}
              aria-label={t("listen.people.back")}
            >
              <ArrowLeft className="h-4 w-4" aria-hidden="true" />
              {t("listen.people.back")}
            </KiwordButton>
            <div className="flex min-w-0 items-center gap-2">
              <h2 className="truncate font-kw-display text-lg font-semibold text-kw-text-primary">
                {detail.name}
              </h2>
              <Badges kind={detail.kind} isSelf={detail.is_self} />
            </div>
          </>
        ) : (
          <>
            <h2 className="font-kw-display text-lg font-semibold text-kw-text-primary">
              {t("listen.app.nav.people")}
            </h2>
            <div className="ml-auto flex items-center gap-2">
              {companies.length > 0 && (
                <select
                  value={company}
                  onChange={(e) => setCompany(e.target.value)}
                  aria-label={t("listen.people.companyFilter")}
                  className="h-9 rounded-kw-md border border-kw-border bg-kw-bg-page px-2 text-sm text-kw-text-primary focus:outline-none focus:ring-2 focus:ring-kw-primary-500"
                >
                  <option value="all">{t("listen.people.allCompanies")}</option>
                  {companies.map((domain) => (
                    <option key={domain} value={domain}>
                      {domain}
                    </option>
                  ))}
                </select>
              )}
              {/* The filter narrows the list; this opens the chosen company. */}
              {company !== "all" && (
                <KiwordButton
                  variant="outline"
                  onClick={() => void openCompany(company)}
                >
                  <Building2 className="h-4 w-4" aria-hidden="true" />
                  {t("listen.company.view")}
                </KiwordButton>
              )}
              <KiwordButton
                onClick={() => setDialog({ kind: "create", name: "" })}
              >
                <UserPlus className="h-4 w-4" aria-hidden="true" />
                {t("listen.people.add")}
              </KiwordButton>
            </div>
          </>
        )}
        <AppWindowControls
          className={companyDetail || detail ? "ms-auto" : undefined}
        />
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
        {companyDetail ? (
          <CompanyView
            detail={companyDetail}
            onEdit={() =>
              setCompanyEdit({
                name: companyDetail.name,
                notes: companyDetail.notes ?? "",
              })
            }
            onOpenPerson={(personId) => {
              setCompanyDetail(null);
              void openDetail(personId);
            }}
            onOpenMeeting={(meetingId) => onOpenMeeting?.(meetingId)}
          />
        ) : detail ? (
          <PersonDetailView
            detail={detail}
            mergeTargets={mergeTargets}
            onRename={() => setDialog({ kind: "rename", name: detail.name })}
            onMerge={openMerge}
            onToggleShared={() => void toggleShared()}
            onToggleSelf={() => void toggleSelf()}
            onAddEmail={() => setDialog({ kind: "email", email: "" })}
            onRemoveEmail={(email) => void removeEmail(email)}
            onDelete={() => setDialog({ kind: "delete" })}
            onOpenMeeting={(meetingId) => onOpenMeeting?.(meetingId)}
          />
        ) : people === null ? null : visible.length === 0 ? (
          <p className="py-16 text-center text-sm text-kw-text-secondary">
            {t(
              company === "all"
                ? "listen.people.empty"
                : "listen.people.noResults",
            )}
          </p>
        ) : (
          <PeopleList
            people={visible}
            onOpen={(id) => void openDetail(id)}
            onOpenCompany={(domain) => void openCompanyFromList(domain)}
          />
        )}
      </div>

      <Modal
        isOpen={editing}
        label={t(
          dialog?.kind === "rename"
            ? "listen.speakers.rename"
            : "listen.people.add",
        )}
        onClose={() => setDialog(null)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {dialog?.kind === "rename"
              ? t("listen.speakers.rename")
              : t("listen.people.add")}
          </h3>
          <label
            htmlFor="listen-person-name"
            className="mt-4 block text-sm text-kw-text-secondary"
          >
            {t("listen.speakers.nameLabel")}
          </label>
          <input
            id="listen-person-name"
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
        isOpen={pendingCreate !== null}
        label={t("listen.people.duplicateNameTitle")}
        onClose={() => setPendingCreate(null)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.people.duplicateNameTitle")}
          </h3>
          <p className="mt-2 text-sm text-kw-text-secondary">
            {t("listen.people.duplicateNameBody", {
              name: pendingCreate ?? "",
            })}
          </p>
          {/* Show the people already carrying this name with their context so the
              user can decide whether they really mean a separate person. */}
          <ul className="mt-3 flex flex-col gap-1">
            {(people ?? [])
              .filter(
                (p) =>
                  p.name.toLowerCase() === (pendingCreate ?? "").toLowerCase(),
              )
              .map((p) => (
                <li
                  key={p.id}
                  className="flex items-center gap-2 rounded-kw-md bg-kw-bg-page px-3 py-1.5 text-sm text-kw-text-primary"
                >
                  <span className="truncate">{p.name}</span>
                  <span className="ml-auto text-xs text-kw-primary-600 dark:text-kw-primary-400">
                    {disambiguator(p)}
                  </span>
                </li>
              ))}
          </ul>
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton
              variant="outline"
              onClick={() => setPendingCreate(null)}
            >
              {t("listen.speakers.cancel")}
            </KiwordButton>
            <KiwordButton onClick={() => void confirmCreate()}>
              {t("listen.people.createSeparate")}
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
            htmlFor="listen-person-email"
            className="mt-4 block text-sm text-kw-text-secondary"
          >
            {t("listen.speakers.emailLabel")}
          </label>
          <input
            id="listen-person-email"
            type="email"
            value={dialog?.kind === "email" ? dialog.email : ""}
            onChange={(e) =>
              setDialog((d) =>
                d && d.kind === "email" ? { ...d, email: e.target.value } : d,
              )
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
              disabled={
                dialog?.kind !== "email" || dialog.email.trim().length === 0
              }
            >
              {t("listen.speakers.emailAction")}
            </KiwordButton>
          </div>
        </div>
      </Modal>

      <Modal
        isOpen={dialog?.kind === "merge"}
        label={t("listen.people.mergeTitle")}
        onClose={() => setDialog(null)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.people.mergeTitle")}
          </h3>
          <p className="mt-2 text-sm text-kw-text-secondary">
            {t("listen.people.mergeBody", { name: detail?.name ?? "" })}
          </p>
          <label
            htmlFor="listen-person-merge"
            className="mt-4 block text-sm text-kw-text-secondary"
          >
            {t("listen.people.mergeLabel")}
          </label>
          <select
            id="listen-person-merge"
            value={dialog?.kind === "merge" ? String(dialog.intoId) : ""}
            onChange={(e) => void chooseMergeTarget(Number(e.target.value))}
            className={FIELD_CLASS}
          >
            {mergeTargets.map((person) => {
              const duplicated = mergeTargets.some(
                (other) =>
                  other.id !== person.id &&
                  other.name.toLowerCase() === person.name.toLowerCase(),
              );
              return (
                <option key={person.id} value={String(person.id)}>
                  {duplicated
                    ? `${person.name} · ${disambiguator(person)}`
                    : person.name}
                </option>
              );
            })}
          </select>
          {dialog?.kind === "merge" && dialog.preview && (
            <p className="mt-3 rounded-kw-md bg-kw-bg-page p-2 text-xs text-kw-text-secondary">
              {t("listen.people.mergePreview", {
                meetings: dialog.preview.meetings,
                identifiers: dialog.preview.identifiers,
                into: dialog.preview.into_name,
              })}
            </p>
          )}
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton variant="outline" onClick={() => setDialog(null)}>
              {t("listen.speakers.cancel")}
            </KiwordButton>
            <KiwordButton
              variant="danger"
              onClick={() => void confirmMerge()}
              disabled={dialog?.kind !== "merge" || dialog.preview === null}
            >
              {t("listen.people.mergeAction")}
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
              name: detail?.name ?? "",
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
        isOpen={companyEdit !== null}
        label={t("listen.company.editTitle")}
        onClose={() => setCompanyEdit(null)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.company.editTitle")}
          </h3>
          <label
            htmlFor="listen-company-domain"
            className="mt-4 block text-sm text-kw-text-secondary"
          >
            {t("listen.company.domainLabel")}
          </label>
          {/* The domain keys the company and never changes, so it is read-only. */}
          <input
            id="listen-company-domain"
            type="text"
            value={companyDetail?.domain ?? ""}
            readOnly
            disabled
            className={FIELD_CLASS}
          />
          <label
            htmlFor="listen-company-name"
            className="mt-4 block text-sm text-kw-text-secondary"
          >
            {t("listen.company.nameLabel")}
          </label>
          <input
            id="listen-company-name"
            type="text"
            value={companyEdit?.name ?? ""}
            onChange={(e) =>
              setCompanyEdit((c) => (c ? { ...c, name: e.target.value } : c))
            }
            autoFocus
            className={FIELD_CLASS}
          />
          <label
            htmlFor="listen-company-notes"
            className="mt-4 block text-sm text-kw-text-secondary"
          >
            {t("listen.company.notesLabel")}
          </label>
          <textarea
            id="listen-company-notes"
            value={companyEdit?.notes ?? ""}
            onChange={(e) =>
              setCompanyEdit((c) => (c ? { ...c, notes: e.target.value } : c))
            }
            placeholder={t("listen.company.notesPlaceholder")}
            className="mt-1 h-24 w-full rounded-kw-md border border-kw-border bg-kw-bg-page px-3 py-2 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500"
          />
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton
              variant="outline"
              onClick={() => setCompanyEdit(null)}
            >
              {t("listen.company.cancel")}
            </KiwordButton>
            <KiwordButton
              onClick={() => void submitCompanyEdit()}
              disabled={
                companyEdit === null || companyEdit.name.trim().length === 0
              }
            >
              {t("listen.company.save")}
            </KiwordButton>
          </div>
        </div>
      </Modal>
    </div>
  );
}
