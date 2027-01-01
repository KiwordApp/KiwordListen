import { SkillLibrary } from "@listen/features/skills/SkillLibrary";
import { SkillsNavBadge } from "@listen/features/skills/SkillsNavBadge";
import {
  checkSkillCatalog,
  warmSkillCatalog,
} from "@listen/features/skills/skillCatalogStore";
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from "react";
import { useTranslation } from "react-i18next";
import {
  BookUser,
  Folder,
  FolderPlus,
  House,
  MessageSquareText,
  MoreHorizontal,
  PanelLeftClose,
  PanelLeftOpen,
  Pencil,
  Settings,
  Trash2,
  type LucideIcon,
} from "lucide-react";
import { commands } from "@/bindings";
import type { Space } from "@/bindings";
import { SECTIONS_CONFIG, type SidebarSection } from "@/components/Sidebar";
import { useSettings } from "@/hooks/useSettings";
import { AgentChatModule } from "@listen/features/agent-chat/AgentChatModule";
import { HomeModule } from "@listen/features/home/HomeModule";
import type { SpaceFilter } from "@listen/features/history/HistoryModule";
import { McpSettingsModule } from "@listen/features/mcp-settings/McpSettingsModule";
import { PeopleModule } from "@listen/features/people/PeopleModule";
import { KiwordButton } from "./components/KiwordButton";
import {
  AppWindowChrome,
  AppWindowControls,
} from "./components/AppWindowChrome";
import { KiwordDropdownMenu } from "./components/KiwordDropdownMenu";
import { Modal } from "./components/Modal";
import { KiwordLogo } from "./components/icons/KiwordLogo";
import { ListenDropOverlay } from "./components/ListenDropOverlay";
import { CopyContextMenu } from "./components/CopyContextMenu";
import { cn } from "./utils/cn";

// Top-level kiword shell (design §3.4 ①): the whole product is kiword. The
// Settings module re-draws the sub-navigation here so Handy's Sidebar (logo,
// History entry) never renders, while section content is rendered by App.tsx
// through the renderSettingsContent callback.
// Home/People/Skills are in-app navigation modules, not separate OS windows.
// Home is the finished-session list with a dictation entry: the list and the
// dictation view are two levels of the same module (see HomeModule), so
// dictation is no longer a top-level tab.
export type ListenModule =
  "home" | "agent-chat" | "skills" | "people" | "settings";

const NAV_ITEMS: ReadonlyArray<{
  id: ListenModule;
  icon: LucideIcon;
  labelKey: string;
}> = [
  { id: "home", icon: House, labelKey: "listen.app.nav.home" },
  {
    id: "agent-chat",
    icon: MessageSquareText,
    labelKey: "listen.agentChat.nav",
  },
  { id: "people", icon: BookUser, labelKey: "listen.app.nav.people" },
  { id: "skills", icon: BookUser, labelKey: "listen.skills.title" },
  { id: "settings", icon: Settings, labelKey: "listen.app.nav.settings" },
];

const NAV_WIDTH_STORAGE_KEY = "kiword.listen.nav.width";
const NAV_COLLAPSED_WIDTH = 56;
const NAV_DEFAULT_WIDTH = 224;
const NAV_MIN_WIDTH = 168;
const NAV_MAX_WIDTH = 360;
const NAV_KEYBOARD_STEP = 16;

function readStoredNavWidth(): number {
  try {
    const raw = localStorage.getItem(NAV_WIDTH_STORAGE_KEY);
    const value = raw === null ? Number.NaN : Number(raw);
    if (Number.isFinite(value)) {
      return Math.min(
        Math.max(Math.round(value), NAV_MIN_WIDTH),
        NAV_MAX_WIDTH,
      );
    }
  } catch {
    // Storage can be unavailable; the default width still works.
  }
  return NAV_DEFAULT_WIDTH;
}

