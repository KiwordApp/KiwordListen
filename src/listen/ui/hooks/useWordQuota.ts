import { useCallback, useMemo } from "react";

/**
 * Local stub for word quota tracking.
 *
 * There is no quota enforcement in this repository (no billing system,
 * see proposal Non-Goals), so the quota is never exceeded and refresh
 * is a no-op kept for interface compatibility with FeatureGate.
 */
export function useWordQuota() {
  const refresh = useCallback(async () => {}, []);

  return useMemo(() => ({ isExceeded: false, refresh }), [refresh]);
}
