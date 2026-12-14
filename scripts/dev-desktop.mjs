// Use the same packaged assets and native resources as release builds.
// The desktop bridge is only available on the Tauri application origin.
import { execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const env = { ...process.env };
const run = (file, args, cwd = root) =>
  execFileSync(file, args, { cwd, env, stdio: 'inherit' });
if (process.platform === 'win32') {
  run(process.execPath, ['scripts/prepare-rust-windows-resources.mjs']);
  run('pwsh.exe', ['-NoProfile', '-File', 'rust/sunshine-player/scripts/build-player.ps1']);
} else if (process.platform === 'darwin') {
  const { prepareMacosResources } = await import('./prepare-rust-macos-resources.mjs');
  const { prepareMacCrypto } = await import('./prepare-macos-openssl.mjs');
  env.MACOSX_DEPLOYMENT_TARGET = '13.0';
  await prepareMacosResources(root, env);
  prepareMacCrypto([process.arch === 'arm64' ? 'arm64' : 'x86_64'], env);
} else {
  for (const tool of ['mosh', 'et']) run(process.execPath, [env.npm_execpath, 'run', 'fetch:' + tool + ':dev']);
}
run(process.execPath, [env.npm_execpath, 'run', 'build:rust:frontend']);
const tauri = createRequire(import.meta.url).resolve('@tauri-apps/cli/tauri.js');
run(process.execPath, [tauri, 'dev', ...process.argv.slice(2)], join(root, 'rust/app'));