interface ListenAppProps {
  /** Renders one settings section's content; owned by App.tsx because the
   *  debug section needs its onboarding-preview state. */
  renderSettingsContent?: (
    section: SidebarSection,
    context: SettingsRenderContext,
  ) => ReactNode;
}

/** Navigation the shell hands to the settings content it renders. */
export interface SettingsRenderContext {
  /** Move the Settings sub-navigation to another section. */
  setSection: (section: SidebarSection) => void;
  /** Leave Settings and open the Home (recordings list) module. */
  showHistory: () => void;
}

// Sub-navigation for the Settings module: same visual language as the
// top-level nav, without Handy's logo and without its History entry.
function KiwordSettingsNav({
  activeSection,
  onSectionChange,
}: {
  activeSection: SidebarSection;
  onSectionChange: (section: SidebarSection) => void;
}) {
  const { t } = useTranslation();
  const { settings } = useSettings();

  // Handy's History section is hidden on purpose: the kiword shell owns the
  // recordings list itself (the Home module), so a second history entry
  // inside Settings was confusing. This is a kiword product decision, not an
  // upstream bug — do not "restore" it.
  const sections = Object.entries(SECTIONS_CONFIG).filter(
    ([id, config]) => id !== "history" && config.enabled(settings),
  );

  return (
    <div
      data-tauri-drag-region="deep"
      className="flex h-full min-w-0 flex-1 select-none items-center gap-1 overflow-x-auto px-4"
    >
      <h2 className="me-4 shrink-0 font-kw-display text-sm font-semibold text-kw-text-primary">
        {t("listen.app.nav.settings")}
      </h2>
      {sections.map(([id, config]) => {
        const Icon = config.icon;
        const sectionId = id as SidebarSection;
        return (
          <KiwordButton
            key={id}
            variant="ghost"
            aria-current={activeSection === sectionId ? "page" : undefined}
            onClick={() => onSectionChange(sectionId)}
            className={cn(
              "shrink-0 justify-start gap-2 rounded-kw-md px-3 font-kw-body text-kw-text-secondary",
              activeSection === sectionId &&
                "bg-kw-primary-50 font-semibold text-kw-primary-600 dark:bg-kw-primary-500/10 dark:text-kw-primary-400",
            )}
          >
            <Icon className="h-4 w-4 shrink-0" aria-hidden="true" />
            {t(config.labelKey)}
          </KiwordButton>
        );
      })}
    </div>
  );
}

