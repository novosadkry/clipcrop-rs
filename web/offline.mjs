// Tells dist/sw.js which files belong to the app and what is in them. Run it last.
import { createHash } from 'node:crypto';
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const folder = process.argv[2] ?? 'dist';
const worker = join(folder, 'sw.js');
const files = readdirSync(folder, { recursive: true, withFileTypes: true })
  .filter((file) => file.isFile())
  .map((file) => join(file.parentPath, file.name))
  .filter((path) => path !== worker)
  .sort();
const hash = (data) => createHash('sha256').update(data);
// The server gives the page under the name of the folder.
const nameOf = (path) => `./${path.slice(folder.length + 1).replaceAll('\\', '/')}`.replace(/^\.\/index\.html$/, './');
const list = files.map((path) => [nameOf(path), `sha256-${hash(readFileSync(path)).digest('base64')}`]);
const version = hash(JSON.stringify(list)).digest('hex').slice(0, 12);
const code = readFileSync(worker, 'utf8').replace(/^const VERSION=.*\n/, '');
writeFileSync(worker, `const VERSION=${JSON.stringify(version)},FILES=${JSON.stringify(list)};\n${code}`);
