import React from "react";
import { cn } from "../utils/cn";

interface KiwordSwitchProps {
  checked: boolean;
  /** Toggle callback; the component itself is stateless. */
  onChange: (next: boolean) => void;
  /** Accessible name (copy comes from i18next). */
  label: string;
  /** Optional element id used by `aria-describedby`. */
  describedBy?: string;
  disabled?: boolean;
  /** Saving in progress: show a spinner and disable without flipping `checked`. */
  busy?: boolean;
  className?: string;
}

/**
 * Controlled switch (`button[role="switch"]`), ported from Kiword so both
 * products share the same toggle styling and accessibility contract.
 */
export const KiwordSwitch: React.FC<KiwordSwitchProps> = ({
  checked,
  onChange,
  label,
  describedBy,
  disabled = false,
  busy = false,
  className,
}) => {
  const isDisabled = disabled || busy;
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      aria-describedby={describedBy}
      disabled={isDisabled}
      onClick={() => onChange(!checked)}
      className={cn(
        "relative h-6 w-11 shrink-0 rounded-kw-full transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-kw-primary-500 focus-visible:ring-offset-2",
        checked ? "bg-kw-primary-500" : "bg-kw-gray-300 dark:bg-kw-gray-700",
        isDisabled ? "cursor-not-allowed opacity-50" : "cursor-pointer",
        className,
      )}
    >
      <span
        className={cn(
          "absolute top-0.5 start-0.5 h-5 w-5 rounded-kw-full bg-kw-white shadow transition-transform",
          checked && "translate-x-5 rtl:-translate-x-5",
        )}
      />
      {busy && (
        <span className="absolute inset-0 flex items-center justify-center">
          <span className="h-4 w-4 animate-spin rounded-kw-full border-2 border-kw-white border-t-transparent" />
        </span>
      )}
    </button>
  );
};
