// Month-grid calendar for the History list: a trigger button plus a
// right-aligned popover that jumps the list to the day a past meeting started
// on. Frontend-only — the day marks come from the meetings History already
// loads, so there is no calendar endpoint and no new dependency.
//
// Days are local throughout: keys come from `getFullYear()/getMonth()/getDate()`
// (never `toISOString().slice(0, 10)`, which shifts the day outside UTC), cells
// from `new Date(year, month, day)` so a DST change cannot move them, and labels
// from `Intl.DateTimeFormat`. Weekday columns stay Sunday-first from a fixed
// reference week instead of `Intl.Locale.getWeekInfo`, which the project's
// `ES2021.Intl` lib does not declare.

import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { CalendarDays, ChevronLeft, ChevronRight } from "lucide-react";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { cn } from "@listen/ui/utils/cn";

/** Local calendar day of a Unix-millisecond timestamp, as `year-month-day`. */
export function localDayKey(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`;
}

function dayKeyOf(year: number, month: number, day: number): string {
  return `${year}-${month + 1}-${day}`;
}

/** Year and month (0-based) to show first: the selected day's, else today's. */
function monthOf(dayKey: string | null): { year: number; month: number } {
  if (dayKey !== null) {
    const [year, month] = dayKey.split("-").map(Number);
    return { year, month: month - 1 };
  }
  const now = new Date();
  return { year: now.getFullYear(), month: now.getMonth() };
}

// A month always fits six weeks of seven columns; leading and trailing blanks
// keep each weekday in its own column.
const CELLS_PER_WEEK = 7;
const WEEKS_IN_GRID = 6;

export function HistoryCalendar({
  markedDays,
  selectedDay,
  onSelectDay,
}: {
  /** Local day keys (`localDayKey`) that hold at least one meeting. */
  markedDays: Set<string>;
  /** Filtered local day key, or `null` when the list is not filtered by date. */
  selectedDay: string | null;
  onSelectDay: (day: string) => void;
}) {
  const { t, i18n } = useTranslation();
  const [open, setOpen] = useState(false);
  const [view, setView] = useState(() => monthOf(selectedDay));
  const rootRef = useRef<HTMLDivElement>(null);

  // Reopening returns to the selected month (or today) so a month the user
  // browsed and left behind is not what they see next time.
  useEffect(() => {
    if (open) setView(monthOf(selectedDay));
  }, [open, selectedDay]);

  // Outside click and Escape dismiss, following the dropdown's own contract.
  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: MouseEvent) => {
      if (!rootRef.current?.contains(event.target as Node)) setOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [open]);

  const locale = i18n.language || undefined;

  // 2021-01-03 is a Sunday, so seven consecutive fixed dates label the
  // Sunday-first columns in the user's language.
  const weekdayLabels = useMemo(() => {
    const format = new Intl.DateTimeFormat(locale, { weekday: "short" });
    return Array.from({ length: CELLS_PER_WEEK }, (_, i) =>
      format.format(new Date(2021, 0, 3 + i)),
    );
  }, [locale]);

  const monthLabel = useMemo(
    () =>
      new Intl.DateTimeFormat(locale, {
        month: "long",
        year: "numeric",
      }).format(new Date(view.year, view.month, 1)),
    [locale, view.year, view.month],
  );

  const dayFormat = useMemo(
    () =>
      new Intl.DateTimeFormat(locale, {
        weekday: "long",
        year: "numeric",
        month: "long",
        day: "numeric",
      }),
    [locale],
  );

  const cells = useMemo(() => {
    const leading = new Date(view.year, view.month, 1).getDay();
    const daysInMonth = new Date(view.year, view.month + 1, 0).getDate();
    return Array.from(
      { length: CELLS_PER_WEEK * WEEKS_IN_GRID },
      (_, index) => {
        const day = index - leading + 1;
        return day >= 1 && day <= daysInMonth ? day : null;
      },
    );
  }, [view.year, view.month]);

  const shiftMonth = (delta: number) =>
    setView((prev) => {
      const moved = new Date(prev.year, prev.month + delta, 1);
      return { year: moved.getFullYear(), month: moved.getMonth() };
    });

  return (
    <div className="relative" ref={rootRef}>
      <KiwordButton
        variant="ghost"
        size="icon"
        className={cn(
          selectedDay !== null &&
            "text-kw-primary-600 dark:text-kw-primary-400",
        )}
        onClick={() => setOpen((prev) => !prev)}
        aria-label={t("listen.history.calendar.open")}
        aria-haspopup="dialog"
        aria-expanded={open}
      >
        <CalendarDays className="h-4 w-4" aria-hidden="true" />
      </KiwordButton>
      {open && (
        <KiwordCard
          role="dialog"
          aria-label={t("listen.history.calendar.open")}
          className="absolute right-0 top-full z-20 mt-2 w-72 p-3"
        >
          <div className="mb-2 flex items-center justify-between gap-2">
            <KiwordButton
              variant="ghost"
              size="icon"
              className="h-8 w-8"
              onClick={() => shiftMonth(-1)}
              aria-label={t("listen.history.calendar.previousMonth")}
            >
              <ChevronLeft className="h-4 w-4" aria-hidden="true" />
            </KiwordButton>
            <span className="text-sm font-medium text-kw-text-primary">
              {monthLabel}
            </span>
            <KiwordButton
              variant="ghost"
              size="icon"
              className="h-8 w-8"
              onClick={() => shiftMonth(1)}
              aria-label={t("listen.history.calendar.nextMonth")}
            >
              <ChevronRight className="h-4 w-4" aria-hidden="true" />
            </KiwordButton>
          </div>
          <div className="grid grid-cols-7 gap-1">
            {weekdayLabels.map((label, index) => (
              <span
                key={`weekday-${index}`}
                className="py-1 text-center text-xs text-kw-text-secondary"
              >
                {label}
              </span>
            ))}
            {cells.map((day, index) => {
              if (day === null) {
                return <span key={`blank-${index}`} aria-hidden="true" />;
              }
              const key = dayKeyOf(view.year, view.month, day);
              const marked = markedDays.has(key);
              const selected = selectedDay === key;
              const label = dayFormat.format(
                new Date(view.year, view.month, day),
              );
              return (
                <KiwordButton
                  key={key}
                  variant="ghost"
                  size="icon"
                  className={cn(
                    "relative h-8 w-8 rounded-kw-full text-xs",
                    selected &&
                      "bg-kw-primary-500 text-kw-white hover:bg-kw-primary-600",
                  )}
                  onClick={() => {
                    onSelectDay(key);
                    setOpen(false);
                  }}
                  aria-label={
                    marked
                      ? `${label}, ${t("listen.history.calendar.hasSessions")}`
                      : label
                  }
                  aria-pressed={selected}
                >
                  {day}
                  {marked && (
                    <span
                      aria-hidden="true"
                      className={cn(
                        "absolute bottom-0.5 h-1 w-1 rounded-kw-full",
                        selected ? "bg-kw-white" : "bg-kw-primary-500",
                      )}
                    />
                  )}
                </KiwordButton>
              );
            })}
          </div>
          {/* View-only: returns to the current month without touching the
              selected date, so it never changes what the list shows. */}
          <div className="mt-2 flex justify-end">
            <KiwordButton
              variant="ghost"
              className="h-auto px-2 py-1 text-xs text-kw-primary-600 dark:text-kw-primary-400"
              onClick={() => setView(monthOf(null))}
            >
              {t("listen.history.calendar.today")}
            </KiwordButton>
          </div>
        </KiwordCard>
      )}
    </div>
  );
}
