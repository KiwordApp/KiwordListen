import React, { useEffect, useRef } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { CloseButton } from "./CloseButton";

interface ModalProps {
  isOpen: boolean;
  onClose: () => void;
  children: React.ReactNode;
  className?: string;
  label: string;
}

export const Modal: React.FC<ModalProps> = ({
  isOpen,
  onClose,
  children,
  label,
  className = "w-[90vw] h-[90vh] max-w-6xl",
}) => {
  const { t } = useTranslation();
  const dialogRef = useRef<HTMLDivElement>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    if (!isOpen) return;
    const previousFocus = document.activeElement as HTMLElement | null;
    const dialog = dialogRef.current;
    dialog?.focus();
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onCloseRef.current();
      } else if (e.key === "Tab" && dialog) {
        const controls = Array.from(dialog.querySelectorAll<HTMLElement>(
          'button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), a[href], [tabindex]:not([tabindex="-1"])',
        )).filter((element) => element.getClientRects().length > 0);
        if (!controls.length) {
          e.preventDefault();
          dialog.focus();
        } else if (e.shiftKey && (document.activeElement === controls[0] || document.activeElement === dialog)) {
          e.preventDefault();
          controls[controls.length - 1].focus();
        } else if (!e.shiftKey && document.activeElement === controls[controls.length - 1]) {
          e.preventDefault();
          controls[0].focus();
        }
      }
    };

    document.addEventListener("keydown", handleKeyDown);

    return () => {
      document.removeEventListener("keydown", handleKeyDown);
      previousFocus?.focus();
    };
  }, [isOpen]);

  if (!isOpen) return null;

  // Portal to the body so the overlay always sizes against the viewport.
  // Ancestors that establish containment (for example `container-type`) would
  // otherwise become the containing block for fixed positioning and clip it.
  return createPortal(
    <div className="fixed inset-0 z-[100] flex items-center justify-center bg-black/28 p-4 kiword-theme">
      <div className="absolute inset-0" />
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={label}
        tabIndex={-1}
        className={`relative flex flex-col overflow-hidden rounded-kw-xl bg-kw-bg-page shadow-kw-2xl ring-1 ring-kw-border ${className}`}
        onClick={(e) => e.stopPropagation()}
      >
        <CloseButton
          onClick={onClose}
          ariaLabel={t("common.close")}
          className="z-[110]"
        />
        <div className="flex-1 overflow-auto">{children}</div>
      </div>
    </div>,
    document.body,
  );
};
