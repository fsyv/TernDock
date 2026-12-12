import { execFileSync } from "node:child_process";
import { resolve } from "node:path";

export const repository = "fsyv/TernDock";
export const releaseDirectory = "release/windows-x64";

// Tauri's signed updater needs SemVer. Windows uses its fourth numeric field.
const windowsTag = /^(v(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*))(?:\.([1-9]\d*))?$/;

// Keep historical three-part artifact names intact when reading old releases.
export function releaseVersion(tag) {
  windowsRelease(tag, { allowUpstreamTag: true });
  return tag.slice(1);
}

export function windowsRelease(tag, { allowUpstreamTag = false } = {}) {
  const match = typeof tag === "string" && windowsTag.exec(tag);
  if (!match || (!allowUpstreamTag && !match[2])) {
    throw new Error("Expected a Windows release tag such as v1.2.3.1.");
  }
  const upstreamTag = match[1];
  const revision = match[2] ?? "1";
  const base = upstreamTag.slice(1);
  const version = base + "." + revision;
  if (version.split(".").some(part => Number(part) > 65535)) {
    throw new Error("Each Windows version component must fit in 16 bits.");
  }
  return { upstreamTag, version, tauriVersion: base + "+" + revision };
}

export function windowsPackageVersion(explicitTag) {
  if (explicitTag !== undefined) return windowsRelease(explicitTag, { allowUpstreamTag: true });
  const tags = execFileSync("git", ["tag", "--points-at", "HEAD"], { encoding: "utf8" })
    .trim().split(/\s+/).filter(value => windowsTag.test(value));
  const forkTags = tags.filter(value => value.split(".").length === 4);
  if (forkTags.length === 1) return windowsRelease(forkTags[0]);
  if (tags.length === 1) return windowsRelease(tags[0], { allowUpstreamTag: true });
  throw new Error("Pass a Windows release tag or build a checkout with one stable tag.");
}

export function windowsInstallerName(version) {
  return "TernDock_" + version + "_x64-setup.exe";
}

export function windowsInstallerPath(version) {
  return resolve(releaseDirectory, windowsInstallerName(version));
}
