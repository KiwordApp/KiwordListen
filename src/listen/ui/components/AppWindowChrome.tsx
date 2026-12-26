import { useEffect, useState, type ReactNode } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { platform } from "@tauri-apps/plugin-os";
import { Copy, Minus, Square, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { cn } from "../utils/cn";

// On Windows the main window is created frameless (see src-tauri/src/lib.rs)
// so the brand shows only once, in the sidebar. Each module's title bar keeps
// the h-14 height of the sidebar header and hosts the window controls; other
// platforms keep their native chrome.
function useFrameless(): boolean {
  const [frameless] = useState(() => {
    try {
      return platform() === "windows";
    } catch {
      return false;
    }
  });
  return frameless;
}

/** Whether the shell owns the window chrome on this platform. */
export function useFramelessWindow(): boolean {
  return useFrameless();
}

type ResizeDirection =
  | "East"
  | "North"
  | "NorthEast"
  | "NorthWest"
  | "South"
  | "SouthEast"
  | "SouthWest"
  | "West";

// Invisible edge and corner handles; frameless Win32 windows lose their native
// resize borders, so each edge calls back into Tauri's resize-drag helper.
const RESIZE_HANDLES: ReadonlyArray<{
  direction: ResizeDirection;
  className: string;
}> = [
  {
    direction: "North",
    className: "left-2 right-2 top-0 h-[3px] cursor-ns-resize",
  },
  {
    direction: "South",
    className: "bottom-0 left-2 right-2 h-[3px] cursor-ns-resize",
  },
  {
    direction: "West",
    className: "bottom-2 left-0 top-2 w-[3px] cursor-ew-resize",
  },
  {
    direction: "East",
    className: "bottom-2 right-0 top-2 w-[3px] cursor-ew-resize",
  },
  {
    direction: "NorthWest",
    className: "left-0 top-0 h-1.5 w-1.5 cursor-nwse-resize",
  },
  {
    direction: "NorthEast",
    className: "right-0 top-0 h-1.5 w-1.5 cursor-nesw-resize",
  },
  {
    direction: "SouthWest",
    className: "bottom-0 left-0 h-1.5 w-1.5 cursor-nesw-resize",
  },
  {
    direction: "SouthEast",
    className: "bottom-0 right-0 h-1.5 w-1.5 cursor-nwse-resize",
  },
];

function WindowControlButton({
  label,
  close = false,
  onClick,
  children,
}: {
  label: string;
  close?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      onClick={onClick}
      className={cn(
        "grid h-full w-11 place-items-center transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-kw-primary-500",
        close
          ? "text-kw-text-secondary hover:bg-kw-error hover:text-kw-white"
          : "text-kw-text-secondary hover:bg-kw-bg-hover hover:text-kw-text-primary",
      )}
    >
      {children}
    </button>
  );
}

/** Minimize / maximize / close for the frameless Windows window. Rendered at
 *  the far right of each module's h-14 title bar; a no-op on other platforms. */
export function AppWindowControls({ className }: { className?: string }) {
  const frameless = useFrameless();
  const { t } = useTranslation();
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (!frameless) return;
    const win = getCurrentWindow();
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    const sync = () => {
      void win
        .isMaximized()
        .then((value) => {
          if (!cancelled) setMaximized(value);
        })
        .catch(() => {});
    };
    sync();
    void win
      .onResized(sync)
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [frameless]);

  if (!frameless) return null;

  const win = getCurrentWindow();

  return (
    <div className={cn("flex h-full shrink-0 items-stretch", className)}>
      <WindowControlButton
        label={t("listen.app.window.minimize")}
        onClick={() => void win.minimize()}
      >
        <Minus className="h-4 w-4" aria-hidden="true" />
      </WindowControlButton>
      <WindowControlButton
        label={
          maximized
            ? t("listen.app.window.restore")
            : t("listen.app.window.maximize")
        }
        onClick={() => void win.toggleMaximize()}
      >
        {maximized ? (
          <Copy className="h-3.5 w-3.5" aria-hidden="true" />
        ) : (
          <Square className="h-3.5 w-3.5" aria-hidden="true" />
        )}
      </WindowControlButton>
      <WindowControlButton
        label={t("common.close")}
        close
        onClick={() => void win.close()}
      >
        <X className="h-4 w-4" aria-hidden="true" />
      </WindowControlButton>
    </div>
  );
}

function ResizeHandles() {
  const win = getCurrentWindow();
  return (
    <div className="pointer-events-none fixed inset-0 z-[90]">
      {RESIZE_HANDLES.map(({ direction, className }) => (
        <div
          key={direction}
          className={cn("pointer-events-auto absolute", className)}
          onMouseDown={(event) => {
            if (event.button !== 0) return;
            event.preventDefault();
            void win.startResizeDragging(direction);
          }}
        />
      ))}
    </div>
  );
}

/** Window-edge resize handles for the frameless Windows window. Mount once at
 *  the app root; a no-op on other platforms. */
export function AppWindowChrome() {
  const frameless = useFrameless();
  if (!frameless) return null;
  return <ResizeHandles />;
}
