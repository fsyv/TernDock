import { execFileSync } from "node:child_process";
import { copyFileSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { NtExecutable, NtExecutableResource, Resource } from "resedit";

// tauri-build sets the fixed fields from X.Y.Z+R, but writes literal SemVer
// into the version strings that Explorer reads. Only edit a staging copy.
export function windowsExecutable(bytes, { version, tauriVersion }) {
  const executable = NtExecutable.from(bytes);
  const resources = NtExecutableResource.from(executable);
  const versions = Resource.VersionInfo.fromEntries(resources.entries);
  if (versions.length !== 1) throw new Error("Expected one Windows version resource.");
  const [info] = versions;
  for (const language of info.getAllLanguagesForStringValues()) {
    const values = info.getStringValues(language);
    if (values.ProductVersion !== tauriVersion || values.FileVersion !== tauriVersion) {
      throw new Error("The compiled application does not match the selected release.");
    }
    info.setStringValues(language, { FileVersion: version, ProductVersion: version });
  }
  info.outputToResourceEntries(resources.entries);
  resources.outputResource(executable);
  return new Uint8Array(executable.generate());
}

function replaceOnce(text, pattern, replacement) {
  if (text.match(pattern)?.length !== 1) {
    throw new Error("Unexpected Tauri NSIS template, check Windows version handling for " + pattern);
  }
  return text.replace(pattern, () => replacement);
}

// NSIS WordFunc handles both X.Y.Z and X.Y.Z.R. It returns 2 for a downgrade
// where Tauri's SemverCompare expects -1. Cover both the wizard and /UPDATE.
function numericComparison(text) {
  return replaceOnce(text,
    /nsis_tauri_utils::SemverCompare "\$\{VERSION\}" \$ExistingVersion\s+Pop \$VersionCompareResult/g,
    '${VersionCompare} "${VERSION}" "$ExistingVersion" $VersionCompareResult\n' +
    '    ${IfThen} $VersionCompareResult = 2 ${|} StrCpy $VersionCompareResult -1 ${|}');
}

export function windowsInstallerScripts(script, page, { version, tauriVersion }) {
  const semver = '!define VERSION "' + tauriVersion + '"';
  if (!script.includes(semver)) throw new Error("Unexpected NSIS release version.");
  script = script.replace(semver, '!define VERSION "' + version + '"');
  script = replaceOnce(script, /!define VERSIONWITHBUILD "[^"]+"/g, '!define VERSIONWITHBUILD "' + version + '"');
  script = replaceOnce(script, /!define MAINBINARYSRCPATH "[^"]+"/g, '!define MAINBINARYSRCPATH "terndock.exe"');
  script = replaceOnce(script, /!include "pages\\reinstall\.nsh"/g, '!include "td-reinstall.nsh"');
  // Larger history improves the two large executables without changing their bytes.
  script = replaceOnce(script, /SetCompressor \/SOLID "lzma"/g,
    'SetCompressor /SOLID "lzma"\n  SetCompressorDictSize 64');
  return { script: numericComparison(script), page: numericComparison(page) };
}

// Reuse the templates and plugins rendered by the pinned Tauri CLI so every
// bundled resource, shortcut, uninstall hook and launch option stays in sync.
export function stageWindowsInstaller(target, release, output) {
  const cwd = join(target, "release/nsis/x64");
  const { script, page } = windowsInstallerScripts(
    readFileSync(join(cwd, "installer.nsi"), "utf8"),
    readFileSync(join(cwd, "pages/reinstall.nsh"), "utf8"),
    release,
  );
  writeFileSync(join(cwd, "td-installer.nsi"), script);
  writeFileSync(join(cwd, "td-reinstall.nsh"), page);
  writeFileSync(join(cwd, "terndock.exe"), windowsExecutable(readFileSync(join(target, "release/terndock.exe")), release));
  const tools = join(process.env.LOCALAPPDATA, "tauri", "NSIS-3.13");
  // NSIS already loads its standard plugins. Registering them a second
  // time would make System::Call ambiguous in the Windows COM helpers.
  execFileSync(join(tools, "Bin/makensis.exe"), [
    "/V2", "/INPUTCHARSET", "UTF8", "td-installer.nsi",
  ], { cwd, stdio: "inherit" });
  copyFileSync(join(cwd, "nsis-output.exe"), output);
}
