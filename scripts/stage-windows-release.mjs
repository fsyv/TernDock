import { Buffer, isUtf8 } from "node:buffer";
import { createHash, createPublicKey, verify } from "node:crypto";
import { createReadStream } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import process from "node:process";
import { releaseDirectory, windowsRelease, repository, windowsInstallerName, windowsInstallerPath } from "./windows-release.mjs";

function decode(value, size) {
  const bytes = Buffer.from(value, "base64");
  // Node's base64 decoder otherwise ignores stray bytes and truncated padding.
  if (!value || bytes.toString("base64") !== value || (size && bytes.length !== size)) {
    throw new Error("Malformed updater key or signature.");
  }
  return bytes;
}

function envelope(value, count) {
  const bytes = decode(value);
  if (!isUtf8(bytes)) throw new Error("Malformed Minisign text.");
  const lines = bytes.toString().replace(/\r?\n$/, "").split(/\r?\n/);
  if (lines.length !== count || !lines[0].startsWith("untrusted comment: ")) {
    throw new Error("Malformed Minisign envelope.");
  }
  return lines;
}

// The pinned Tauri CLI writes prehashed Minisign signatures. The first
// Ed25519 signature covers BLAKE2b-512(installer). The global signature
// covers that raw signature followed by the exact trusted comment bytes.
async function verifyInstaller(installer, signature, updater, version, name) {
  if (updater.requireSignedVersion !== true) throw new Error("Signed update versions must be required.");
  const [, keyData] = envelope(updater.pubkey, 2);
  const [, signatureData, comment, globalData] = envelope(signature, 4);
  const key = decode(keyData, 42);
  const signed = decode(signatureData, 74);
  const global = decode(globalData, 64);
  if (!["Ed", "ED"].includes(key.toString("latin1", 0, 2)) || signed.toString("latin1", 0, 2) !== "ED") {
    throw new Error("Unexpected Minisign algorithm.");
  }
  if (!key.subarray(2, 10).equals(signed.subarray(2, 10))) {
    throw new Error("The installer was signed with a different updater key.");
  }
  const publicKey = createPublicKey({
    format: "jwk",
    key: { kty: "OKP", crv: "Ed25519", x: key.subarray(10).toString("base64url") },
  });
  const prefix = "trusted comment: ";
  const trusted = comment.slice(prefix.length);
  const payloadSignature = signed.subarray(10);
  const message = Buffer.concat([payloadSignature, Buffer.from(trusted)]);
  if (!comment.startsWith(prefix) || !verify(null, message, publicKey, global)) {
    throw new Error("Invalid installer signature or trusted comment.");
  }
  // Reject ambiguous metadata even if another field contains the right value.
  for (const [field, expected] of [["version", version], ["file", name]]) {
    const entries = trusted.split("\t").filter(entry => entry.startsWith(field + ":"));
    if (entries.length !== 1 || entries[0] !== field + ":" + expected) {
      throw new Error("The installer signature does not bind this release " + field + ".");
    }
  }
  const hash = createHash("sha256");
  const digest = createHash("blake2b512");
  for await (const bytes of createReadStream(installer)) {
    hash.update(bytes);
    digest.update(bytes);
  }
  if (!verify(null, digest.digest(), publicKey, payloadSignature)) {
    throw new Error("Installer bytes do not match the signature.");
  }
  return hash.digest("hex");
}

const [tag, notesFile] = process.argv.slice(2);
const { version, tauriVersion } = windowsRelease(tag);
const installer = windowsInstallerPath(version);
const name = windowsInstallerName(version);
const signature = (await readFile(installer + ".sig", "utf8")).trim();
const config = JSON.parse(await readFile("rust/app/tauri.release.windows.json", "utf8"));
const sha256 = await verifyInstaller(installer, signature, config.plugins.updater, tauriVersion, name);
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
await writeFile(join(releaseDirectory, "latest.json"), JSON.stringify(manifest, null, 2) + "\n");
await writeFile(join(releaseDirectory, "SHA256SUMS.txt"), sha256 + "  " + name + "\n");
