import { resolve } from "node:path";

export const repository = "fsyv/TernDock";
export const releaseDirectory = "release/windows-x64";

export { releaseVersion, forkRelease as windowsRelease, packageVersion as windowsPackageVersion } from "./release-version.mjs";

export function windowsInstallerName(version) {
  return "TernDock_" + version + "_x64-setup.exe";
}

export function windowsInstallerPath(version) {
  return resolve(releaseDirectory, windowsInstallerName(version));
}
