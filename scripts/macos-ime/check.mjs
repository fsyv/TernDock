// Exercise the real NSTextInputClient / WKWebView path without switching
// the system keyboard, activating another app or starting a remote session.
import { build } from "esbuild";
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

if (process.platform !== "darwin") throw new Error("Requires macOS and the Command Line Tools.");
const here = fileURLToPath(new URL("./", import.meta.url));
const root = join(here, "../..");
const assets = join(root, "dist/assets");
const styles = readdirSync(assets).filter(file => /^index-[\w-]+\.css$/.test(file));
if (styles.length !== 1) throw new Error("Build the frontend first with npm run build:rust:frontend.");
const scratch = join(root, "rust/app/target");
mkdirSync(scratch, { recursive: true });
const dir = mkdtempSync(join(scratch, "ime-"));
try {
  const html = join(dir, "index.html");
  const app = join(dir, "ime");
  copyFileSync(join(assets, styles[0]), join(dir, "app.css"));
  writeFileSync(html, `<!doctype html><meta charset="utf-8">
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'self' file:; style-src 'unsafe-inline' 'self' file:; base-uri 'none'; form-action 'none'">
    <link rel="stylesheet" href="app.css">
    <style>#surface{position:fixed;inset:24px;overflow:hidden}</style>
    <div id="root"></div><script src="fixture.js"></script>`);
  await build({
    entryPoints: [join(here, "fixture.tsx")], bundle: true, minify: true,
    jsx: "automatic", define: { "import.meta": "{}" }, outfile: join(dir, "fixture.js"),
  });
  execFileSync("xcrun", ["clang", "-fobjc-arc", "-Wall", "-framework", "Cocoa", "-framework", "WebKit",
    join(here, "input.m"), "-o", app], { stdio: "inherit" });
  for (const mode of ["application", "desktop", "sunshine"]) {
    execFileSync(app, [html, mode], { stdio: "inherit", timeout: 30000 });
  }
} finally {
  rmSync(dir, { recursive: true, force: true });
}
