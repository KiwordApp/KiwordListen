// Home module: the app's landing page. It combines the finished-session list
// with a dictation entry, per the product decision to fold "Dictation" into
// Home. The list is the (former) History module; "New dictation" opens the
// meeting module as a second-level view. A session that is still recording
// stays pinned at the top of the list, and opening it re-enters that view
// (the meeting module rehydrates the live session from the backend).

import { useCallback, useEffect, useState } from "react";
import type { Space } from "@/bindings";
import { cn } from "@listen/ui/utils/cn";
import {
  AgentDrawerBody,
  AgentDrawerHeader,
  AgentDrawerResizeHandle,
  useAgentDrawerLayout,
} from "@listen/features/home/AgentCommandBar";
import { HistoryModule } from "@listen/features/history/HistoryModule";
import type { SpaceFilter } from "@listen/features/history/HistoryModule";
import { MeetingModule } from "@listen/features/meeting/MeetingModule";
import {
  AppWindowControls,
  useFramelessWindow,
} from "@listen/ui/components/AppWindowChrome";

type HomeView = "list" | "dictation";

export function HomeModule({
  openMeetingId = null,
  onMeetingOpened,
  onOpenSkills,
  pendingImportPath = null,
  onImportPathConsumed,
  onOpenModelSettings,
  onImmersiveChange,
  spaceFilter = null,
  spaces = [],
}: {
  /** A meeting the People page asked to open; consumed once by the list. */
  openMeetingId?: number | null;
  onMeetingOpened?: () => void;
  /** Opens the Skills plaza from the list's detail view and the command bar. */
  onOpenSkills?: () => void;
  /** A file dropped onto the app, to import as an offline session. Opening
   *  the dictation view routes it through the same import path as the picker. */
  pendingImportPath?: string | null;
  onImportPathConsumed?: () => void;
  /** Opens Settings → Models from the dictation view's model-missing block. */
  onOpenModelSettings?: () => void;
  onImmersiveChange?: (immersive: boolean) => void;
  /** The collection the list is narrowed to (`null` = all meetings). */
  spaceFilter?: SpaceFilter;
  /** Every Space, so rows can offer "move to Space". */
  spaces?: Space[];
}) {
  // A dropped file opens the dictation view on mount instead of flashing the
  // list first; the effect below covers a drop while Home is already mounted.
  const [view, setView] = useState<HomeView>(() =>
    pendingImportPath !== null ? "dictation" : "list",
  );
  // The finished session to reveal in the list after a session completes, so
  // its transcript opens instead of dropping the user back on the list.
  const [revealMeetingId, setRevealMeetingId] = useState<number | null>(null);
  // The agent drawer shares Home's title bar and sits beside its content; its
  // resize/collapse/maximize state is remembered across launches.
  const drawer = useAgentDrawerLayout();
  const drawerCollapsed = drawer.mode === "collapsed";
  // On the frameless Windows window the controls overlay the top-right corner
  // of the shared title bar, so Home's title-bar region reserves that width.
  const frameless = useFramelessWindow();

  useEffect(() => {
    if (pendingImportPath !== null) setView("dictation");
  }, [pendingImportPath]);

  const closeDictation = useCallback(() => setView("list"), []);

  if (view === "dictation") {
    return (
      <MeetingModule
        onBack={closeDictation}
        onSessionComplete={(meetingId) => {
          if (meetingId !== null) setRevealMeetingId(meetingId);
          setView("list");
        }}
        onOpenModelSettings={onOpenModelSettings}
        pendingImportPath={pendingImportPath}
        onImportPathConsumed={onImportPathConsumed}
        onImmersiveChange={onImmersiveChange}
        // A session started while a Space is open is filed into it (task 4.3);
        // "My Notes" and the all-meetings Home view file it unfiled.
        initialFolderId={typeof spaceFilter === "number" ? spaceFilter : null}
      />
    );
  }

  return (
    <div ref={drawer.containerRef} className="h-full min-h-0">
      {/* The agent chat drawer docks to the right of the Home list and an open
          meeting's transcript detail. Its header shares the page title bar
          with History, so the conversation gets the full height below it; the
          divider resizes it (drag to the far edge maximizes, double-click
          collapses). The dictation view returns above this point and has no
          drawer. */}
      <HistoryModule
        openMeetingId={revealMeetingId ?? openMeetingId}
        onMeetingOpened={() => {
          setRevealMeetingId(null);
          onMeetingOpened?.();
        }}
        onOpenSkills={onOpenSkills}
        onImmersiveChange={onImmersiveChange}
        onNewDictation={() => {
          setRevealMeetingId(null);
          setView("dictation");
        }}
        onOpenLiveDictation={() => setView("dictation")}
        spaceFilter={spaceFilter}
        spaces={spaces}
        sideMaximized={drawer.mode === "maximized"}
        sideHeader={
          drawerCollapsed ? (
            <div
              className={cn(
                "flex shrink-0 items-center border-s border-kw-border ps-1.5",
                frameless ? "pe-[132px]" : "pe-1.5",
              )}
            >
              <AgentDrawerHeader mode="collapsed" layout={drawer} />
            </div>
          ) : (
            <div
              className={cn(
                "relative flex shrink-0 items-center border-s border-kw-border transition-[width] duration-200 ease-out",
                drawer.dragging && "transition-none",
                frameless && "pe-[132px]",
              )}
              style={{ width: drawer.width }}
            >
              <AgentDrawerHeader mode={drawer.mode} layout={drawer} />
              <AgentDrawerResizeHandle layout={drawer} />
            </div>
          )
        }
        sideContent={
          <div
            className={cn(
              "relative flex min-h-0 shrink-0 transition-[width] duration-200 ease-out",
              drawer.dragging && "transition-none",
            )}
            style={{ width: drawer.width }}
          >
            <div
              className={cn(
                "flex h-full min-h-0 w-full flex-col overflow-hidden border-s border-kw-border bg-kw-bg-card",
                drawerCollapsed && "border-s-0",
              )}
            >
              <AgentDrawerBody
                onOpenSkills={onOpenSkills}
                active={!drawerCollapsed}
              />
            </div>
            {!drawerCollapsed && <AgentDrawerResizeHandle layout={drawer} />}
          </div>
        }
      />
      <AppWindowControls className="fixed right-0 top-0 z-[80] h-14" />
    </div>
  );
}
