// Home module: the app's landing page. It combines the finished-session list
// with a dictation entry, per the product decision to fold "Dictation" into
// Home. The list is the (former) History module; "New dictation" opens the
// meeting module as a second-level view. A session that is still recording
// stays pinned at the top of the list, and opening it re-enters that view
// (the meeting module rehydrates the live session from the backend).

import { useCallback, useEffect, useState } from "react";
import type { Space } from "@/bindings";
import { AgentCommandBar } from "@listen/features/home/AgentCommandBar";
import { HistoryModule } from "@listen/features/history/HistoryModule";
import type { SpaceFilter } from "@listen/features/history/HistoryModule";
import { MeetingModule } from "@listen/features/meeting/MeetingModule";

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
  // Whether the list has a meeting detail open. The bottom-docked command bar
  // hides then, where it would cover the transcript; the list reports this
  // through the same channel the shell uses to hide its navigation.
  const [detailOpen, setDetailOpen] = useState(false);

  useEffect(() => {
    if (pendingImportPath !== null) setView("dictation");
  }, [pendingImportPath]);

  const closeDictation = useCallback(() => setView("list"), []);

  // Keep a stable identity: the list re-runs its layout effect whenever this
  // callback changes, so an inline arrow would fire it on every render.
  const handleImmersiveChange = useCallback(
    (immersive: boolean) => {
      setDetailOpen(immersive);
      onImmersiveChange?.(immersive);
    },
    [onImmersiveChange],
  );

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
    <div className="relative flex h-full min-h-0 flex-col">
      <div className="min-h-0 flex-1">
        <HistoryModule
          openMeetingId={revealMeetingId ?? openMeetingId}
          onMeetingOpened={() => {
            setRevealMeetingId(null);
            onMeetingOpened?.();
          }}
          onOpenSkills={onOpenSkills}
          onImmersiveChange={handleImmersiveChange}
          onNewDictation={() => {
            setRevealMeetingId(null);
            setView("dictation");
          }}
          onOpenLiveDictation={() => setView("dictation")}
          spaceFilter={spaceFilter}
          spaces={spaces}
        />
      </div>
      {/* The agent command bar is docked to the bottom and floats over the
          list, so it never takes a block out of the content area (the list
          reserves room for it with its own bottom padding). It stays on the
          first-level list view only — the dictation view returns above this
          point, and an open meeting detail hides it. */}
      {!detailOpen && (
        <div className="pointer-events-none absolute inset-x-0 bottom-0 z-10 px-6 pb-6">
          <div className="pointer-events-auto">
            <AgentCommandBar onOpenSkills={onOpenSkills} />
          </div>
        </div>
      )}
    </div>
  );
}
