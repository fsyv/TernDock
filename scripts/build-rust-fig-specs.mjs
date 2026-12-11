import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import figSpecs from '../electron/main/registerBridges.cjs';

const root = fileURLToPath(new URL('../', import.meta.url));
const electronDir = path.join(root, 'electron');
const out = path.join(root, 'dist', 'fig-specs');
await mkdir(out, { recursive: true });

const lists = {
  default: await figSpecs.listFigSpecs(electronDir),
  macos: await figSpecs.listFigSpecs(electronDir, 'macos'),
};
const defaultIds = Object.create(null);
const macOverrides = Object.create(null);
let id = 0;
const writeSpec = async content => {
  const file = id++;
  await writeFile(path.join(out, file + '.json'), content);
  return file;
};
async function load(name, os) {
  try {
    const spec = await figSpecs.loadFigSpec(electronDir, name, os);
    return spec ? JSON.stringify(spec) : null;
  } catch (error) {
    console.warn('[Fig]', name, error.message);
    return null;
  }
}
const defaults = new Set(lists.default);
const macos = new Set(lists.macos);
for (const name of new Set([...lists.default, ...lists.macos])) {
  const standard = defaults.has(name) ? await load(name) : null;
  if (standard) defaultIds[name] = await writeSpec(standard);
  if (!macos.has(name)) continue;
  const mac = await load(name, 'macos');
  if (mac !== standard) macOverrides[name] = mac ? await writeSpec(mac) : null;
}
await writeFile(path.join(out, 'index.json'), JSON.stringify({ lists, defaultIds, macOverrides }));
console.log('Packaged ' + id + ' original Fig command specifications.');
