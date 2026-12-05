import { BlockNoteEditor } from "@blocknote/core";
import {
  ar,
  de,
  en,
  es,
  fr,
  he,
  it,
  ja,
  ko,
  nl,
  pl,
  pt,
  ru,
  uk,
  vi,
  zh,
  zhTW,
  type Dictionary,
} from "@blocknote/core/locales";
import { BlockNoteView } from "@blocknote/mantine";
import {
  BasicTextStyleButton,
  BlockTypeSelect,
  CreateLinkButton,
  FormattingToolbar,
  FormattingToolbarController,
  NestBlockButton,
  UnnestBlockButton,
} from "@blocknote/react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  kiwordCodec,
  schema,
  type KiwordCodec,
  type KwBlock,
} from "@listen/ui/utils/kiwordMarkdown";

import "@blocknote/mantine/style.css";
// Unlayered --bn-* → kw-* mapping; must come after the framework styles.
import "./kiwordEditor.css";

// Listen ships its own Inter font (theme/fonts.css); BlockNote's Inter import
// is intentionally skipped.

/** Autosave fires this long after the last edit, like the live Meeting textarea. */
const SETTLE_DELAY_MS = 1500;

export interface KiwordEditorProps {
  /** Builds the initial document once, before the editor is created. The
   *  result becomes `initialContent`, omitted when empty, so loading is
   *  neither an undo step nor a change event. */
  initialBlocks: (codec: KiwordCodec) => KwBlock[];
  /** Accessible name for the editor element. */
  ariaLabel: string;
  /** Placeholder shown while the document is empty (from i18next). */
  placeholder?: string;
  /** Called 1.5 s after the last change, and once on unmount when changes
   *  are pending (layout-effect cleanup, before the view is torn down). */
  onSettled: (document: KwBlock[], codec: KiwordCodec) => void;
  /** Reports whether the document has changes not yet handed to `onSettled`
   *  (true on the first change, false when the settle write happens). */
  onPendingChange?: (pending: boolean) => void;
}

// Same allowlist as MarkdownContent.tsx: only schemes the OS opener can
// safely handle.
const isSafeUrl = (url: string): boolean => {
  try {
    return ["http:", "https:", "mailto:"].includes(new URL(url).protocol);
  } catch {
    return false;
  }
};

// BlockNote locales matching the app's translation languages; anything else
// falls back to English.
const DICTIONARIES: Record<string, Dictionary> = {
  ar,
  de,
  en,
  es,
  fr,
  he,
  it,
  ja,
  ko,
  nl,
  pl,
  pt,
  ru,
  uk,
  vi,
  zh,
  "zh-tw": zhTW,
};

function resolveDictionary(language: string, placeholder?: string): Dictionary {
  const lang = language.toLowerCase();
  const locale = DICTIONARIES[lang] ?? DICTIONARIES[lang.split("-")[0]] ?? en;
  if (placeholder === undefined) {
    return locale;
  }
  return {
    ...locale,
    placeholders: { ...locale.placeholders, emptyDocument: placeholder },
  };
}

// Resolves the active palette the same way as handy_core theme.ts: the root
// `data-theme` override wins, otherwise the OS preference. BlockNoteView's
// default follows the OS only, so it must be told explicitly.
function resolveColorScheme(): "light" | "dark" {
  const attr = document.documentElement.dataset.theme;
  if (attr === "light" || attr === "dark") {
    return attr;
  }
  return window.matchMedia("(prefers-color-scheme: dark)").matches
    ? "dark"
    : "light";
}

function useColorScheme(): "light" | "dark" {
  const [scheme, setScheme] = useState(resolveColorScheme);
  useLayoutEffect(() => {
    const root = document.documentElement;
    const observer = new MutationObserver(() => setScheme(resolveColorScheme()));
    observer.observe(root, { attributes: true, attributeFilter: ["data-theme"] });
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const onMediaChange = () => setScheme(resolveColorScheme());
    media.addEventListener("change", onMediaChange);
    return () => {
      observer.disconnect();
      media.removeEventListener("change", onMediaChange);
    };
  }, []);
  return scheme;
}

