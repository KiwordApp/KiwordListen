#!/usr/bin/env node
"use strict";

// Thin stdio launcher for the Kiword Listen MCP server. The server binary
// ships in a per-platform optionalDependency package, so an MCP client only
// needs Node/npx to connect; the desktop app may still be missing, in which
// case the server stays up and guides the user through installation.

const { spawn } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

// Keep in lockstep with optionalDependencies in package.json.
const PLATFORM_PACKAGES = {
  "win32-x64": "@kiwordapp/listen-mcp-win32-x64",
};
const WEBSITE_URL = "https://www.kiword.app/listen";

function platformKey() {
  return `${process.platform}-${process.arch}`;
}

function binaryName() {
  return process.platform === "win32"
    ? "kiword-listen-mcp-server.exe"
    : "kiword-listen-mcp-server";
}

// Returns { binary, supported }: binary is null when the platform package is
// absent (unsupported platform or failed optional install).
function resolveServerBinary(key = platformKey()) {
  const pkg = PLATFORM_PACKAGES[key];
  if (!pkg) return { binary: null, supported: false };
  try {
    const pkgRoot = path.dirname(require.resolve(`${pkg}/package.json`));
    const binary = path.join(pkgRoot, "bin", binaryName());
    return { binary: fs.existsSync(binary) ? binary : null, supported: true };
  } catch {
    return { binary: null, supported: true };
  }
}

function main() {
  const { binary, supported } = resolveServerBinary();
  if (!binary) {
    console.error(
      supported
        ? `@kiwordapp/listen-mcp: server binary is missing for ${platformKey()}. ` +
            `Reinstall the package, or download Kiword Listen: ${WEBSITE_URL}`
        : `@kiwordapp/listen-mcp has no server binary for ${platformKey()}. ` +
            `Supported platforms: ${Object.keys(PLATFORM_PACKAGES).join(", ")}. ` +
            `Download Kiword Listen: ${WEBSITE_URL}`
    );
    process.exit(1);
  }

  const child = spawn(binary, process.argv.slice(2), {
    stdio: "inherit",
    windowsHide: true,
  });
  child.on("error", (err) => {
    console.error(`Failed to start ${binary}: ${err.message}`);
    process.exit(1);
  });
  child.on("exit", (code, signal) => {
    if (signal) process.kill(process.pid, signal);
    else process.exit(code ?? 1);
  });
  for (const signal of ["SIGINT", "SIGTERM"]) {
    process.on(signal, () => child.kill(signal));
  }
}

if (require.main === module) main();

module.exports = { resolveServerBinary, platformKey, PLATFORM_PACKAGES };
