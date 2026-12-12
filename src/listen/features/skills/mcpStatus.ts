import type { McpClientStatus } from "@/bindings";

export function claudeCodeMcpLabel(
  claudeCode: McpClientStatus,
  claudeDesktop: McpClientStatus,
): "configured" | "unconfigured" | "unknown" {
  if (claudeCode === "installed") return "configured";
  if (claudeCode === "not-installed" || claudeCode === "diverged")
    return "unconfigured";
  if (claudeCode === "unavailable" && claudeDesktop === "installed")
    return "configured";
  return "unknown";
}
