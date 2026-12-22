import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Copy } from "lucide-react";
import { KiwordButton } from "./KiwordButton";

// The WebView2 default right-click menu carries browser chrome (Back, Forward,
// Reload, Inspect) that does not belong in an app window. Replace it with a
// single Copy item, shown only while text is selected; elsewhere the
// right-click yields nothing. Mounted once by the shell.
export function CopyContextMenu() {
  const { t } = useTranslation();
  const [at, setAt] = useState<{ x: number; y: number } | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const onContextMenu = (e: MouseEvent) => {
      // Always suppress the native menu, even with nothing to copy.
      e.preventDefault();
      const hasSelection = !!window.getSelection()?.toString().trim();
      setAt(hasSelection ? { x: e.clientX, y: e.clientY } : null);
    };
    // A press outside the menu dismisses it; inside is left to the item's click.
    const onPointerDown = (e: PointerEvent) => {
      if (menuRef.current?.contains(e.target as Node)) return;
      setAt(null);
    };
    const dismiss = () => setAt(null);
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setAt(null);
    };
    window.addEventListener("contextmenu", onContextMenu);
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("scroll", dismiss, true);
    window.addEventListener("resize", dismiss);
    window.addEventListener("blur", dismiss);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("contextmenu", onContextMenu);
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("scroll", dismiss, true);
      window.removeEventListener("resize", dismiss);
      window.removeEventListener("blur", dismiss);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, []);

  if (!at) return null;

  const copy = () => {
    const text = window.getSelection()?.toString();
    if (text) void navigator.clipboard.writeText(text);
    setAt(null);
  };

  // Keep the menu inside the viewport near the pointer.
  const left = Math.min(at.x, window.innerWidth - 160);
  const top = Math.min(at.y, window.innerHeight - 44);

  return (
    <div
      ref={menuRef}
      role="menu"
      style={{ left, top }}
      className="fixed z-50 min-w-40 rounded-kw-md border border-kw-border bg-kw-bg-card p-1 shadow-kw-sm"
    >
      <KiwordButton
        role="menuitem"
        variant="ghost"
        size="sm"
        onClick={copy}
        className="w-full justify-start gap-2 px-2 font-kw-body"
      >
        <Copy className="h-4 w-4 shrink-0" aria-hidden="true" />
        {t("common.copy")}
      </KiwordButton>
    </div>
  );
}
