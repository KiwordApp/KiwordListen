#!/usr/bin/env node
// Bump the Listen app version across handy_core/package.json, tauri.conf.json,
// Cargo.toml and Cargo.lock in one shot. Run from the repository root.
//
// Usage: node .github/scripts/bump-version.cjs <semver>
// Example: node .github/scripts/bump-version.cjs 0.1.1

const fs = require("fs");

const version = process.argv[2];
if (!version || !/^\d+\.\d+\.\d+$/.test(version)) {
  console.error("Usage: node bump-version.cjs <semver> (e.g. 0.1.1)");
  process.exit(1);
}

// Replace only the first match so we never touch dependency versions.
// The multiline flag makes `^` match at line starts (needed for Cargo.toml).
function replaceFirst(file, pattern, replacement) {
  const content = fs.readFileSync(file, "utf8");
  const regex = new RegExp(pattern, "m");
  if (!regex.test(content)) {
    throw new Error(`Pattern not found in ${file}`);
  }
  fs.writeFileSync(file, content.replace(regex, replacement));
  console.log(`Updated ${file}`);
}

// package.json / tauri.conf.json: the first "version": "..." key is the app version.
replaceFirst(
  "handy_core/package.json",
  '"version":\\s*"[^"]*"',
  `"version": "${version}"`,
);
replaceFirst(
  "handy_core/src-tauri/tauri.conf.json",
  '"version":\\s*"[^"]*"',
  `"version": "${version}"`,
);

// Cargo.toml: the first `version = "..."` line is the [package] version.
replaceFirst(
  "handy_core/src-tauri/Cargo.toml",
  '^version\\s*=\\s*"[^"]*"',
  `version = "${version}"`,
);

// Cargo.lock: the version line inside the `name = "handy"` package entry.
replaceFirst(
  "handy_core/src-tauri/Cargo.lock",
  '(name = "handy"\\r?\\nversion = )"[^"]*"',
  `$1"${version}"`,
);

console.log(`Version bumped to ${version}`);
