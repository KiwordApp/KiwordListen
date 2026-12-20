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
  /** A URL the media element can load (an asset-protocol URL from the backend). */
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
      <audio ref={audioRef} src={src} preload="metadata" className="hidden" />
    </div>
  );
});
ListenAudioPlayer.displayName = "ListenAudioPlayer";
