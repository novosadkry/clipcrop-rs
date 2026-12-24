// Writes the licenses of everything that the site contains to dist/licenses.html, like
// scripts/package-windows.ps1 does for the desktop app. Run it after the build.
import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';

const read = (path) => readFileSync(path, 'utf8').replaceAll('\r\n', '\n').trim();
const isLicense = (name) => /^(licen[sc]e|copying|copyright|notice|unlicense)/i.test(name);
const run = (program, ...args) => execFileSync(program, args, { encoding: 'utf8', maxBuffer: 1 << 28 }).trim();
const escape = (text) => text.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;');
const link = (url, text = url) => `<a href="${url}">${escape(text)}</a>`;
/** One part of the page. `about` is HTML, and `text` is not. */
const entry = (name, about, text) => `<h2>${escape(name)}</h2>\n<p>${about}</p>\n<pre>${escape(text)}</pre>\n`;

/** The packages on npm lack a part of their source. */
const MEDIABUNNY = 'https://github.com/Vanilagy/mediabunny/tree/v';
/** Where the source of a library is. */
const SOURCES = {
  mediabunny: MEDIABUNNY,
  '@mediabunny/aac-encoder': MEDIABUNNY,
  gifenc: 'https://www.npmjs.com/package/gifenc/v/',
};
/** What else a library contains, and where its source is. From the library's README. */
const CONTENTS = {
  '@mediabunny/aac-encoder': {
    about:
      ' It contains parts of FFmpeg, unchanged, under the LGPL 2.1 or later: ' +
      link('https://github.com/FFmpeg/FFmpeg/tree/60a2818f76dcd1fee3155b1791304af104a0fc1b', 'source of FFmpeg') +
      '. It was compiled with Emscripten 4.0.21, and contains parts of that under the MIT license: ' +
      link('https://github.com/emscripten-core/emscripten/tree/4.0.21', 'source of Emscripten') +
      '. The README in packages/aac-encoder says how to build it.',
    license: 'licenses/emscripten.txt',
  },
};

/** The Rust libraries. Many share the same text, so each text is written once. */
function crates() {
  const { packages } = JSON.parse(run(
    'cargo', 'metadata', '--format-version', '1', '--locked', '--filter-platform', 'wasm32-unknown-unknown', '--manifest-path', '../Cargo.toml',
  ));
  const owners = new Map();
  const apache = join(dirname(packages.find(({ name }) => name === 'serde').manifest_path), 'LICENSE-APACHE');
  for (const { name, version, source, license, manifest_path } of packages) {
    if (!source) continue;
    const crate = dirname(manifest_path);
    const files = readdirSync(crate, { withFileTypes: true })
      .filter((file) => file.isFile() && isLicense(file.name))
      .map((file) => join(crate, file.name));
    if (files.length === 0) {
      // egui and some others forgot the text, but let everybody choose this license.
      if (!license?.includes('Apache-2.0')) throw new Error(`Found no license of ${name}.`);
      files.push(apache);
    }
    // egui's fonts have licenses of their own.
    const fonts = join(crate, 'fonts');
    if (existsSync(fonts)) files.push(...readdirSync(fonts).filter((name) => name.endsWith('.txt')).map((name) => join(fonts, name)));
    for (const file of files) {
      const text = read(file);
      owners.set(text, (owners.get(text) ?? new Set()).add(link(`https://crates.io/crates/${name}/${version}`, `${name} ${version}`)));
    }
  }
  return [...owners].map(([text, names]) => entry('Rust libraries', [...names].join(', '), text));
}

/** The libraries from npm, all of them unchanged. */
function modules() {
  return Object.entries(JSON.parse(read('package.json')).dependencies).map(([name, version]) => {
    const folder = join('node_modules', name);
    const files = readdirSync(folder, { withFileTypes: true })
      .filter((file) => file.isFile() && isLicense(file.name))
      .map((file) => join(folder, file.name));
    if (files.length === 0) throw new Error(`Found no license of ${name}.`);
    // Those of what a library contains.
    const others = join(folder, 'licenses');
    if (existsSync(others)) {
      const inside = readdirSync(others, { recursive: true, withFileTypes: true }).filter((file) => file.isFile());
      files.push(...inside.map((file) => join(file.parentPath, file.name)).sort());
    }
    if (!SOURCES[name]) throw new Error(`Where is the source of ${name}?`);
    const contents = CONTENTS[name];
    if (contents) files.push(contents.license);
    const source = link(SOURCES[name] + version, 'source');
    return entry(`${name} ${version}`, `Unchanged, ${source}.${contents?.about ?? ''}`, files.map(read).join('\n\n'));
  });
}

/** Rust's own library is a part of every program. The compiler brings the page. */
function standardLibrary() {
  const version = run('rustc', '--version');
  copyFileSync(join(run('rustc', '--print', 'sysroot'), 'share/doc/rust/COPYRIGHT-library.html'), 'dist/licenses-rust.html');
  return `<h2>The standard library of Rust</h2>\n<p>${escape(version)}. ${link('licenses-rust.html', 'Licenses')}, ${link('https://github.com/rust-lang/rust', 'source')}.</p>\n`;
}

// The page on GitHub was built from exactly this commit.
const commit = process.env.GITHUB_SHA;
const source = `https://github.com/novosadkry/clipcrop-rs${commit ? `/tree/${commit}` : ''}`;
const app = entry('ClipCrop', `Free software under the GPL, version 3 or later: ${link(source, 'source code')}. It contains the programs below.`, read('../LICENSE'));
writeFileSync('dist/licenses.html', `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Licenses of ClipCrop</title>
<style>
body { max-width: 50rem; margin: 2rem auto; padding: 0 1rem; background: #1b1b1b; color: #ccc; font: 16px/1.5 system-ui, sans-serif; }
a { color: #8bc1ff; }
pre { max-height: 20rem; overflow: auto; padding: 1rem; background: #111; font-size: 13px; white-space: pre-wrap; }
</style>
</head>
<body>
<h1>Licenses of ClipCrop</h1>
${[app, ...modules(), standardLibrary(), ...crates()].join('\n')}</body>
</html>
`);
