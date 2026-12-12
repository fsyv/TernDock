import { Buffer } from "node:buffer";
import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import process from "node:process";
import { releaseDirectory, windowsRelease, repository, windowsInstallerName, windowsInstallerPath } from "./windows-release.mjs";

const [tag, notesFile] = process.argv.slice(2);
const { version, tauriVersion } = windowsRelease(tag);
const installer = windowsInstallerPath(version);
const name = windowsInstallerName(version);
const signature = (await readFile(installer + ".sig", "utf8")).trim();
if (!/^[A-Za-z0-9+/]+=*$/.test(signature)) throw new Error("The Windows installer signature is missing or malformed.");
const config = JSON.parse(await readFile("rust/app/tauri.release.windows.json", "utf8"));
const [, keyData] = Buffer.from(config.plugins.updater.pubkey, "base64").toString().split(/\r?\n/);
const [, signatureData, signedComment] = Buffer.from(signature, "base64").toString().split(/\r?\n/);
// Minisign records the 8-byte key ID after the 2-byte algorithm identifier.
const key = Buffer.from(keyData ?? "", "base64");
const signed = Buffer.from(signatureData ?? "", "base64");
if (key.length !== 42 || signed.length !== 74 || !key.subarray(2, 10).equals(signed.subarray(2, 10))) {
  throw new Error("The installer was signed with a different updater key.");
}
if (!signedComment?.split("\t").includes("version:" + tauriVersion)) {
  throw new Error("The installer signature does not bind this release version.");
}
const notes = (await readFile(notesFile, "utf8")).trim();
if (!notes) throw new Error("Release notes are empty.");

const manifest = {
  version: tauriVersion,
  displayVersion: version,
  notes,
  pub_date: new Date().toISOString(),
  platforms: {
    "windows-x86_64": {
      signature,
      url: "https://github.com/" + repository + "/releases/download/" + tag + "/" + name,
    },
  },
};
const hash = createHash("sha256");
for await (const bytes of createReadStream(installer)) hash.update(bytes);
await writeFile(join(releaseDirectory, "latest.json"), JSON.stringify(manifest, null, 2) + "\n");
await writeFile(join(releaseDirectory, "SHA256SUMS.txt"), hash.digest("hex") + "  " + name + "\n");
