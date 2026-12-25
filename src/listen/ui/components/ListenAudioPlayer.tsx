import * as React from "react";
import { Pause, Play } from "lucide-react";
import { useTranslation } from "react-i18next";
import { cn } from "../utils/cn";
import { KiwordButton } from "./KiwordButton";

export interface ListenAudioPlayerHandle {
  /** Move the playhead to `seconds`, clamped into the media's range. */
  seek: (seconds: number) => void;
  play: () => void;
  pause: () => void;
}

export interface ListenAudioPlayerProps {
  /**
   * Asset-protocol URL of the recording. When the protocol's derived MIME type
   * is one the media element rejects (FLAC), the player re-wraps the bytes into
   * a playable blob before loading it.
   */
  src: string;
  /** Playhead position in seconds, as playback advances. */
  onTimeUpdate?: (seconds: number) => void;
  /** Whether the media is playing; fires on play, pause and end. */
  onPlayingChange?: (playing: boolean) => void;
  className?: string;
}

// "h:mm:ss" once the recording is an hour long, "m:ss" below that.
function formatClock(seconds: number): string {
  const total = Number.isFinite(seconds) && seconds > 0 ? Math.floor(seconds) : 0;
  const h = Math.floor(total / 3600);
  const m = String(Math.floor((total % 3600) / 60)).padStart(2, "0");
  const s = String(total % 60).padStart(2, "0");
  return h > 0 ? `${h}:${m}:${s}` : `${m}:${s}`;
}

// Tauri's asset protocol derives the MIME from the file header, which reports
// FLAC as "audio/x-flac". Chromium only decodes the canonical "audio/flac", so
// it silently refuses the stream. Returning the canonical type here asks the
// caller to re-wrap the bytes into a playable Blob; other formats stay as-is
// because the element can load them directly.
function canonicalMime(url: string): string | null {
  const path = url.split(/[?#]/)[0].toLowerCase();
  return path.endsWith(".flac") ? "audio/flac" : null;
}

// Listen's transcript player: a native `<audio>` element driven by a play/pause
// button and an inline scrubber, with an imperative `seek`/`play`/`pause` so a
// transcript line can drive the playhead. Position and duration are reported to
// the caller through the callbacks; the element itself is never shown.
export const ListenAudioPlayer = React.forwardRef<
  ListenAudioPlayerHandle,
  ListenAudioPlayerProps
>(({ src, onTimeUpdate, onPlayingChange, className }, ref) => {
  const { t } = useTranslation();
  const audioRef = React.useRef<HTMLAudioElement>(null);
  const [playing, setPlaying] = React.useState(false);
  const [current, setCurrent] = React.useState(0);
  const [duration, setDuration] = React.useState(0);
  const [objectUrl, setObjectUrl] = React.useState<string | null>(null);

  // When the source needs a corrected MIME, re-wrap its bytes into a Blob with
  // the canonical type and hand the element a blob: URL instead. Without this
  // the element has no decoder for "audio/x-flac" and stays silent.
  const mime = canonicalMime(src);
  React.useEffect(() => {
    if (!mime) return;
    let cancelled = false;
    let url: string | null = null;
    fetch(src)
      .then((response) => response.blob())
      .then((blob) => {
        if (cancelled) return;
        url = URL.createObjectURL(blob.slice(0, blob.size, mime));
        setObjectUrl(url);
      })
      .catch(() => {
        // Fall back to the original URL so a fetch failure is not masked.
        if (!cancelled) setObjectUrl(null);
      });
    return () => {
      cancelled = true;
      if (url) URL.revokeObjectURL(url);
    };
  }, [src, mime]);
  const playableSrc = mime ? objectUrl : src;

  // Latest callbacks live in refs so the media listeners bind once and never
  // capture a stale handler when the parent re-renders.
  const onTimeUpdateRef = React.useRef(onTimeUpdate);
  onTimeUpdateRef.current = onTimeUpdate;
  const onPlayingChangeRef = React.useRef(onPlayingChange);
  onPlayingChangeRef.current = onPlayingChange;

  const emitPlaying = React.useCallback((value: boolean) => {
    setPlaying(value);
    onPlayingChangeRef.current?.(value);
  }, []);

  React.useEffect(() => {
    const audio = audioRef.current;
    if (!audio) return;
    const handleTime = () => {
      setCurrent(audio.currentTime);
      onTimeUpdateRef.current?.(audio.currentTime);
    };
    const handleDuration = () => {
      setDuration(Number.isFinite(audio.duration) ? audio.duration : 0);
    };
    const handlePlay = () => emitPlaying(true);
    const handleStop = () => emitPlaying(false);
    audio.addEventListener("timeupdate", handleTime);
    audio.addEventListener("loadedmetadata", handleDuration);
    audio.addEventListener("durationchange", handleDuration);
    audio.addEventListener("play", handlePlay);
    audio.addEventListener("pause", handleStop);
    audio.addEventListener("ended", handleStop);
    return () => {
      audio.removeEventListener("timeupdate", handleTime);
      audio.removeEventListener("loadedmetadata", handleDuration);
      audio.removeEventListener("durationchange", handleDuration);
      audio.removeEventListener("play", handlePlay);
      audio.removeEventListener("pause", handleStop);
      audio.removeEventListener("ended", handleStop);
    };
  }, [emitPlaying]);

  React.useImperativeHandle(
    ref,
    () => ({
      seek: (seconds: number) => {
        const audio = audioRef.current;
        if (!audio) return;
        const upper = Number.isFinite(audio.duration) ? audio.duration : seconds;
        audio.currentTime = Math.max(0, Math.min(seconds, upper));
        setCurrent(audio.currentTime);
      },
      play: () => {
        audioRef.current?.play().catch(() => emitPlaying(false));
      },
      pause: () => audioRef.current?.pause(),
    }),
    [emitPlaying],
  );

  const toggle = () => {
    const audio = audioRef.current;
    if (!audio) return;
    if (audio.paused) audio.play().catch(() => emitPlaying(false));
    else audio.pause();
  };

  return (
    <div className={cn("flex items-center gap-3", className)}>
      <KiwordButton
        variant="ghost"
        size="icon"
        onClick={toggle}
        aria-label={t(
          playing
            ? "listen.history.playback.pause"
            : "listen.history.playback.play",
        )}
      >
        {playing ? (
          <Pause className="h-4 w-4" aria-hidden="true" />
        ) : (
          <Play className="h-4 w-4" aria-hidden="true" />
        )}
      </KiwordButton>
      <span className="shrink-0 tabular-nums text-xs text-kw-text-secondary">
        {formatClock(current)}
      </span>
      <input
        type="range"
        min={0}
        max={duration || 0}
        step={0.1}
        value={current}
        onChange={(event) => {
          const audio = audioRef.current;
          if (!audio) return;
          audio.currentTime = Number(event.target.value);
          setCurrent(audio.currentTime);
        }}
        aria-label={t("listen.history.playback.seek")}
        className="h-1 min-w-0 flex-1 cursor-pointer accent-kw-primary-500"
      />
      <span className="shrink-0 tabular-nums text-xs text-kw-text-secondary">
        {formatClock(duration)}
      </span>
      <audio
        ref={audioRef}
        src={playableSrc ?? undefined}
        preload="metadata"
        className="hidden"
      />
    </div>
  );
});
ListenAudioPlayer.displayName = "ListenAudioPlayer";
