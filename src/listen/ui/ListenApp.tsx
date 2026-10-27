import { useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import {
  BookUser,
  History,
  Mic,
  Presentation,
  Settings,
  Users,
  type LucideIcon,
} from "lucide-react";
import { SECTIONS_CONFIG, type SidebarSection } from "@/components/Sidebar";
import { useSettings } from "@/hooks/useSettings";
import { HistoryModule } from "@listen/features/history/HistoryModule";
import { MeetingModule } from "@listen/features/meeting/MeetingModule";
import { McpSettingsModule } from "@listen/features/mcp-settings/McpSettingsModule";
import { SpeakersModule } from "@listen/features/speakers/SpeakersModule";
import { KiwordButton } from "./components/KiwordButton";
import { KiwordLogo } from "./components/icons/KiwordLogo";
import { cn } from "./utils/cn";

// Top-level kiword shell (design §3.4 ①): the whole product is kiword. The
// Settings module re-draws the sub-navigation here so Handy's Sidebar (logo,
// History entry) never renders, while section content is rendered by App.tsx
// through the renderSettingsContent callback.
// Meeting/Lecture/Dictation/History/Speakers are in-app navigation modules,
// not separate OS windows.
export type ListenModule =
  | "meeting"
  | "lecture"
  | "dictation"
  | "history"
  | "speakers"
  | "settings";

const NAV_ITEMS: ReadonlyArray<{
  id: ListenModule;
  icon: LucideIcon;
  labelKey: string;
}> = [
  { id: "meeting", icon: Users, labelKey: "listen.app.nav.meeting" },
  { id: "lecture", icon: Presentation, labelKey: "listen.app.nav.lecture" },
  { id: "dictation", icon: Mic, labelKey: "listen.app.nav.dictation" },
  { id: "history", icon: History, labelKey: "listen.app.nav.history" },
  { id: "speakers", icon: BookUser, labelKey: "listen.app.nav.speakers" },
  { id: "settings", icon: Settings, labelKey: "listen.app.nav.settings" },
];

interface ListenAppProps {
  /** Renders one settings section's content; owned by App.tsx because the
   *  debug section needs its onboarding-preview state. */
  renderSettingsContent?: (section: SidebarSection) => ReactNode;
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

  // History is hidden on purpose: the Home module already owns transcription
  // history, so a second history entry inside Settings was confusing. This is
  // a kiword product decision, not an upstream bug — do not "restore" it.
  const sections = Object.entries(SECTIONS_CONFIG).filter(
    ([id, config]) => id !== "history" && config.enabled(settings),
  );

  return (
    <div className="flex items-center gap-1 overflow-x-auto border-b border-kw-border px-4 py-2">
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
                "bg-kw-bg-hover text-kw-text-primary",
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
  const [active, setActive] = useState<ListenModule>("meeting");
  const [settingsSection, setSettingsSection] =
    useState<SidebarSection>("general");

  return (
    <div className="kiword-theme flex h-screen cursor-default select-none bg-kw-bg-page text-kw-text-primary">
      <nav
        aria-label={t("listen.app.navAriaLabel")}
        className="flex w-56 shrink-0 flex-col gap-1 border-e border-kw-border bg-kw-bg-card p-3"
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
              active === id && "bg-kw-bg-hover text-kw-text-primary",
            )}
          >
            <Icon className="h-4 w-4 shrink-0" aria-hidden="true" />
            {t(labelKey)}
          </KiwordButton>
        ))}
      </nav>
      <main className="min-w-0 flex-1 overflow-hidden">
        {active === "settings" ? (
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
              {renderSettingsContent?.(settingsSection)}
            </div>
          </div>
        ) : active === "meeting" ? (
          // A completed session routes to History (design §State Model).
          <MeetingModule
            initialMode={active}
            onSessionComplete={() => setActive("history")}
          />
        ) : active === "history" ? (
          <HistoryModule />
        ) : active === "speakers" ? (
          <SpeakersModule />
        ) : active === "lecture" || active === "dictation" ? (
          // Lecture and dictation share the meeting module; they only differ
          // by which capture tracks are enabled (design §Capture Modes)
          // and the default speaker (Unknown Speaker instead of UIA).
          // The mode picker inside MeetingModule lets users switch between
          // any of the three pre-session modes regardless of nav entry.
          <MeetingModule
            initialMode={active}
            onSessionComplete={() => setActive("history")}
          />
        ) : null}
      </main>
    </div>
  );
}
