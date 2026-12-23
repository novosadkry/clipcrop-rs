// Writes the licenses of everything that the site contains to dist/licenses.txt, like
// scripts/package-windows.ps1 does for the desktop app. Run it after the build.
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';

const read = (path) => readFileSync(path, 'utf8').replaceAll('\r\n', '\n').trim();
const isLicense = (name) => /^(licen[sc]e|copying|copyright|notice|unlicense)/i.test(name);
const entry = (names, text) => `${'='.repeat(80)}\n${names}\n${'='.repeat(80)}\n\n${text}\n`;

/** The Rust libraries. Many share the same text, so each text is written once. */
function crates() {
  const { packages } = JSON.parse(execFileSync('cargo', [
    'metadata', '--format-version', '1', '--locked', '--filter-platform', 'wasm32-unknown-unknown', '--manifest-path', '../Cargo.toml',
  ], { encoding: 'utf8', maxBuffer: 1 << 28 }));
  const owners = new Map();
  for (const { source, manifest_path } of packages) {
    if (!source) continue;
    const crate = dirname(manifest_path);
    const files = readdirSync(crate, { withFileTypes: true })
      .filter((file) => file.isFile() && isLicense(file.name))
      .map((file) => join(crate, file.name));
    // egui's fonts have licenses of their own.
    const fonts = join(crate, 'fonts');
    if (existsSync(fonts)) files.push(...readdirSync(fonts).filter((name) => name.endsWith('.txt')).map((name) => join(fonts, name)));
    for (const file of files) {
      const text = read(file);
      owners.set(text, (owners.get(text) ?? new Set()).add(basename(crate)));
    }
  }
  if (owners.size === 0) throw new Error('Found no licenses of Rust libraries.');
  return [...owners].map(([text, names]) => entry([...names].join(', '), text));
}

/** The libraries from npm, all of them unchanged. */
function modules() {
  return Object.entries(JSON.parse(read('package.json')).dependencies).map(([name, version]) => {
    const folder = join('node_modules', name);
    const file = readdirSync(folder).find(isLicense);
    if (!file) throw new Error(`Found no license of ${name}.`);
    const source = `https://www.npmjs.com/package/${name}/v/${version}`;
    return entry(`${name} ${version}, unchanged. Source: ${source}`, read(join(folder, file)));
  });
}

const app = entry('ClipCrop. Source: https://github.com/novosadkry/clipcrop-rs', read('../LICENSE'));
writeFileSync('dist/licenses.txt', [app, ...modules(), ...crates()].join('\n'));
