"use strict";

const excludedFigSpecPrefixes = ["aws", "gcloud", "az"];

function isExcludedFigSpec(commandName) {
  return excludedFigSpecPrefixes.some((prefix) => commandName === prefix || commandName.startsWith(`${prefix}/`));
}

function filterExcludedFigSpecs(specNames) {
  return specNames.filter((name) => !isExcludedFigSpec(name));
}

// The bundled specs for these commands describe the native BSD tools. Their
// root-level local overrides describe GNU tools, so they must not replace the
// bundled versions in macOS sessions.
const macBundledFigSpecs = new Set(["base64", "date"]);

async function loadFigSpec(electronDir, commandName, hostOs) {
  // The renderer supplies command names; never allow them to escape the specs
  // directory or resolve to excluded packages.
  if (typeof commandName !== "string" || !commandName || commandName.startsWith("/") ||
      commandName.startsWith("\\") || commandName.includes("..") ||
      !/^[@a-zA-Z0-9._/+-]+$/.test(commandName) || isExcludedFigSpec(commandName)) return null;

  const fs = require("fs");
  const path = require("path");
  const { pathToFileURL } = require("url");
  const specDir = path.join(electronDir, "specs");
  const platformSpec = hostOs === "macos" ? path.join(specDir, "macos", `${commandName}.js`) : null;
  const localSpec = path.join(specDir, `${commandName}.js`);
  const bundledSpec = path.join(electronDir, "..", "node_modules", "@withfig", "autocomplete", "build", `${commandName}.js`);
  const specFile = platformSpec && fs.existsSync(platformSpec)
    ? platformSpec
    : !(hostOs === "macos" && macBundledFigSpecs.has(commandName)) && fs.existsSync(localSpec)
      ? localSpec
      : bundledSpec;
  if (!fs.existsSync(specFile)) return null;
  const mod = await import(pathToFileURL(specFile).href);
  const spec = mod.default?.default ?? mod.default ?? null;
  // IPC requires serializable data — JSON round-trip strips functions/symbols.
  return spec ? JSON.parse(JSON.stringify(spec)) : null;
}

async function listFigSpecs(electronDir, hostOs) {
  const fs = require("fs");
  const path = require("path");
  const mod = await import("@withfig/autocomplete");
  const figSpecs = mod.default || [];
  const specDir = path.join(electronDir, "specs");
  const localNames = [];
  // A macOS-only command must not appear in another session's command list:
  // it would be suggested, then always load as null.
  const dirs = hostOs === "macos" ? [specDir, path.join(specDir, "macos")] : [specDir];

  // Every directory is optional and must be read independently.
  for (const dir of dirs) {
    try {
      for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
        if (!entry.name.endsWith(".js")) continue;
        let isFile = entry.isFile();
        if (entry.isSymbolicLink()) {
          try { isFile = fs.statSync(path.join(dir, entry.name)).isFile(); } catch { /* dangling or inaccessible */ }
        }
        if (isFile) localNames.push(entry.name.slice(0, -3));
      }
    } catch { /* optional specs directory is unavailable */ }
  }
  return filterExcludedFigSpecs([...new Set([...figSpecs, ...localNames])]);
}

module.exports = { filterExcludedFigSpecs, isExcludedFigSpec, listFigSpecs, loadFigSpec };
