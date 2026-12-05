// Lazy boundary around KiwordEditor so BlockNote and its CSS stay in a
// separate chunk, loaded only when a history detail view is opened. The
// skeleton fallback is shared by both detail editors.

import { lazy, Suspense } from "react";
import type { KiwordEditorProps } from "@listen/ui/components/KiwordEditor";

const KiwordEditor = lazy(() => import("@listen/ui/components/KiwordEditor"));

function EditorSkeleton() {
  return (
    <div className="space-y-2 p-4" aria-hidden="true">
      <div className="h-4 w-1/3 animate-pulse rounded-kw-sm bg-kw-bg-hover" />
      <div className="h-3 w-full animate-pulse rounded-kw-sm bg-kw-bg-hover" />
      <div className="h-3 w-5/6 animate-pulse rounded-kw-sm bg-kw-bg-hover" />
      <div className="h-3 w-2/3 animate-pulse rounded-kw-sm bg-kw-bg-hover" />
    </div>
  );
}

export function LazyKiwordEditor(props: KiwordEditorProps) {
  return (
    <Suspense fallback={<EditorSkeleton />}>
      <KiwordEditor {...props} />
    </Suspense>
  );
}
