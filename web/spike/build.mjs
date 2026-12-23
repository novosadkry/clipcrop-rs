// Builds the whole site: the egui shell, the media library, the clip and the
// licenses.
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { brotliCompressSync, gzipSync } from 'node:zlib';
import { makeMeasuredClip } from './clips.mjs';
import { licenses } from './licenses.mjs';

const run = (program, ...args) => execFileSync(program, args, { stdio: 'inherit' });
run('cargo', 'build', '--release', '--locked', '--target', 'wasm32-unknown-unknown', '--manifest-path', 'shell/Cargo.toml');
run('wasm-bindgen', '--target', 'web', '--no-typescript', '--remove-name-section', '--remove-producers-section', '--out-dir', 'site/shell', 'shell/target/wasm32-unknown-unknown/release/spike_shell.wasm');
mkdirSync('site/vendor', { recursive: true });
copyFileSync('node_modules/mediabunny/dist/bundles/mediabunny.min.mjs', 'site/vendor/mediabunny.min.mjs');
writeFileSync('site/licenses.txt', licenses());
makeMeasuredClip('site/clips');

const sizes = {};
for (const file of ['shell/spike_shell_bg.wasm', 'shell/spike_shell.js', 'vendor/mediabunny.min.mjs']) {
  const bytes = readFileSync(`site/${file}`);
  sizes[file] = { bytes: bytes.length, gzip: gzipSync(bytes).length, brotli: brotliCompressSync(bytes).length };
}
writeFileSync('site/sizes.json', JSON.stringify(sizes, null, 1));
console.log(sizes);
