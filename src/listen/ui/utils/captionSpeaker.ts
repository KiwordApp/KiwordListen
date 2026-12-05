// Speaker names for streaming caption lines (meeting main view and status
// overlay share it).
//
// The caption worker sends no name, so the UI stamps each line with the live
// talker label. That label is only a guess at arrival time: the backend
// attributes every final line over its own time span when it persists it, so
// a final line shows the persisted row's name instead.

/** The part of a persisted transcript row the lookup needs. */
export interface PersistedRow {
  start_ms: number;
  end_ms: number;
  speaker?: string | null;
}

/**
 * Name a caption line carries after one of its events. The label stamped
 * while the line was first spoken sticks: the final event lands in the pause
 * after the speech and would otherwise name whoever is "live" then. An empty
 * placeholder stays unnamed, it is created in a pause too.
 */
export function stampCaptionSpeaker(
  sent: string | undefined,
  stamped: string | undefined,
  text: string,
  live: string | null,
): string {
  return sent?.trim() || stamped || (text.trim() ? live : null) || "";
}

/**
 * Name of the persisted row covering a caption line, or `undefined` while no
 * row does yet. A row without a name answers with an empty name: the persisted
 * attribution is authoritative. Rows merge same-speaker lines, so a line may
 * start inside a row; the later row wins at a shared boundary.
 */
export function persistedSpeaker(
  rows: readonly PersistedRow[],
  startMs: number,
): string | undefined {
  for (let i = rows.length - 1; i >= 0; i--) {
    const row = rows[i];
    if (row.start_ms <= startMs && startMs <= row.end_ms) {
      return row.speaker?.trim() ?? "";
    }
  }
  return undefined;
}
