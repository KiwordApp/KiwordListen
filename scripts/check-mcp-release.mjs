// Verifies the MCP release surfaces stay on one version: server/Cargo.toml,
// both npm packages, and server.json. Pass --tag vX.Y.Z (or X.Y.Z) to also
// check the release tag. Exits non-zero on any mismatch.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => fs.readFileSync(path.join(root, rel), "utf8");
const errors = [];

function expect(label, actual, expected) {
  if (actual !== expected) {
    errors.push(`${label}: expected ${expected}, got ${actual ?? "(missing)"}`);
  }
}

const cargo = read("server/Cargo.toml");
const cargoVersion = cargo.match(/^version\s*=\s*"([^"]+)"/m)?.[1];

const wrapper = JSON.parse(read("packages/listen-mcp/package.json"));
const platform = JSON.parse(read("packages/listen-mcp-win32-x64/package.json"));
const server = JSON.parse(read("server.json"));

expect("server/Cargo.toml version", cargoVersion, cargoVersion ?? "(unparsed)");
expect("packages/listen-mcp version", wrapper.version, cargoVersion);
expect("packages/listen-mcp-win32-x64 version", platform.version, cargoVersion);
expect("server.json version", server.version, cargoVersion);
expect("server.json packages[0].version", server.packages?.[0]?.version, cargoVersion);
expect("server.json packages[0].identifier", server.packages?.[0]?.identifier, wrapper.name);
expect("packages/listen-mcp mcpName", wrapper.mcpName, server.name);
for (const [name, version] of Object.entries(wrapper.optionalDependencies ?? {})) {
  expect(`packages/listen-mcp optionalDependencies ${name}`, version, cargoVersion);
  if (name !== platform.name) errors.push(`unexpected optionalDependency ${name}`);
}
if (wrapper.optionalDependencies?.[platform.name] === undefined) {
  errors.push(`optionalDependencies is missing ${platform.name}`);
}

if ((server.description ?? "").length > 100) {
  errors.push("server.json description exceeds 100 characters");
}

// Install instructions must agree across surfaces (README, RELEASING).
const npxCommand = `npx -y ${wrapper.name}@latest`;
const wingetCommand = "winget install --id Kiword.Listen -e";
for (const file of ["README.md", "RELEASING.md"]) {
  const doc = read(file);
  for (const needle of [server.websiteUrl, server.repository.url, npxCommand, wingetCommand]) {
    if (!doc.includes(needle)) errors.push(`${file} is missing "${needle}"`);
  }
}

const tagIndex = process.argv.indexOf("--tag");
if (tagIndex !== -1) {
  const tag = (process.argv[tagIndex + 1] ?? "").replace(/^v/, "");
  expect("release tag", tag, cargoVersion);
}

if (errors.length > 0) {
  console.error("MCP release version check failed:");
  for (const error of errors) console.error(`- ${error}`);
  process.exit(1);
}
console.log(`MCP release versions agree on ${cargoVersion}`);
