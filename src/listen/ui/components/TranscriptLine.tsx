import * as React from "react";
import { CircleUserRound } from "lucide-react";
import { useTranslation } from "react-i18next";
import { cn } from "../utils/cn";
import { formatTimestamp } from "../utils/formatTimestamp";

export interface TranscriptLineProps {
  startMs: number;
  speaker: string;
  text: string;
  isSpeakerChange: boolean;
  /**
   * When true the line is the currently rewriting caption tail, so we render
   * the text in a faded/italic style to signal "still being refined".
   */
  isTentative?: boolean;
  animateIn?: boolean;
  className?: string;
}

// Shared rendering unit used by both the meeting main view and the
// status-overlay expanded panel. Keeps timestamp formatting, speaker
// grouping feedback, and motion behaviour strictly identical.
export function TranscriptLine({
  startMs,
  speaker,
  text,
  isSpeakerChange,
  isTentative,
  animateIn,
  className,
}: TranscriptLineProps) {
  const { t } = useTranslation();
  const rawSpeaker = speaker.trim();
  const hasSpeaker = rawSpeaker.length > 0;
  const speakerForAccessibility = hasSpeaker
    ? rawSpeaker
    : t("listen.history.unknownSpeaker");
  const timestamp = formatTimestamp(startMs);

  // Screen-reader friendly composite phrase. The visual timestamp + pill
  // are decorative only (aria-hidden) so assistive tech reads once.
  const accessible = `${timestamp}, ${speakerForAccessibility}: ${text}`;

  return (
    <div
      role="group"
      className={cn(
        "group flex gap-3 text-[14px] leading-[1.55] select-text",
        isSpeakerChange ? "mt-3" : "mt-1",
        animateIn ? "kw-transcript-line-in" : undefined,
        className,
      )}
    >
      <span className="sr-only">{accessible}</span>

      {/* Leading wall-clock timestamp — tabular digits so the column never
          jitters. Wide enough for the full HH:mm:ss form. */}
      <span
        aria-hidden="true"
        className={cn(
          "shrink-0 tabular-nums",
          "min-w-[64px] text-right text-[12px] text-kw-text-muted",
          "font-[var(--kw-font-body)]",
        )}
        style={{ fontFeatureSettings: '"tnum"' }}
      >
        {timestamp}
      </span>

      <div className="min-w-0 flex-1">
        <div className="mb-0.5 flex items-center gap-2">
          {/*
            Speaker pill:
              * Has a name → icon + name (full opacity on first line of a
                new speaker, dimmed on consecutive lines so repeats reduce
                visual noise).
              * Unknown name → compact icon-only pill. No text, no
                "unknown speaker" label so users don't get anxious about
                misattribution. Still fully accessible via the sr-only
                composite phrase above.
          */}
          <span
            aria-hidden="true"
            role="presentation"
            className={cn(
              "inline-flex h-5 items-center rounded-kw-full py-0.5",
              "text-[11px] font-medium",
              "bg-kw-bg-hover text-kw-text-secondary",
              "font-[var(--kw-font-body)]",
              hasSpeaker ? "gap-1.5 px-2.5" : "w-5 justify-center px-0",
              !(isSpeakerChange && hasSpeaker) && "opacity-60",
            )}
          >
            <CircleUserRound className="h-3.5 w-3.5" aria-hidden="true" />
            {hasSpeaker && <span>{rawSpeaker}</span>}
          </span>
        </div>

        <p
          aria-hidden="true"
          className={cn(
            "whitespace-pre-wrap break-words",
            "text-kw-text-primary",
            "font-[var(--kw-font-body)]",
            // Tentative lines are the still-rewriting tail; italic + mild
            // opacity tells the user "this wording may change".
            isTentative && "italic opacity-75",
          )}
        >
          {text || "\u00A0"}
        </p>
      </div>
    </div>
  );
}
