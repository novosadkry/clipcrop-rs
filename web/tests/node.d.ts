// Node's own types would be one more package, only for the tests.
declare module 'node:*';
declare const process: { env: Record<string, string | undefined> };

