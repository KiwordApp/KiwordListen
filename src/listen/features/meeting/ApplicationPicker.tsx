import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Check, RefreshCw, Search } from "lucide-react";
import { CaptureAppIcon } from "@listen/ui/components/CaptureAppIcon";
import type { CaptureProcess } from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";

const meetings: Record<string, string> = {
  "ms-teams": "Microsoft Teams",
  teams: "Microsoft Teams",
  zoom: "Zoom",
  webex: "Webex",
  ciscocollabhost: "Webex",
  webexmta: "Webex Meetings",
  wemeetapp: "腾讯会议 / VooV Meeting",
  voovmeeting: "VooV Meeting",
  feishu: "飞书",
  lark: "Lark",
  dingtalk: "钉钉 / DingTalk",
};
function appInfo(p: CaptureProcess) {
  const exe = p.executable_name.replace(/\.exe$/i, "");
  const key = exe.toLowerCase();
  const name = meetings[key] ?? exe;
  const browserMeeting =
    /^(chrome|msedge|firefox|brave|opera|arc)$/.test(key) &&
    /google meet|meet\s*[-–·]\s*[a-z]{3}-[a-z]{4}-[a-z]{3}|microsoft teams|zoom meeting|webex meet/i.test(
      p.window_title,
    );
  return { p, name, meeting: Boolean(meetings[key]) || browserMeeting };
}

export function ApplicationPicker({
  processes,
  selected,
  disabled,
  onSelect,
  onRefresh,
}: {
  processes: CaptureProcess[] | null;
  selected: CaptureProcess | null;
  disabled: boolean;
  onSelect: (pid: number) => void;
  onRefresh: () => void;
}) {
  const { t } = useTranslation();
  const [query, setQuery] = useState("");
  const [more, setMore] = useState(false);
  const [editing, setEditing] = useState(false);
  const apps = (processes ?? [])
    .map(appInfo)
    .sort((a, b) => Number(b.meeting) - Number(a.meeting));
  const needle = query.trim().toLowerCase();
  const shown = apps.filter(({ p, name, meeting }) =>
    needle
      ? [name, p.executable_name, p.window_title].some((text) =>
          text.toLowerCase().includes(needle),
        )
      : more || meeting,
  );
  const otherCount = apps.filter((app) => !app.meeting).length;
  const open = !selected || editing;
  return (
    <fieldset disabled={disabled} className="flex min-h-0 min-w-0 flex-col gap-2 [&>button]:shrink-0 [&>button]:self-start">
      <legend className="mb-2 text-sm font-medium">
        {t("listen.meeting.pickLabel")}
      </legend>
      {!open && selected ? (
        <KiwordButton
          variant="outline"
          className="w-full min-w-0 justify-start gap-2"
          aria-label={
            t("listen.capture.change") + " · " + selected.window_title
          }
          onClick={() => setEditing(true)}
        >
          <CaptureAppIcon app={selected} />
          <span className="truncate">
            {appInfo(selected).name} · {selected.window_title}
          </span>
        </KiwordButton>
      ) : (
        <>
          <div className="flex shrink-0 items-center gap-2">
            <label className="flex min-w-0 flex-1 items-center gap-2 rounded-kw-md border border-kw-border px-3 focus-within:ring-2">
              <Search size={16} aria-hidden="true" />
              <input
                type="search"
                aria-label={t("listen.capture.search")}
                placeholder={t("listen.capture.search")}
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                className="h-10 min-w-0 flex-1 bg-transparent outline-none"
              />
            </label>
            <KiwordButton
              variant="outline"
              size="icon"
              aria-label={t("listen.meeting.refresh")}
              onClick={onRefresh}
            >
              <RefreshCw size={16} />
            </KiwordButton>
          </div>
          <div className={more || needle ? "min-h-16 overflow-y-auto" : "max-h-48 overflow-y-auto"}>
            {shown.map(({ p, name }) => (
              <button
                type="button"
                key={p.process_id}
                className="flex w-full items-center gap-3 rounded-kw-md p-2 text-start hover:bg-kw-bg-hover focus-visible:ring-2"
                onClick={() => {
                  onSelect(p.process_id);
                  setEditing(false);
                  setMore(false);
                  setQuery("");
                }}
              >
                <CaptureAppIcon app={p} />
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-sm font-medium">
                    {name}
                  </span>
                  <span
                    className="block truncate text-xs text-kw-text-secondary"
                    title={p.window_title}
                  >
                    {p.window_title}
                  </span>
                </span>
                {selected?.process_id === p.process_id && <Check size={16} />}
              </button>
            ))}
            {!shown.length && (
              <p role="status" className="py-2 text-sm text-kw-text-secondary">
                {t(
                  processes === null
                    ? "listen.meeting.loading"
                    : !apps.length
                      ? "listen.meeting.empty"
                      : needle
                        ? "listen.capture.noResults"
                        : "listen.capture.noMeeting",
                )}
              </p>
            )}
          </div>
          {!needle && otherCount > 0 && (
            <KiwordButton
              variant="ghost"
              aria-expanded={more}
              onClick={() => setMore(!more)}
            >
              {t(more ? "listen.capture.fewer" : "listen.capture.more", {
                count: otherCount,
              })}
            </KiwordButton>
          )}
        </>
      )}
    </fieldset>
  );
}
