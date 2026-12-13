import { execFileSync } from "node:child_process";
import process from "node:process";

// Tauri's signed updater needs SemVer. Windows uses its fourth numeric field.
const stableTag = /^(v(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*))(?:\.([1-9]\d*))?$/;

// Keep historical three-part artifact names intact when reading old releases.
export function releaseVersion(tag) {
  forkRelease(tag, { allowUpstreamTag: true });
  return tag.slice(1);
}

export function forkRelease(tag, { allowUpstreamTag = false } = {}) {
  const match = typeof tag === "string" && stableTag.exec(tag);
  if (!match || (!allowUpstreamTag && !match[2])) {
    throw new Error("Expected a TernDock release tag such as v1.2.3.1.");
  }
  const upstreamTag = match[1];
  const revision = match[2] ?? "1";
  const base = upstreamTag.slice(1);
  const version = base + "." + revision;
  if (version.split(".").some(part => Number(part) > 65535)) {
    throw new Error("Each TernDock version component must fit in 16 bits.");
  }
  return { upstreamTag, version, tauriVersion: base + "+" + revision };
}

export function packageVersion(explicitTag, cwd = process.cwd()) {
  if (explicitTag !== undefined) return forkRelease(explicitTag, { allowUpstreamTag: true });
  const tags = execFileSync("git", ["tag", "--points-at", "HEAD"], { cwd, encoding: "utf8" })
    .trim().split(/\s+/).filter(value => stableTag.test(value));
  const forkTags = tags.filter(value => value.split(".").length === 4);
  if (forkTags.length === 1) return forkRelease(forkTags[0]);
  if (tags.length === 1) return forkRelease(tags[0], { allowUpstreamTag: true });
  throw new Error("Pass a TernDock release tag or build a checkout with one stable tag.");
}
