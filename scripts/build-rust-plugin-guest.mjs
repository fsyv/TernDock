import process from "node:process";
import { build } from "esbuild";
import { fileURLToPath, URL } from "node:url";
import { writeRustMcpCatalog, writeRustAgentMcpCatalog } from "./build-rust-mcp-catalog.cjs";

const root = fileURLToPath(new URL("../", import.meta.url));
writeRustMcpCatalog(fileURLToPath(new URL("../dist/rust-host/native-mcp-catalog.json", import.meta.url)));
writeRustAgentMcpCatalog(fileURLToPath(new URL("../dist/rust-host/native-agent-mcp-catalog.json", import.meta.url)));
await build({
  absWorkingDir: root,
  entryPoints: {
    runtime: "rust/app/src/plugin_guest/bootstrap.mjs",
    sdk: "packages/plugin-sdk/dist/index.js",
    contract: "packages/plugin-contract/dist/index.js",
  },
  outdir: "dist/plugin-guest",
  bundle: true,
  splitting: true,
  format: "esm",
  platform: "browser",
  target: "es2022",
  external: ["../terminalInterceptorTransport.cjs"],
  define: { "process.env.NODE_ENV": '"production"' },
  minify: true,
});
await build({
  absWorkingDir: root,
  entryPoints: ["rust/app/src/ai_privacy/runtime.cjs"],
  outfile: "dist/rust-host/ai-privacy.js",
  bundle: true,
  format: "iife",
  globalName: "NetcattyPrivacy",
  platform: "browser",
  target: "es2022",
  plugins: [{
    name: "rust-privacy-stdlib",
    setup(build) {
      build.onResolve({ filter: /^node:(crypto|net)$/ }, ({ path }) => ({ path, namespace: "rust-privacy-stdlib" }));
      build.onLoad({ filter: /.*/, namespace: "rust-privacy-stdlib" }, ({ path }) => ({
        contents: path === "node:crypto"
          ? "exports.randomBytes = (length) => ({ toString: () => __privacyNonce(length) });"
          : `exports.isIP = __privacyIpVersion; exports.BlockList = class {
              constructor() { this.ranges = []; }
              addSubnet(address, prefix, family) { this.ranges.push(address + '/' + prefix); }
              check(address, family) { return __privacyInRanges(address, JSON.stringify(this.ranges)); }
            };`,
      }));
    },
  }],
});
await build({
  absWorkingDir: root,
  entryPoints: ["rust/app/src/external_mcp/client_setup.cjs"],
  outfile: "dist/rust-host/external-mcp-setup.js",
  bundle: true,
  format: "iife",
  globalName: "NetcattyMcpSetup",
  platform: "browser",
  target: "es2022",
  define: { "process.platform": JSON.stringify(process.platform) },
  plugins: [{
    name: "rust-external-mcp-setup",
    setup(build) {
      build.onResolve({ filter: /^(node:|\.\.?\/.*(?:shellUtils|desktopCliResolver|boundedCliCommand|netcattySkillInstaller)\.cjs$)/ },
        ({ path }) => ({ path, namespace: "rust-external-mcp-setup" }));
      build.onLoad({ filter: /.*/, namespace: "rust-external-mcp-setup" }, ({ path }) => ({
        contents: path.endsWith("netcattySkillInstaller.cjs")
          ? "exports.resolveUserHomeDir = env => env.USERPROFILE; exports.resolveGrokHomeDir = env => env.USERPROFILE;"
          : "module.exports = {};",
      }));
    },
  }],
});
await build({
  absWorkingDir: root,
  entryPoints: ["rust/app/src/ai_skills/runtime.cjs"],
  outfile: "dist/rust-host/ai-skills.js",
  bundle: true,
  format: "iife",
  globalName: "NetcattySkills",
  platform: "browser",
  target: "es2022",
  plugins: [{
    name: "rust-skills-stdlib",
    setup(build) {
      build.onResolve({ filter: /^node:(fs\/promises|path)$/ }, ({ path }) => ({ path, namespace: "rust-skills-stdlib" }));
      build.onLoad({ filter: /.*/, namespace: "rust-skills-stdlib" }, ({ path }) => ({
        contents: path === "node:path" ? `exports.join = (...parts) => __skillsJoin(JSON.stringify(parts));` : `
          function request(operation, path, content) {
            const reply = JSON.parse(__skillsFs(operation, path, content ?? ''));
            if (!reply.ok) throw Object.assign(new Error(reply.error), { code: reply.code });
            return reply.value;
          }
          const useMetadata = (data) => ({ ...data, isFile: () => data.file, isDirectory: () => data.directory,
            isSymbolicLink: () => data.link });
          exports.mkdir = async (path) => request('mkdir', path);
          exports.readdir = async (path, options) => {
            const items = request('readdir', path);
            return options?.withFileTypes ? items.map(useMetadata) : items.map((entry) => entry.name);
          };
          exports.writeFile = async (path, content) => request('writeFile', path, content);
          exports.readFile = async (path) => request('readFile', path);
          exports.lstat = async (path) => useMetadata(request('lstat', path));
          exports.access = async (path) => request('access', path);
        `,
      }));
    },
  }],
});
await build({
  absWorkingDir: root,
  entryPoints: ["rust/app/src/ai_capabilities/pty.cjs"],
  outfile: "dist/rust-host/ai-pty.js",
  bundle: true,
  format: "iife",
  globalName: "NetcattyAiPty",
  platform: "browser",
  target: "es2022",
  plugins: [{
    name: "pty-text-helpers-only",
    setup(build) {
      build.onResolve({ filter: /^(?:node:(?:child_process|fs|path|url|string_decoder)|iconv-lite)$/ },
        ({ path }) => ({ path, namespace: "pty-text-helpers-only" }));
      build.onLoad({ filter: /.*/, namespace: "pty-text-helpers-only" }, () => ({ contents: "module.exports = {};" }));
    },
  }],
});
