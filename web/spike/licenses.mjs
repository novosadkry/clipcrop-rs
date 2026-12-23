// Collects the licenses of everything that the site contains, like
// scripts/package-windows.ps1 does for the desktop app.
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';

const heading = (names) => `${'='.repeat(80)}\n${names}\n${'='.repeat(80)}\n`;

export function licenses() {
  const { packages } = JSON.parse(execFileSync('cargo', [
    'metadata', '--format-version', '1', '--locked', '--filter-platform', 'wasm32-unknown-unknown', '--manifest-path', 'shell/Cargo.toml',
  ], { encoding: 'utf8', maxBuffer: 1 << 28 }));
  // Many libraries share the same text, so each text is written once.
  const owners = new Map();
  for (const { source, manifest_path } of packages) {
    if (!source) continue;
    const crate = dirname(manifest_path);
    const files = readdirSync(crate, { withFileTypes: true })
      .filter((entry) => entry.isFile() && /^(licen[sc]e|copying|copyright|notice|unlicense)/i.test(entry.name))
      .map((entry) => join(crate, entry.name));
    // egui's fonts have licenses of their own.
    const fonts = join(crate, 'fonts');
    if (existsSync(fonts)) files.push(...readdirSync(fonts).filter((name) => name.endsWith('.txt')).map((name) => join(fonts, name)));
    for (const file of files) {
      const text = readFileSync(file, 'utf8').replaceAll('\r\n', '\n').trim();
      owners.set(text, (owners.get(text) ?? new Set()).add(basename(crate)));
    }
  }
  if (owners.size === 0) throw new Error('Found no licenses of Rust libraries.');
  return [
    `${heading('ClipCrop: https://github.com/novosadkry/clipcrop-rs')}\n${readFileSync('../../LICENSE', 'utf8')}`,
    `${heading('Mediabunny, unchanged. Source: https://github.com/Vanilagy/mediabunny')}\n${readFileSync('node_modules/mediabunny/LICENSE', 'utf8')}`,
    ...[...owners].map(([text, names]) => `${heading([...names].join(', '))}\n${text}\n`),
  ].join('\n');
}
