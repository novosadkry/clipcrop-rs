// Serves the pages on this PC only and saves the results. Needs only Node.
import { createServer } from 'node:http';
import { createReadStream, mkdirSync, statSync, writeFileSync } from 'node:fs';
import { extname, join, normalize, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = fileURLToPath(new URL('.', import.meta.url));
const site = join(here, 'site');
export const TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript',
  '.mjs': 'text/javascript',
  '.json': 'application/json',
  '.wasm': 'application/wasm',
  '.mp4': 'video/mp4',
  '.txt': 'text/plain; charset=utf-8',
};
const MOST = 1_000_000;

function save(request, response, port) {
  // Another web page could send something here too.
  if (request.headers.origin !== `http://localhost:${port}`) return response.writeHead(403).end();
  let text = '';
  request.setEncoding('utf8');
  request.on('data', (part) => {
    text += part;
    if (text.length > MOST) request.destroy();
  });
  request.on('end', () => {
    try {
      const { browser, time } = JSON.parse(text);
      const name = /Edg\//.test(browser) ? 'edge' : /Firefox\//.test(browser) ? 'firefox' : /Chrome\//.test(browser) ? 'chrome' : 'other';
      // The page saves again after each step, into the same file.
      const file = `${name}-${new Date(time).getTime()}.json`;
      mkdirSync(join(here, 'results'), { recursive: true });
      writeFileSync(join(here, 'results', file), text);
      console.log(`Saved results/${file}`);
      response.end(file);
    } catch (error) {
      console.error(`Could not save: ${error.message}`);
      response.writeHead(500).end();
    }
  });
}

function send(request, response) {
  const path = decodeURIComponent(new URL(request.url, 'http://localhost').pathname);
  const file = normalize(join(site, path === '/' ? 'index.html' : path));
  let size;
  try {
    const found = statSync(file);
    if (!file.startsWith(site + sep) || !found.isFile()) throw new Error('not a file of the site');
    size = found.size;
  } catch {
    return response.writeHead(404).end();
  }
  response.writeHead(200, {
    'content-type': TYPES[extname(file)] ?? 'application/octet-stream',
    'content-length': size,
    'cache-control': 'no-store',
  });
  createReadStream(file).pipe(response);
}

export function serve(port) {
  return new Promise((resolve, reject) => {
    const server = createServer((request, response) => {
      try {
        if (request.method === 'POST' && request.url === '/results') save(request, response, server.address().port);
        else send(request, response);
      } catch {
        response.writeHead(400).end();
      }
    });
    server.once('error', reject);
    server.listen(port, 'localhost', () => resolve(server));
  });
}
