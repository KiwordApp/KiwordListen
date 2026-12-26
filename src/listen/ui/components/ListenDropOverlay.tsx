import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { FileAudio } from "lucide-react";
import { getCurrentWebview } from "@tauri-apps/api/webview";

interface ListenDropOverlayProps {
  /** Called with the dropped file paths, to import them as a session. */
  onFiles: (paths: string[]) => void;
}

// Window-wide drop target for the kiword shell (openspec:
// add-listen-audio-import). It is Listen's own overlay rather than Handy's
// FileDropOverlay so a dropped file lands in a Listen meeting instead of
// Handy's transcription history, and it speaks kw tokens rather than Handy's
// legacy colour variables.
export function ListenDropOverlay({ onFiles }: ListenDropOverlayProps) {
  const { t } = useTranslation();
  const [dragging, setDragging] = useState(false);

  useEffect(() => {
    const unlisten = getCurrentWebview().onDragDropEvent((event) => {
      const { payload } = event;
      if (payload.type === "enter") {
        setDragging(payload.paths.length > 0);
      } else if (payload.type === "leave") {
        setDragging(false);
      } else if (payload.type === "drop") {
        setDragging(false);
        if (payload.paths.length > 0) onFiles(payload.paths);
      }
    });
    return () => {
      void unlisten.then((dispose) => dispose());
    };
  }, [onFiles]);

  if (!dragging) return null;

  return (
    <div className="pointer-events-none fixed inset-0 z-50 bg-kw-bg-page/85 p-3">
      <div className="flex h-full w-full flex-col items-center justify-center gap-2 rounded-kw-lg border-2 border-dashed border-kw-primary-600 text-center">
        <FileAudio
          className="h-11 w-11 text-kw-primary-600 dark:text-kw-primary-400"
          aria-hidden="true"
        />
        <p className="font-kw-body text-base font-semibold text-kw-text-primary">
          {t("listen.meeting.importDropTitle")}
        </p>
        <p className="text-sm text-kw-text-secondary">
          {t("listen.meeting.importDropDescription")}
        </p>
      </div>
    </div>
  );
}
