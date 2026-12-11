import { resolve } from "node:path";

export const repository = "fsyv/TernDock";
export const releaseDirectory = "release/windows-x64";
const part = "(0|[1-9][0-9]*)";
const stableTag = new RegExp("^v" + part + "\\." + part + "\\." + part + "$");

export function releaseVersion(tag) {
  if (!stableTag.test(tag ?? "")) {
    throw new Error("A Windows package needs a stable version tag such as v1.2.3.");
  }
  return tag.slice(1);
}

export function windowsInstallerName(version) {
  return "TernDock_" + version + "_x64-setup.exe";
}

export function windowsInstallerPath(version) {
  return resolve(releaseDirectory, windowsInstallerName(version));
}
