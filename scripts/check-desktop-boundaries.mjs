// Check the source tree before installing dependencies. Works on a fresh clone.
import { readFileSync, readdirSync, existsSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process';
import console from 'node:console';

const failures = [];
const manifest = JSON.parse(readFileSync('package.json', 'utf8'));
const lock = JSON.parse(readFileSync('package-lock.json', 'utf8'));
const retired = /^(?:electron|electron-builder|electron-updater|app-builder-lib|@electron\/.+)$/;
for (const section of ['dependencies', 'devDependencies', 'optionalDependencies', 'overrides']) {
  for (const name of Object.keys(manifest[section] ?? {})) {
    if (retired.test(name)) failures.push(section + ' includes ' + name);
  }
}
for (const key of Object.keys(lock.packages)) {
  if (retired.test(key.split('node_modules/').pop())) failures.push(key);
}
for (const [name, command] of Object.entries(manifest.scripts)) {
  if (/\belectron(?:-builder)?\b|build:preload/i.test(command)) failures.push('npm run ' + name);
}
for (const path of ['electron/main.cjs', 'electron/preload.cjs', 'electron-builder.config.cjs',
  'test-support/bridges/windowManager.cjs', 'test-support/bridges/windowManager/mainWindow.cjs',
  'test-support/bridges/dirtyEditorGuard.cjs', 'test-support/bridges/sessionLogShutdown.cjs',
  'test-support/bridges/clipboardFiles.cjs', 'test-support/bridges/webmDurationPatch.cjs']) {
  if (existsSync(path)) failures.push(path);
}

function inspect(dir) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const file = join(dir, entry.name);
    if (entry.isDirectory()) {
      inspect(file);
      continue;
    }
    if (!entry.isFile() || !/\.[cm]?js$/.test(file)) continue;
    const source = readFileSync(file, 'utf8');
    for (const [, specifier] of source.matchAll(/(?:\brequire(?:\.resolve)?\s*\(|\bimport\s*\(|\bfrom\s+|\bimport\s+)['"]([^'"]+)['"]/g)) {
      if (retired.test(specifier) || /(?:^|\/)(?:electron|test-support)\//.test(specifier)) {
        failures.push(file + ' imports ' + specifier);
      } else if (specifier.startsWith('.') && !specifier.includes('node_modules/') && !existsSync(join(dir, specifier))) {
        failures.push(file + ' cannot find ' + specifier);
      }
    }
  }
}
inspect('runtime');
inspect('rust/app/src');
if (failures.length) {
  console.error(failures.join('\n'));
  process.exitCode = 1;
}
