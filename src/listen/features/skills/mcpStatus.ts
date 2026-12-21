import type { McpClientStatus } from "@/bindings";

export function mcpLabel(status: McpClientStatus | undefined) {
  if (status === "installed") return "configured";
  if (status === "not-installed" || status === "diverged") return "unconfigured";
  return "unknown";
}
