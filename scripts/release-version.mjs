import { execFileSync } from "node:child_process";
import process from "node:process";

const component = "(0|[1-9][0-9]*)";
const stableTag = new RegExp("^v" + component + "\\." + component + "\\." + component + "$");

export function releaseVersion(tag) {
  if (typeof tag !== "string" || !stableTag.test(tag)) {
    throw new Error("Pass a stable TernDock version tag such as v1.2.3.");
  }
  return tag.slice(1);
}

export function packageVersion(tag, cwd = process.cwd()) {
  if (tag !== undefined) return releaseVersion(tag);
  const tags = execFileSync("git", ["tag", "--points-at", "HEAD"], { cwd, encoding: "utf8" })
    .trim().split(/\s+/).filter(value => stableTag.test(value));
  if (tags.length !== 1) throw new Error("Pass the release tag or build from a checkout with one stable tag.");
  return releaseVersion(tags[0]);
}
