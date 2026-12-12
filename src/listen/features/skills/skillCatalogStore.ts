import { useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { SkillSnapshot } from "@/bindings";

type CatalogState = {
  snapshot?: SkillSnapshot;
  refreshing: boolean;
  problem: string;
};

let state: CatalogState = { refreshing: false, problem: "" };
const listeners = new Set<() => void>();
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => listeners.delete(listener);
};
function publish(update: Partial<CatalogState>) {
  state = { ...state, ...update };
  listeners.forEach((listener) => listener());
}
export function useSkillCatalog() {
  return useSyncExternalStore(subscribe, () => state);
}

let revision = 0;
export async function readSkillSnapshot() {
  const current = ++revision;
  const snapshot = await invoke<SkillSnapshot>("listen_skill_snapshot");
  if (current === revision) publish({ snapshot });
}

let refresh: Promise<void> | undefined;
export function refreshSkills() {
  if (refresh) return refresh;
  publish({ refreshing: true, problem: "" });
  refresh = (async () => {
    try {
      await invoke("refresh_listen_skills");
      await readSkillSnapshot();
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      publish({
        problem: message === "GitHub HTTP 404" ? "noRelease" : "syncFailed",
      });
    } finally {
      refresh = undefined;
      publish({ refreshing: false });
    }
  })();
  return refresh;
}

const catalogMaxAge = 6 * 3600_000;

export async function checkSkillCatalog() {
  const checked = state.snapshot?.cache?.checked;
  if (!checked || Date.now() - checked * 1000 >= catalogMaxAge)
    await refreshSkills();
}

// Load the durable snapshot once per session before checking its age.
let startup: Promise<void> | undefined;
export function warmSkillCatalog() {
  return (startup ??= (async () => {
    try {
      await readSkillSnapshot();
    } catch {
      // A refresh can also recover a missing local snapshot.
    }
    await checkSkillCatalog();
  })());
}