// Formatting toolbar trimmed to what survives markdown: no color, alignment,
// or underline buttons. The block-type select auto-filters to the restricted
// schema.
function renderFormattingToolbar() {
  return (
    <FormattingToolbar>
      <BlockTypeSelect key="blockTypeSelect" />
      <BasicTextStyleButton basicTextStyle="bold" key="boldStyleButton" />
      <BasicTextStyleButton basicTextStyle="italic" key="italicStyleButton" />
      <BasicTextStyleButton basicTextStyle="strike" key="strikeStyleButton" />
      <BasicTextStyleButton basicTextStyle="code" key="codeStyleButton" />
      <NestBlockButton key="nestBlockButton" />
      <UnnestBlockButton key="unnestBlockButton" />
      <CreateLinkButton key="createLinkButton" />
    </FormattingToolbar>
  );
}

const KiwordEditor = ({
  initialBlocks,
  ariaLabel,
  placeholder,
  onSettled,
  onPendingChange,
}: KiwordEditorProps) => {
  const { i18n } = useTranslation();
  const colorScheme = useColorScheme();

  // The editor (and everything below) is created exactly once; the frozen
  // refs keep the first-render values without re-creating the editor.
  const initialBlocksRef = useRef(initialBlocks);
  const ariaLabelRef = useRef(ariaLabel);
  const placeholderRef = useRef(placeholder);
  const languageRef = useRef(i18n.language);

  const editor = useMemo(() => {
    const blocks = initialBlocksRef.current(kiwordCodec);
    return BlockNoteEditor.create({
      schema,
      ...(blocks.length > 0 ? { initialContent: blocks } : {}),
      dictionary: resolveDictionary(languageRef.current, placeholderRef.current),
      links: {
        isValidLink: isSafeUrl,
        onClick: (event) => {
          const href = (event.target as HTMLElement | null)?.closest?.("a")
            ?.href;
          if (href && isSafeUrl(href)) {
            void openUrl(href).catch((error) =>
              console.error("Failed to open link:", error),
            );
          }
        },
      },
      domAttributes: { editor: { "aria-label": ariaLabelRef.current } },
    });
  }, []);

  // Debounced autosave: mark pending on every change, settle 1.5 s after the
  // last one, and flush on unmount through the layout-effect cleanup below.
  const onSettledRef = useRef(onSettled);
  onSettledRef.current = onSettled;
  const onPendingChangeRef = useRef(onPendingChange);
  onPendingChangeRef.current = onPendingChange;
  const pendingRef = useRef(false);
  const timerRef = useRef<number>();

  const setPending = useCallback((pending: boolean) => {
    pendingRef.current = pending;
    onPendingChangeRef.current?.(pending);
  }, []);

  const settle = useCallback(() => {
    if (timerRef.current !== undefined) {
      window.clearTimeout(timerRef.current);
      timerRef.current = undefined;
    }
    if (!pendingRef.current) {
      return;
    }
    setPending(false);
    onSettledRef.current(editor.document, kiwordCodec);
  }, [editor, setPending]);

  useLayoutEffect(() => {
    const unsubscribe = editor.onChange(() => {
      if (!pendingRef.current) {
        setPending(true);
      }
      if (timerRef.current !== undefined) {
        window.clearTimeout(timerRef.current);
      }
      timerRef.current = window.setTimeout(settle, SETTLE_DELAY_MS);
    });
    return () => {
      unsubscribe();
      settle(); // flush pending changes before the view is torn down
    };
  }, [editor, settle, setPending]);

  return (
    <div className="kw-editor">
      <BlockNoteView editor={editor} theme={colorScheme}>
        <FormattingToolbarController formattingToolbar={renderFormattingToolbar} />
      </BlockNoteView>
    </div>
  );
};

export default KiwordEditor;
