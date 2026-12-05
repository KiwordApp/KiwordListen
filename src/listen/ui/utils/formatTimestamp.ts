// Format an absolute wall-clock time (epoch ms) as a local 24-hour clock
// string (HH:mm:ss). Zero-padded digits keep the column width stable in
// tabular lists, and the fixed 24-hour form avoids locale AM/PM surprises.
export function formatTimestamp(ms: number): string {
  if (!Number.isFinite(ms)) {
    return "--:--:--";
  }

  const date = new Date(ms);
  const hh = String(date.getHours()).padStart(2, "0");
  const mm = String(date.getMinutes()).padStart(2, "0");
  const ss = String(date.getSeconds()).padStart(2, "0");
  return `${hh}:${mm}:${ss}`;
}
