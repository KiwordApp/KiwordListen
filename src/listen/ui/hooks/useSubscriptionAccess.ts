import { useMemo } from "react";

/**
 * Local stub for subscription access.
 *
 * This repository ships no billing/subscription system (see proposal
 * Non-Goals), so every feature is fully accessible. The real implementation
 * lives in the commercial build; this stub keeps the FeatureGate interface
 * stable for future integration.
 */
export function useSubscriptionAccess() {
  return useMemo(() => ({ hasAccess: true, isFree: false }), []);
}