export function ListenApp({ renderSettingsContent }: ListenAppProps) {
  const { t } = useTranslation();
  useEffect(() => {
    void warmSkillCatalog();
    const timer = window.setInterval(
      () => void checkSkillCatalog(),
      30 * 60 * 1000,
    );
    return () => window.clearInterval(timer);
  }, []);
  const [active, setActive] = useState<ListenModule>("home");
  // A module's nested (second-level) view — a meeting/person/skill detail, or a
  // live session — hides the left navigation so the content fills the window
  // and the view's own top-left back control returns to the shell. Each module
  // reports its state through `onImmersiveChange`.
  const [immersive, setImmersive] = useState(false);
  // The user can collapse the main navigation into a narrow rail from the
  // button at the top of the sidebar; unlike `immersive` this is an explicit
  // choice kept until toggled back.
  const [navCollapsed, setNavCollapsed] = useState(false);
  const toggleNav = useCallback(() => setNavCollapsed((prev) => !prev), []);
  const navToggleLabel = t(
    navCollapsed ? "listen.app.expandSidebar" : "listen.app.collapseSidebar",
  );
  // The nav is width-resizable from its right-edge divider; the picked width
  // is remembered across launches. Collapsing keeps that width for reopening.
  const [navWidth, setNavWidth] = useState(readStoredNavWidth);
  const [navResizing, setNavResizing] = useState(false);
  const navDragRef = useRef<{
    pointerId: number;
    startX: number;
    startWidth: number;
  } | null>(null);

  useEffect(() => {
    if (navResizing) return;
    try {
      localStorage.setItem(NAV_WIDTH_STORAGE_KEY, String(navWidth));
    } catch {
      // Remembering the nav width is only a convenience.
    }
  }, [navWidth, navResizing]);

  // Keep the resize cursor and suppress text selection while dragging.
  useEffect(() => {
    if (!navResizing) return;
    const { body } = document;
    const previousCursor = body.style.cursor;
    const previousSelect = body.style.userSelect;
    body.style.cursor = "col-resize";
    body.style.userSelect = "none";
    return () => {
      body.style.cursor = previousCursor;
      body.style.userSelect = previousSelect;
    };
  }, [navResizing]);

  const setNavWidthClamped = (next: number) =>
    setNavWidth(
      Math.min(Math.max(Math.round(next), NAV_MIN_WIDTH), NAV_MAX_WIDTH),
    );

  const navResizeHandlers = {
    onPointerDown: (event: ReactPointerEvent<HTMLDivElement>) => {
      if (event.button !== 0) return;
      event.preventDefault();
      event.currentTarget.setPointerCapture(event.pointerId);
      navDragRef.current = {
        pointerId: event.pointerId,
        startX: event.clientX,
        startWidth: navCollapsed ? NAV_COLLAPSED_WIDTH : navWidth,
      };
      setNavResizing(true);
    },
    onPointerMove: (event: ReactPointerEvent<HTMLDivElement>) => {
      const drag = navDragRef.current;
      if (!drag || drag.pointerId !== event.pointerId) return;
      const next = drag.startWidth + (event.clientX - drag.startX);
      if (navCollapsed && next < NAV_MIN_WIDTH) return;
      setNavCollapsed(false);
      setNavWidthClamped(next);
    },
    onPointerUp: (event: ReactPointerEvent<HTMLDivElement>) => {
      const drag = navDragRef.current;
      if (!drag || drag.pointerId !== event.pointerId) return;
      navDragRef.current = null;
      setNavResizing(false);
    },
    onPointerCancel: (event: ReactPointerEvent<HTMLDivElement>) => {
      const drag = navDragRef.current;
      if (!drag || drag.pointerId !== event.pointerId) return;
      navDragRef.current = null;
      setNavResizing(false);
    },
    onDoubleClick: () => setNavCollapsed((prev) => !prev),
    onKeyDown: (event: ReactKeyboardEvent<HTMLDivElement>) => {
      switch (event.key) {
        case "ArrowLeft":
          event.preventDefault();
          if (!navCollapsed) setNavWidthClamped(navWidth - NAV_KEYBOARD_STEP);
          break;
        case "ArrowRight":
          event.preventDefault();
          if (navCollapsed) setNavCollapsed(false);
          else setNavWidthClamped(navWidth + NAV_KEYBOARD_STEP);
          break;
        case "Home":
          event.preventDefault();
          setNavCollapsed(false);
          setNavWidth(NAV_MIN_WIDTH);
          break;
        case "End":
          event.preventDefault();
          setNavCollapsed(false);
          setNavWidth(NAV_MAX_WIDTH);
          break;
        case "Enter":
        case " ":
          event.preventDefault();
          setNavCollapsed((prev) => !prev);
          break;
        case "Escape":
          event.preventDefault();
          setNavCollapsed(true);
          break;
        default:
          break;
      }
    },
  };
  const [settingsSection, setSettingsSection] =
    useState<SidebarSection>("general");
  // A meeting the People page asked Home to open (D7); consumed once Home has
  // switched to that detail.
  const [historyMeetingId, setHistoryMeetingId] = useState<number | null>(null);
  // A file dropped onto the window, to import as an offline meeting. The
  // Meeting module consumes it once (openspec: add-listen-audio-import).
  const [pendingImportPath, setPendingImportPath] = useState<string | null>(
    null,
  );
  // The Space the Home list is narrowed to: `null` is Home itself (all
  // meetings), `"my-notes"` is the built-in folder-less collection and a number
  // is a Space's id. Owned here because the sidebar picks it and Home (its
  // list and its dictation view) consumes it.
  const [spaceFilter, setSpaceFilter] = useState<SpaceFilter>(null);
  const [spaces, setSpaces] = useState<Space[]>([]);
  // The Space row whose "…" menu is open, the create/rename dialog, and the
  // Space awaiting delete confirmation.
  const [menuSpaceId, setMenuSpaceId] = useState<number | null>(null);
  const [spaceDialog, setSpaceDialog] = useState<
    { mode: "create" } | { mode: "rename"; space: Space } | null
  >(null);
  const [spaceName, setSpaceName] = useState("");
  const [deleteSpace, setDeleteSpace] = useState<Space | null>(null);
  const [spaceError, setSpaceError] = useState<string | null>(null);

  const loadSpaces = useCallback(async () => {
    const res = await commands.listListenSpaces();
    if (res.status === "ok") setSpaces(res.data);
  }, []);

  useEffect(() => {
    void loadSpaces();
  }, [loadSpaces]);

  // Picking a Space narrows the Home list and switches to Home so the result
  // is visible.
  const selectSpace = (filter: number | "my-notes") => {
    setSpaceFilter(filter);
    setActive("home");
  };

  const openSpaceNameDialog = (
    dialog: { mode: "create" } | { mode: "rename"; space: Space },
  ) => {
    setSpaceDialog(dialog);
    setSpaceName(dialog.mode === "rename" ? dialog.space.name : "");
    setSpaceError(null);
  };

  const submitSpaceName = async () => {
    if (spaceDialog === null) return;
    const name = spaceName.trim();
    if (name.length === 0) {
      setSpaceError(t("listen.spaces.nameEmpty"));
      return;
    }
    const res =
      spaceDialog.mode === "rename"
        ? await commands.renameListenSpace(spaceDialog.space.id, name)
        : await commands.createListenSpace(name);
    if (res.status === "error") {
      setSpaceError(res.error);
      return;
    }
    setSpaceDialog(null);
    setSpaceError(null);
    await loadSpaces();
  };

  const confirmDeleteSpace = async () => {
    if (deleteSpace === null) return;
    const res = await commands.deleteListenSpace(deleteSpace.id);
    if (res.status === "error") {
      setSpaceError(res.error);
      return;
    }
    // A deleted Space's meetings fall back to My Notes; leaving the filter on
    // its now-gone id would blank the list.
    if (spaceFilter === deleteSpace.id) setSpaceFilter(null);
    setDeleteSpace(null);
    setSpaceError(null);
    await loadSpaces();
  };

  const openMeeting = (meetingId: number) => {
    setHistoryMeetingId(meetingId);
    setActive("home");
  };

  // Stable so the drop overlay does not re-subscribe on every render.
  const handleDropped = useCallback((paths: string[]) => {
    // A session transcribes one file at a time, so the first dropped file
    // starts the import; the rest are dropped. Home opens its dictation view
    // for the pending import.
    const path = paths[0];
    if (!path) return;
    setPendingImportPath(path);
    setActive("home");
  }, []);

  // Stable for the settings footer, which never needs to re-bind. The
  // finished-session list is the Home module now.
  const showHistory = useCallback(() => setActive("home"), []);

  return (
    <div className="kiword-theme flex h-screen cursor-default bg-kw-bg-page text-kw-text-primary">
      <nav
        aria-label={t("listen.app.navAriaLabel")}
        className={cn(
          "relative flex shrink-0 select-none flex-col bg-kw-bg-card",
          immersive && "hidden",
        )}
        style={{ width: navCollapsed ? NAV_COLLAPSED_WIDTH : navWidth }}
      >
        {/* Top strip shares the page title bar's height and bottom border, so
            the logo and toggle sit in the same bar as the page title and the
            agent drawer controls. */}
        <div
          data-tauri-drag-region="deep"
          className={cn(
            "flex h-14 shrink-0 items-center border-b border-kw-border",
            navCollapsed ? "justify-center px-2" : "justify-between px-3",
          )}
        >
          {!navCollapsed && <KiwordLogo />}
          <KiwordButton
            type="button"
            variant="ghost"
            size="icon"
            onClick={toggleNav}
            aria-label={navToggleLabel}
            aria-expanded={!navCollapsed}
            title={navToggleLabel}
            className="h-8 w-8 shrink-0 text-kw-text-secondary"
          >
            {navCollapsed ? (
              <PanelLeftOpen className="h-4 w-4" aria-hidden="true" />
            ) : (
              <PanelLeftClose className="h-4 w-4" aria-hidden="true" />
            )}
          </KiwordButton>
        </div>
        <div
          className={cn(
            "flex flex-1 flex-col gap-1 p-3",
            navCollapsed && "items-center px-2",
          )}
        >
          {NAV_ITEMS.map(({ id, icon: Icon, labelKey }) => {
            // Home stands for the all-meetings view, so picking a Space moves
            // the highlight off Home and only one entry reads as current.
            const current =
              active === id && !(id === "home" && spaceFilter !== null);
            return (
              <KiwordButton
                key={id}
                variant="ghost"
                aria-current={current ? "page" : undefined}
                onClick={() => {
                  setActive(id);
                  if (id === "home") setSpaceFilter(null);
                }}
                className={cn(
                  "w-full justify-start gap-3 rounded-kw-md px-3 font-kw-body text-kw-text-secondary",
                  current &&
                    "bg-kw-primary-50 font-semibold text-kw-primary-600 dark:bg-kw-primary-500/10 dark:text-kw-primary-400",
                  navCollapsed && "hidden",
                )}
              >
                <Icon className="h-4 w-4 shrink-0" aria-hidden="true" />
                {t(labelKey)}
                {id === "skills" && <SkillsNavBadge />}
              </KiwordButton>
            );
          })}
          {/* Spaces (design §Decisions - UI placement): named collections plus
            the built-in "My Notes". "My Notes" is the NULL folder, so it has
            no rename/delete affordances. */}
          <div
            className={cn(
              "mt-3 flex flex-col gap-1 border-t border-kw-border pt-3",
              navCollapsed && "hidden",
            )}
          >
            <div className="flex items-center justify-between px-2">
              <h2 className="font-kw-body text-xs font-semibold uppercase tracking-wide text-kw-text-secondary">
                {t("listen.spaces.title")}
              </h2>
              <KiwordButton
                variant="ghost"
                size="icon"
                onClick={() => openSpaceNameDialog({ mode: "create" })}
                aria-label={t("listen.spaces.new")}
                className="h-6 w-6"
              >
                <FolderPlus className="h-4 w-4" aria-hidden="true" />
              </KiwordButton>
            </div>
            <KiwordButton
              variant="ghost"
              aria-current={
                active === "home" && spaceFilter === "my-notes"
                  ? "page"
                  : undefined
              }
              onClick={() => selectSpace("my-notes")}
              className={cn(
                "w-full justify-start gap-3 rounded-kw-md px-3 font-kw-body text-kw-text-secondary",
                active === "home" &&
                  spaceFilter === "my-notes" &&
                  "bg-kw-primary-50 font-semibold text-kw-primary-600 dark:bg-kw-primary-500/10 dark:text-kw-primary-400",
              )}
            >
              <Folder className="h-4 w-4 shrink-0" aria-hidden="true" />
              {t("listen.spaces.myNotes")}
            </KiwordButton>
            {spaces.map((space) => (
              <div key={space.id} className="relative flex items-center">
                <KiwordButton
                  variant="ghost"
                  aria-current={
                    active === "home" && spaceFilter === space.id
                      ? "page"
                      : undefined
                  }
                  onClick={() => selectSpace(space.id)}
                  className={cn(
                    "min-w-0 flex-1 justify-start gap-3 rounded-kw-md px-3 font-kw-body text-kw-text-secondary",
                    active === "home" &&
                      spaceFilter === space.id &&
                      "bg-kw-primary-50 font-semibold text-kw-primary-600 dark:bg-kw-primary-500/10 dark:text-kw-primary-400",
                  )}
                >
                  <Folder className="h-4 w-4 shrink-0" aria-hidden="true" />
                  <span className="truncate">{space.name}</span>
                </KiwordButton>
                <KiwordButton
                  variant="ghost"
                  size="icon"
                  onClick={() =>
                    setMenuSpaceId((prev) =>
                      prev === space.id ? null : space.id,
                    )
                  }
                  aria-label={t("listen.spaces.options", { name: space.name })}
                  aria-haspopup="menu"
                  aria-expanded={menuSpaceId === space.id}
                  className="h-6 w-6 shrink-0"
                >
                  <MoreHorizontal className="h-4 w-4" aria-hidden="true" />
                </KiwordButton>
                <KiwordDropdownMenu
                  isOpen={menuSpaceId === space.id}
                  onClose={() => setMenuSpaceId(null)}
                  align="bottom-end"
                  groups={[
                    {
                      items: [
                        {
                          id: "rename",
                          icon: Pencil,
                          label: t("listen.spaces.rename"),
                          onClick: () =>
                            openSpaceNameDialog({ mode: "rename", space }),
                        },
                        {
                          id: "delete",
                          icon: Trash2,
                          label: t("listen.spaces.delete"),
                          variant: "danger",
                          onClick: () => {
                            setSpaceError(null);
                            setDeleteSpace(space);
                          },
                        },
                      ],
                    },
                  ]}
                />
              </div>
            ))}
          </div>
        </div>
        {/* Right-edge divider for the nav: drag to resize, double-click to
            collapse or expand. The nav has no maximize state. */}
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label={t("listen.app.resizeSidebar")}
          aria-valuemin={NAV_COLLAPSED_WIDTH}
          aria-valuemax={NAV_MAX_WIDTH}
          aria-valuenow={
            navCollapsed ? NAV_COLLAPSED_WIDTH : Math.round(navWidth)
          }
          tabIndex={0}
          title={t("listen.app.resizeSidebarHint")}
          {...navResizeHandlers}
          className={cn(
            "absolute inset-y-0 right-0 z-20 w-1.5 translate-x-1/2 cursor-col-resize touch-none outline-none",
            "after:absolute after:inset-y-0 after:left-1/2 after:w-px after:-translate-x-1/2 after:bg-transparent after:transition-colors",
            "hover:after:bg-kw-primary-400 focus-visible:after:bg-kw-primary-500",
            navResizing && "after:bg-kw-primary-500",
          )}
        />
      </nav>
      <main className="min-w-0 flex-1 overflow-hidden">
        {active === "home" ? (
          // Home owns both the finished-session list and the dictation view (a
          // new session, a still-recording one reopened from the list, or a
          // dropped file imported as an offline session).
          <HomeModule
            openMeetingId={historyMeetingId}
            onMeetingOpened={() => setHistoryMeetingId(null)}
            onOpenSkills={() => setActive("skills")}
            pendingImportPath={pendingImportPath}
            onImportPathConsumed={() => setPendingImportPath(null)}
            onOpenModelSettings={() => {
              setSettingsSection("models");
              setActive("settings");
            }}
            onImmersiveChange={setImmersive}
            spaceFilter={spaceFilter}
            spaces={spaces}
          />
        ) : active === "agent-chat" ? (
          <div className="flex h-full min-h-0 flex-col bg-kw-bg-card">
            {/* Keeps the h-14 title row so the frameless window controls stay in
                the same place as on the other modules. */}
            <div
              data-tauri-drag-region="deep"
              className="flex h-14 shrink-0 items-stretch justify-end border-b border-kw-border"
            >
              <AppWindowControls />
            </div>
            <div className="min-h-0 flex-1">
              <AgentChatModule onOpenSkills={() => setActive("skills")} />
            </div>
          </div>
        ) : active === "settings" ? (
          <div className="flex h-full min-h-0 flex-col">
            <div
              data-tauri-drag-region="deep"
              className="flex h-14 shrink-0 items-stretch border-b border-kw-border bg-kw-bg-card"
            >
              <KiwordSettingsNav
                activeSection={settingsSection}
                onSectionChange={setSettingsSection}
              />
              <AppWindowControls />
            </div>
            <McpSettingsModule />
            {/* Redirect Handy's legacy --color-* variables to kw tokens for
                the embedded settings content and its footer; the nav above
                already speaks kw tokens natively (design §2.3). */}
            <div className="kiword-legacy-override flex min-h-0 flex-1 flex-col">
              {renderSettingsContent?.(settingsSection, {
                setSection: setSettingsSection,
                showHistory,
              })}
            </div>
          </div>
        ) : active === "skills" ? (
          <SkillLibrary onImmersiveChange={setImmersive} />
        ) : active === "people" ? (
          <PeopleModule
            onOpenMeeting={openMeeting}
            onImmersiveChange={setImmersive}
          />
        ) : null}
      </main>
      <Modal
        isOpen={spaceDialog !== null}
        onClose={() => {
          setSpaceDialog(null);
          setSpaceError(null);
        }}
        label={
          spaceDialog?.mode === "rename"
            ? t("listen.spaces.renameTitle")
            : t("listen.spaces.createTitle")
        }
        className="w-full max-w-sm"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {spaceDialog?.mode === "rename"
              ? t("listen.spaces.renameTitle")
              : t("listen.spaces.createTitle")}
          </h3>
          <input
            type="text"
            value={spaceName}
            onChange={(e) => setSpaceName(e.target.value)}
            placeholder={t("listen.spaces.namePlaceholder")}
            aria-label={t("listen.spaces.namePlaceholder")}
            onKeyDown={(e) => {
              if (e.key === "Enter") void submitSpaceName();
            }}
            className="mt-4 h-10 w-full rounded-kw-md border border-kw-border bg-kw-bg-page px-3 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500"
          />
          {spaceError && (
            <p role="alert" className="mt-2 text-sm text-kw-error">
              {spaceError}
            </p>
          )}
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton
              variant="outline"
              onClick={() => {
                setSpaceDialog(null);
                setSpaceError(null);
              }}
            >
              {t("listen.spaces.cancel")}
            </KiwordButton>
            <KiwordButton onClick={() => void submitSpaceName()}>
              {spaceDialog?.mode === "rename"
                ? t("listen.spaces.renameAction")
                : t("listen.spaces.createAction")}
            </KiwordButton>
          </div>
        </div>
      </Modal>
      <Modal
        isOpen={deleteSpace !== null}
        onClose={() => {
          setDeleteSpace(null);
          setSpaceError(null);
        }}
        label={t("listen.spaces.deleteTitle")}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.spaces.deleteTitle")}
          </h3>
          <p className="mt-2 text-sm text-kw-text-secondary">
            {t("listen.spaces.deleteBody", { name: deleteSpace?.name ?? "" })}
          </p>
          {spaceError && (
            <p role="alert" className="mt-2 text-sm text-kw-error">
              {spaceError}
            </p>
          )}
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton
              variant="outline"
              onClick={() => {
                setDeleteSpace(null);
                setSpaceError(null);
              }}
            >
              {t("listen.spaces.cancel")}
            </KiwordButton>
            <KiwordButton
              variant="danger"
              onClick={() => void confirmDeleteSpace()}
            >
              {t("listen.spaces.deleteConfirm")}
            </KiwordButton>
          </div>
        </div>
      </Modal>
      {/* A dropped file imports into a Listen meeting, not Handy's
          transcription history (openspec: add-listen-audio-import). Agent
          Chat handles its own drops as message attachments. */}
      <AppWindowChrome />
      {active !== "agent-chat" && <ListenDropOverlay onFiles={handleDropped} />}
      <CopyContextMenu />
    </div>
  );
}
