// What start.cmd runs.
import { serve } from './serve.mjs';

const server = await serve(8321).catch(() => serve(0));
console.log(`Open this address in Chrome, then in Edge, then in Firefox:

  http://localhost:${server.address().port}

Close this window when you are done.`);
