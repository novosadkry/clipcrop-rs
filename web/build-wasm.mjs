// Compiles the app for the browser into src/wasm. With --dev it is quicker to
// build, and larger and slower to run.
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const [profile, folder] = process.argv.includes('--dev') ? ['dev', 'debug'] : ['web', 'web'];
const run = (program, ...args) => execFileSync(program, args, { cwd: root, stdio: 'inherit' });
run('cargo', 'build', '--locked', '--target', 'wasm32-unknown-unknown', '--profile', profile);
const target = process.env.CARGO_TARGET_DIR ?? 'target';
const small = profile === 'web' ? ['--remove-name-section', '--remove-producers-section'] : [];
run('wasm-bindgen', '--target', 'web', ...small, '--out-dir', 'web/src/wasm', `${target}/wasm32-unknown-unknown/${folder}/clipcrop.wasm`);
