import React from "react";
import { cn } from "../../utils/cn";

// Bundled brand icon asset (copied from handy_core/src-tauri/icons/icon.png).
import brandLogoUrl from "../../assets/icon.png";
// Brand wordmark; intentionally not translated.
const brandName = "Listen";

export const KiwordLogo = ({
  className,
  size = 40,
}: {
  className?: string;
  /** Icon box side length in px; the wordmark scales proportionally. */
  size?: number;
}) => {
  return (
    <div
      className={cn(
        "flex items-center justify-center gap-2 font-bold tracking-tight select-none",
        className,
      )}
    >
      <div
        className="grid shrink-0 place-items-center overflow-hidden rounded-kw-lg bg-kw-primary-500 shadow-kw-sm"
        style={{ width: size, height: size }}
      >
        <img
          src={brandLogoUrl}
          alt={brandName}
          className="h-full w-full object-contain"
        />
      </div>
      <span
        className="whitespace-nowrap text-kw-text-primary"
        style={{ fontSize: Math.round(size), lineHeight: 1 }}
      >
        {brandName}
      </span>
    </div>
  );
};
