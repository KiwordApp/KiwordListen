import type { TFunction } from "i18next";
import type { CaptureProcess, SessionMode } from "@/bindings";

export function captureSourceLabel(
  t: TFunction,
  mode: SessionMode,
  source?: CaptureProcess | null,
  full = false,
  micUnavailable = false,
) {
  if (!source) return t(`listen.capture.${micUnavailable ? "lecture" : mode}`);
  const app = source.executable_name.replace(/\.exe$/i, "");
  const name =
    full && source.window_title ? `${app} · ${source.window_title}` : app;
  if (micUnavailable) return t("listen.capture.micUnavailable", { app: name });
  return mode === "lecture" ? name : t("listen.capture.mixed", { app: name });
}
