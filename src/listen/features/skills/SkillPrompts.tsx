import { FileText, Copy } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import { KiwordButton } from "../../ui/components/KiwordButton";

type Source = { id: string; name: string; version: string; sha256: string };
const previews = new Map<string, string>();

/** Reads an official Skill's body with its frontmatter stripped. */
export async function readOfficialBody(skill: Source): Promise<string> {
  const raw = await invoke<string>("read_listen_skill_prompt", {
    id: skill.id,
    version: skill.version,
  });
  return raw.replace(/^---\r?\n[\s\S]*?\r?\n---(?:\r?\n|$)/, "").trim();
}

export function OfficialPrompt({
  skill,
}: {
  skill: Source;
}) {
  const { t } = useTranslation();
  const label = (k: string) => t("listen.skills." + k);
  const [body, setBody] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  async function perform(action: "view" | "copy") {
    setBusy(true);
    setNotice("");
    try {
      let text = previews.get(skill.sha256);
      if (text === undefined) {
        text = await readOfficialBody(skill);
        previews.set(skill.sha256, text);
      }
      setBody(text);
      if (action === "copy") {
        try {
          await navigator.clipboard.writeText(text);
          setNotice("promptCopied");
        } catch {
          setNotice("promptCopyFailed");
        }
      }
    } catch {
      setNotice("promptLoadFailed");
    } finally {
      setBusy(false);
    }
  }
  return (
    <section className="skill-prompt-panel">
      <header>
        <h4>
          <FileText size={16} aria-hidden="true" />
          {label("officialPrompt")}
        </h4>
        {body === undefined && (
          <KiwordButton
            variant="ghost"
            disabled={busy}
            onClick={() => void perform("view")}
          >
            {label(busy ? "working" : "viewPrompt")}
          </KiwordButton>
        )}
      </header>
      <div className="skill-prompt-actions">
        <KiwordButton
          variant="outline"
          disabled={busy}
          onClick={() => void perform("copy")}
        >
          <Copy size={15} />
          {label("copyOfficial")}
        </KiwordButton>
      </div>
      {notice && <p role="status">{label(notice)}</p>}
      {body !== undefined && <pre>{body}</pre>}
    </section>
  );
}
