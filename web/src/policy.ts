/**
 * What the site may do, for the header `content-security-policy`. The point is that no code in
 * the workers, where the libraries read the video, can send it to another site. Own servers
 * send the same, see the `Caddyfile`. GitHub Pages cannot, so there `sw.ts` adds it from the
 * second start on.
 *
 * Mediabunny starts workers from `blob:` addresses, and `inline.ts` reads and runs them.
 */
export const POLICY = [
  "default-src 'none'",
  "script-src 'self' 'wasm-unsafe-eval' 'unsafe-eval'",
  "worker-src 'self' blob:",
  "connect-src 'self' blob:",
  "img-src 'self'",
  "style-src 'unsafe-inline'",
  "manifest-src 'self'",
  "base-uri 'none'",
  "form-action 'none'",
].join('; ');
