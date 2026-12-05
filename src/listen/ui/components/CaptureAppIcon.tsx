import { useState } from "react";
import { AppWindow } from "lucide-react";
import type { CaptureProcess } from "@/bindings";
import { iconBacking } from "../utils/iconBacking";

function measureIcon(image: HTMLImageElement) {
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = 24;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  ctx.drawImage(image, 0, 0, 24, 24);
  return iconBacking(ctx.getImageData(0, 0, 24, 24).data);
}

export function CaptureAppIcon({
  app,
  size = 24,
}: {
  app: CaptureProcess;
  size?: number;
}) {
  const [failedUrl, setFailedUrl] = useState<string>();
  const [sample, setSample] = useState<{ url: string; backing?: string }>();
  const url = app.icon_url;
  const style = { width: size, height: size, flexShrink: 0 };
  if (!url || url === failedUrl)
    return <AppWindow aria-hidden="true" style={style} />;
  const backing = sample?.url === url && sample.backing;
  return (
    <img
      src={url}
      alt=""
      style={{
        ...style,
        objectFit: "contain",
        borderRadius: 4,
        backgroundColor: backing
          ? `var(--kw-icon-${backing}-backing)`
          : undefined,
      }}
      onLoad={(e) => setSample({ url, backing: measureIcon(e.currentTarget) })}
      onError={() => setFailedUrl(url)}
    />
  );
}
