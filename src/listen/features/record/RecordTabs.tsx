// Tab bar for record surfaces (live session + history detail): Transcript,
// My Note, AI Summary, Todo List. Presentational and stateless: the active
// id is controlled by the caller, and only the active panel is mounted (a
// tab switch unmounts the previous one, reusing the editor's unmount
// flush). Keyboard: arrow keys / Home / End move both focus and selection
// (roving tabindex). No editor or codec imports here.

import { useRef } from "react";
import type { KeyboardEvent, ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ListChecks, Mic, Pencil, Sparkles } from "lucide-react";
import type { LucideIcon } from "lucide-react";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { cn } from "@listen/ui/utils/cn";

// Ordered tab ids: Transcript is first and the caller's default.
const TAB_IDS = ["transcript", "myNote", "aiSummary", "todoList"] as const;

export type RecordTabId = (typeof TAB_IDS)[number];

// One icon per tab, reusing the icons each panel already shows in its empty
// state, so a tab and the surface it opens read as the same thing.
const TAB_ICONS: Record<RecordTabId, LucideIcon> = {
  transcript: Mic,
  myNote: Pencil,
  aiSummary: Sparkles,
  todoList: ListChecks,
};

interface RecordTabsProps {
  /** Currently selected tab (controlled). */
  active: RecordTabId;
  /** Selection change from a click or keyboard activation. */
  onChange: (id: RecordTabId) => void;
  /** Panels keyed by tab id; only the active one is mounted. */
  panels: Record<RecordTabId, ReactNode>;
  /**
   * Controls shown at the right end of the tab row, on the same line as the
   * tabs. The history detail puts its transcript filters here so the filters
   * cost no extra row above the lines.
   */
  actions?: ReactNode;
  /**
   * Fill the parent's height and let the active panel own the scroll, instead
   * of growing with its content. The history detail uses this so the tab bar
   * and the transcript header stay fixed while only the lines scroll.
   */
  fillHeight?: boolean;
}

export function RecordTabs({
  active,
  onChange,
  panels,
  actions,
  fillHeight = false,
}: RecordTabsProps) {
  const { t } = useTranslation();
  // Roving tabindex focus management: refs to every tab button.
  const tabRefs = useRef<Partial<Record<RecordTabId, HTMLButtonElement | null>>>(
    {},
  );

  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    const idx = TAB_IDS.indexOf(active);
    let next: number;
    switch (event.key) {
      case "ArrowRight":
        next = (idx + 1) % TAB_IDS.length;
        break;
      case "ArrowLeft":
        next = (idx - 1 + TAB_IDS.length) % TAB_IDS.length;
        break;
      case "Home":
        next = 0;
        break;
      case "End":
        next = TAB_IDS.length - 1;
        break;
      default:
        return;
    }
    event.preventDefault();
    const id = TAB_IDS[next];
    if (id !== active) onChange(id);
    tabRefs.current[id]?.focus();
  };

  return (
    <div className={cn(fillHeight && "flex flex-1 min-h-0 flex-col")}>
      <div className="flex shrink-0 items-center gap-3">
        <div
          role="tablist"
          className="flex w-fit shrink-0 items-center gap-1 rounded-kw-lg border border-kw-border bg-kw-bg-page p-1"
        >
          {TAB_IDS.map((id) => {
            const Icon = TAB_ICONS[id];
            return (
              <KiwordButton
                key={id}
                ref={(el) => {
                  tabRefs.current[id] = el;
                }}
                variant="ghost"
                role="tab"
                id={`record-tab-${id}`}
                aria-selected={active === id}
                aria-controls={`record-panel-${id}`}
                tabIndex={active === id ? 0 : -1}
                onClick={() => onChange(id)}
                onKeyDown={onKeyDown}
                className={cn(
                  "h-7 gap-1.5 rounded-kw-md px-3 text-xs font-medium focus-visible:ring-1 focus-visible:ring-offset-0",
                  active === id
                    ? "bg-kw-bg-card text-kw-text-primary shadow-kw-sm hover:bg-kw-bg-card"
                    : "text-kw-text-secondary hover:bg-transparent hover:text-kw-text-primary",
                )}
              >
                <Icon className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                {t(`listen.record.tabs.${id}`)}
              </KiwordButton>
            );
          })}
        </div>
        {actions && (
          <div className="ml-auto flex min-w-0 flex-wrap items-center justify-end gap-2">
            {actions}
          </div>
        )}
      </div>
      <div
        role="tabpanel"
        id={`record-panel-${active}`}
        aria-labelledby={`record-tab-${active}`}
        className={cn("mt-4", fillHeight && "min-h-0 flex-1 overflow-y-auto")}
      >
        {panels[active]}
      </div>
    </div>
  );
}
