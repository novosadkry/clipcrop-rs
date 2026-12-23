// Makes the zip for the owner's PC. Usage: node pack.mjs OUTPUT_FOLDER
import { execFileSync } from 'node:child_process';
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const name = 'clipcrop-web-test';
const out = resolve(process.argv[2]);
const folder = join(out, name);
rmSync(folder, { recursive: true, force: true });
rmSync(`${folder}.zip`, { force: true });
mkdirSync(folder, { recursive: true });
for (const file of ['serve.mjs', 'start.mjs', 'site']) cpSync(file, join(folder, file), { recursive: true });
writeFileSync(join(folder, 'start.cmd'), readFileSync('start.cmd', 'utf8').replace(/\r?\n/g, '\r\n'));
execFileSync('zip', ['-qr', `${name}.zip`, name], { cwd: out });
