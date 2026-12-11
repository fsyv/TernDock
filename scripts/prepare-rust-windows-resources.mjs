import { stat } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import mosh from "./fetch-mosh-binaries.cjs";
import et from "./fetch-et-binaries.cjs";

if (process.platform !== "win32" || process.arch !== "x64") {
  throw new Error("Build the Windows x64 installer on Windows x64.");
}

// TernDock ships the verified Eternal Terminal binary published by upstream.
process.env.ET_BIN_OWNER ||= "binaricat";

for (const [file, fetcher] of [
  ["mosh/win32-x64/mosh-client.exe", mosh],
  ["et/win32-x64/et.exe", et],
]) {
  const binary = fileURLToPath(new URL("../resources/" + file, import.meta.url));
  const existing = await stat(binary).catch(error => {
    if (error.code !== "ENOENT") throw error;
  });
  if (existing?.isFile() && existing.size > 0) continue;
  await fetcher.main(["--host", "--resolve-release"]);
  const downloaded = await stat(binary);
  if (!downloaded.isFile() || !downloaded.size) throw new Error("Missing Windows resource " + file);
}
