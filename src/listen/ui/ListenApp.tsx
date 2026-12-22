import { SkillLibrary } from "@listen/features/skills/SkillLibrary";
import { SkillsNavBadge } from "@listen/features/skills/SkillsNavBadge";
import {
  checkSkillCatalog,
  warmSkillCatalog,
} from "@listen/features/skills/skillCatalogStore";
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import {
  BookUser,
  History,
  House,
  Mic,
  Settings,
  type LucideIcon,
} from "lucide-react";
import { SECTIONS_CONFIG, type SidebarSection } from "@/components/Sidebar";
import { useSettings } from "@/hooks/useSettings";
import { HistoryModule } from "@listen/features/history/HistoryModule";
import { HomeModule } from "@listen/features/home/HomeModule";
import { MeetingModule } from "@listen/features/meeting/MeetingModule";
import { McpSettingsModule } from "@listen/features/mcp-settings/McpSettingsModule";
import { PeopleModule } from "@listen/features/people/PeopleModule";
import { KiwordButton } from "./components/KiwordButton";
import { KiwordLogo } from "./components/icons/KiwordLogo";
import { ListenDropOverlay } from "./components/ListenDropOverlay";
import { CopyContextMenu } from "./components/CopyContextMenu";
import { cn } from "./utils/cn";

// Top-level kiword shell (design §3.4 ①): the whole product is kiword. The
// Settings module re-draws the sub-navigation here so Handy's Sidebar (logo,
// History entry) never renders, while section content is rendered by App.tsx
// through the renderSettingsContent callback.
// Meeting/Lecture/Dictation/History/People are in-app navigation modules,
// not separate OS windows.
export type ListenModule =
  "home" | "meeting" | "history" | "skills" | "people" | "settings";

const NAV_ITEMS: ReadonlyArray<{
  id: ListenModule;
  icon: LucideIcon;
  labelKey: string;
}> = [
  { id: "home", icon: House, labelKey: "listen.app.nav.home" },
  { id: "meeting", icon: Mic, labelKey: "listen.app.nav.dictation" },
  { id: "history", icon: History, labelKey: "listen.app.nav.history" },
  { id: "people", icon: BookUser, labelKey: "listen.app.nav.people" },
  { id: "skills", icon: BookUser, labelKey: "listen.skills.title" },
  { id: "settings", icon: Settings, labelKey: "listen.app.nav.settings" },
];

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
  /** Leave Settings and open the History module. */
  showHistory: () => void;
}

// Sub-navigation for the Settings module: same visual language as the
// top-level nav, without Handy's logo and without the History entry.
function KiwordSettingsNav({
  activeSection,
  onSectionChange,
}: {
  activeSection: SidebarSection;
  onSectionChange: (section: SidebarSection) => void;
}) {
  const { t } = useTranslation();
  const { settings } = useSettings();

  // History is hidden on purpose: the kiword shell owns its own History
  // module, so a second history entry inside Settings was confusing. This is
  // a kiword product decision, not an upstream bug — do not "restore" it.
  const sections = Object.entries(SECTIONS_CONFIG).filter(
    ([id, config]) => id !== "history" && config.enabled(settings),
  );

  return (
    <div className="flex select-none items-center gap-1 overflow-x-auto border-b border-kw-border px-4 py-2">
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
                "bg-kw-bg-hover text-kw-primary-600 font-semibold",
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
  const [settingsSection, setSettingsSection] =
    useState<SidebarSection>("general");
  // A meeting the People page asked History to open (D7); consumed once History
  // has switched to that detail.
  const [historyMeetingId, setHistoryMeetingId] = useState<number | null>(null);
  // A file dropped onto the window, to import as an offline meeting. The
  // Meeting module consumes it once (openspec: add-listen-audio-import).
  const [pendingImportPath, setPendingImportPath] = useState<string | null>(
    null,
  );

  const openMeeting = (meetingId: number) => {
    setHistoryMeetingId(meetingId);
    setActive("history");
  };

  // Stable so the drop overlay does not re-subscribe on every render.
  const handleDropped = useCallback((paths: string[]) => {
    // A session transcribes one file at a time, so the first dropped file
    // starts the import; the rest are dropped.
    const path = paths[0];
    if (!path) return;
    setPendingImportPath(path);
    setActive("meeting");
  }, []);

  // Stable for the settings footer, which never needs to re-bind.
  const showHistory = useCallback(() => setActive("history"), []);

  return (
    <div className="kiword-theme flex h-screen cursor-default bg-kw-bg-page text-kw-text-primary">
      <nav
        aria-label={t("listen.app.navAriaLabel")}
        className={cn(
          "flex w-56 shrink-0 select-none flex-col gap-1 border-e border-kw-border bg-kw-bg-card p-3",
          immersive && "hidden",
        )}
      >
        <div className="px-2 pb-4 pt-2">
          <KiwordLogo />
        </div>
        {NAV_ITEMS.map(({ id, icon: Icon, labelKey }) => (
          <KiwordButton
            key={id}
            variant="ghost"
            aria-current={active === id ? "page" : undefined}
            onClick={() => setActive(id)}
            className={cn(
              "w-full justify-start gap-3 rounded-kw-md px-3 font-kw-body text-kw-text-secondary",
              active === id &&
                "bg-kw-bg-hover text-kw-primary-600 font-semibold",
            )}
          >
            <Icon className="h-4 w-4 shrink-0" aria-hidden="true" />
            {t(labelKey)}
            {id === "skills" && <SkillsNavBadge />}
          </KiwordButton>
        ))}
      </nav>
      <main className="min-w-0 flex-1 overflow-hidden">
        {active === "home" ? (
          <HomeModule />
        ) : active === "settings" ? (
          <div className="flex h-full min-h-0 flex-col">
            <McpSettingsModule />
            <KiwordSettingsNav
              activeSection={settingsSection}
              onSectionChange={setSettingsSection}
            />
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
        ) : active === "meeting" ? (
          // A completed session opens its own transcript in History (design
          // §State Model); without a meeting id it falls back to the list.
          <MeetingModule
            onSessionComplete={(meetingId) =>
              meetingId === null ? setActive("history") : openMeeting(meetingId)
            }
            onOpenModelSettings={() => {
              setSettingsSection("models");
              setActive("settings");
            }}
            pendingImportPath={pendingImportPath}
            onImportPathConsumed={() => setPendingImportPath(null)}
            onImmersiveChange={setImmersive}
          />
        ) : active === "history" ? (
          <HistoryModule
            openMeetingId={historyMeetingId}
            onMeetingOpened={() => setHistoryMeetingId(null)}
            onOpenSkills={() => setActive("skills")}
            onImmersiveChange={setImmersive}
          />
        ) : active === "people" ? (
          <PeopleModule
            onOpenMeeting={openMeeting}
            onImmersiveChange={setImmersive}
          />
        ) : null}
      </main>
      {/* A dropped file imports into a Listen meeting, not Handy's
          transcription history (openspec: add-listen-audio-import). */}
      <ListenDropOverlay onFiles={handleDropped} />
      <CopyContextMenu />
    </div>
  );
}
