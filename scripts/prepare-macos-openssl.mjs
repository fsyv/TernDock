import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import process from "node:process";

// Moonlight must not depend on a Homebrew dylib or the build host's CPU.
const version = "3.5.9";
const digest = "603f5602e2eef00d77fbd429d34dcd5822bb301757a1bc9cdb24c670f1eb859a";
const name = "openssl-" + version;
const cache = resolve(import.meta.dirname, "../rust/app/target/openssl");
const sha256 = file => createHash("sha256").update(readFileSync(file)).digest("hex");

function verify(arch, directory) {
  if (!existsSync(join(directory, "include/openssl/opensslv.h"))) throw new Error("Missing OpenSSL headers in " + directory);
  const lib = join(directory, "lib/libcrypto.a");
  execFileSync("/usr/bin/lipo", [lib, "-verify_arch", arch]);
  return sha256(lib);
}

export function prepareMacCrypto(architectures, env) {
  if (process.platform !== "darwin") throw new Error("Build native OpenSSL on macOS");
  mkdirSync(cache, { recursive: true });
  for (const arch of architectures) {
    if (!["arm64", "x86_64"].includes(arch)) throw new Error("Unknown Darwin architecture");
    const key = "DESKFERRY_OPENSSL_ROOT_" + arch.toUpperCase();
    const custom = env[key] || env.DESKFERRY_OPENSSL_ROOT || env.OPENSSL_ROOT_DIR;
    if (custom) {
      env[key] = resolve(custom);
      verify(arch, env[key]);
      continue;
    }
    const dest = join(cache, name + "-" + arch);
    env[key] = dest;
    const stamp = ".libcrypto.sha256";
    if (existsSync(dest)) {
      if (verify(arch, dest) !== readFileSync(join(dest, stamp), "utf8")) {
        throw new Error("Unexpected static library in " + dest);
      }
      continue;
    }
    const stage = mkdtempSync(join(cache, ".build-"));
    const archive = join(cache, name + ".tar.gz");
    const run = (program, args) => execFileSync(program, args, { cwd: stage, env, stdio: "inherit" });
    try {
      if (!existsSync(archive) || sha256(archive) !== digest) {
        const part = join(stage, "source.tar.gz");
        run("/usr/bin/curl", ["--fail", "--location", "--retry", "3", "--proto", "=https", "--output", part,
          "https://github.com/openssl/openssl/releases/download/" + name + "/" + name + ".tar.gz"]);
        if (sha256(part) !== digest) throw new Error("OpenSSL source checksum mismatch");
        renameSync(part, archive);
      }
      run("/usr/bin/tar", ["-xzf", archive]);
      const prefix = join(stage, "install");
      run(join(stage, name, "Configure"), ["darwin64-" + arch + "-cc", "no-shared", "no-tests", "no-apps",
        "no-docs", "--prefix=" + prefix]);
      run("/usr/bin/make", ["-s", "-j6", "build_libs"]);
      run("/usr/bin/make", ["-s", "install_dev"]);
      writeFileSync(join(prefix, stamp), verify(arch, prefix));
      renameSync(prefix, dest);
    } finally {
      rmSync(stage, { recursive: true, force: true });
    }
  }
}

if (process.argv[1] && resolve(process.argv[1]) === import.meta.filename) {
  prepareMacCrypto(process.argv.length > 2 ? process.argv.slice(2) : ["arm64", "x86_64"], process.env);
}
