// Sync the standalone kiword-listen-mcp-server binary next to the main app
// executable. claude_connect.rs looks up the MCP server as a sibling of
// the main exe, but the server crate lives outside the Cargo workspace
// (server/, with its own target dir), so dev builds and local `tauri
// build` runs would otherwise miss the binary and the one-click Claude
// Desktop connect would fail with MissingServerExecutable. Wired into
// tauri.conf.json's beforeDevCommand / beforeBuildCommand.

import { execSync } from "child_process";
import fs from "fs";
import path from "path";
import { fileURLToPath } from "url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

// --release targets the release profile used by `tauri build`.
const release = process.argv.includes("--release");
const profile = release ? "release" : "debug";

const repoRoot = path.join(__dirname, "..", "..");
const serverDir = path.join(repoRoot, "server");
const destDir = path.join(__dirname, "..", "src-tauri", "target", profile);

// Cargo emits extensionless binaries on Unix, but claude_connect.rs
// expects the sibling file to be named kiword-listen-mcp-server.exe on
// every platform, so the destination name is fixed.
const srcName =
  process.platform === "win32"
    ? "kiword-listen-mcp-server.exe"
    : "kiword-listen-mcp-server";
const srcExe = path.join(serverDir, "target", profile, srcName);
const destExe = path.join(destDir, "kiword-listen-mcp-server.exe");

// Tauri's externalBin bundling expects the sidecar source to carry the
// target triple suffix (kiword-listen-mcp-server-<triple>.exe); the bundler then
// installs it triple-stripped next to the main binary, which is exactly
// what the NSIS template's {{#each binaries}} loops pick up.
function hostTargetTriple(): string {
  const out = execSync("rustc -vV", { encoding: "utf8" });
  const match = out.match(/^host:\s*(.+)$/m);
  if (!match) {
    console.error("Failed to determine rustc host target triple");
    process.exit(1);
  }
  return match[1].trim();
}

const stagedDir = path.join(__dirname, "..", "src-tauri", "binaries");
const stagedName = `kiword-listen-mcp-server-${hostTargetTriple()}${
  process.platform === "win32" ? ".exe" : ""
}`;
const stagedExe = path.join(stagedDir, stagedName);

console.log(`Building kiword-listen-mcp-server (${profile})...`);
execSync(`cargo build${release ? " --release" : ""}`, {
  cwd: serverDir,
  stdio: "inherit",
});

if (!fs.existsSync(srcExe)) {
  console.error(`kiword-listen-mcp-server binary not found at ${srcExe}`);
  process.exit(1);
}

// Windows: the dev sibling exe is often held open by a long-running MCP
// host (e.g. Claude Desktop spawns and respawns it), so overwriting fails
// with EBUSY. A running exe can still be renamed, so briefly retry and
// then move the locked file aside before copying the fresh binary.
function copyOverwrite(src: string, dest: string): void {
  const attempts = 3;
  for (let attempt = 1; attempt <= attempts; attempt++) {
    try {
      fs.copyFileSync(src, dest);
      return;
    } catch (err) {
      const code = (err as NodeJS.ErrnoException).code;
      const retriable =
        code === "EBUSY" || code === "EPERM" || code === "EACCES";
      if (!retriable || attempt === attempts) {
        if (retriable) {
          console.error(
            `Failed to overwrite ${dest}: the file is locked. ` +
              `Quit apps holding kiword-listen-mcp-server (e.g. Claude Desktop) and retry.`
          );
        }
        throw err;
      }
      // Move the locked exe aside; its open handles stay valid, new
      // launches pick up the fresh copy written right after.
      try {
        fs.renameSync(dest, `${dest}.locked-${Date.now()}`);
      } catch {
        // Rename can also transiently fail; fall through and retry.
      }
      const waitMs = attempt * 500;
      console.warn(
        `Copy failed (${code}); retrying in ${waitMs}ms (${attempt}/${attempts})...`
      );
      // Synchronous sleep, keeps the script's execSync contract.
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, waitMs);
    }
  }
}

// 1. Dev sibling copy: satisfies claude_connect.rs in `tauri dev` and when
//    running the built exe straight from target/.
fs.mkdirSync(destDir, { recursive: true });
copyOverwrite(srcExe, destExe);
console.log(`Synced kiword-listen-mcp-server -> ${destExe}`);

// 2. Bundler staging copy: picked up by `tauri build` via bundle.externalBin.
fs.mkdirSync(stagedDir, { recursive: true });
copyOverwrite(srcExe, stagedExe);
console.log(`Staged kiword-listen-mcp-server -> ${stagedExe}`);
