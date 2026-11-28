// The integration-test harness: a real server process on a free port, a
// fake MediaMTX in front of it, a fresh data directory, and the HTTP and
// socket helpers every file talks to it with.
//
//   const harmony = await startServer({ env: { HARMONY_PASSWORD: 'x' } });
//   const res = await harmony.api('/api/health');
//   await harmony.stop();

import http from 'node:http';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { dirname, resolve } from 'node:path';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';

export const serverEntry = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', 'src', 'index.js');

/** The first-start banner prints the owner key alone on a boxed line. */
const OWNER_KEY_LINE = /^\s*│\s+([A-Za-z0-9_-]{20,})\s+│$/m;
const READY_LINE = /control server on http:\/\/[^\s]+:(\d+)/;

const START_TIMEOUT_MS = 10_000;
const KILL_AFTER_MS = 4000;

/** Answer a MediaMTX list endpoint (`/v3/paths/list` and the like) with `items`. */
export function listReply(res, items = []) {
  res.writeHead(200, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify({ itemCount: items.length, pageCount: 1, items }));
  return true;
}

/**
 * A stand-in for MediaMTX's control API on a free port. `handler(req, res)`
 * goes first and returns true when it answered; otherwise the two list
 * endpoints the server polls are empty and anything else is a 404.
 */
export async function startFakeMediaMtx(handler) {
  const server = http.createServer((req, res) => {
    if (handler?.(req, res)) return;
    if (req.url.startsWith('/v3/paths/list') || req.url.startsWith('/v3/webrtcsessions/list')) {
      listReply(res, []);
      return;
    }
    res.writeHead(404).end();
  });
  await new Promise((done, fail) => {
    server.once('error', fail);
    server.listen(0, '127.0.0.1', done);
  });
  const { port } = server.address();
  return {
    server,
    port,
    url: `http://127.0.0.1:${port}`,
    close: () => new Promise((done) => {
      server.closeAllConnections?.();
      server.close(() => done());
    }),
  };
}

/** SIGTERM, then SIGKILL if it has not gone in four seconds. Resolves once it has exited. */
export function terminate(child) {
  return new Promise((done) => {
    if (!child || child.exitCode !== null || child.signalCode !== null) {
      done();
      return;
    }
    const timer = setTimeout(() => child.kill('SIGKILL'), KILL_AFTER_MS);
    child.once('exit', () => {
      clearTimeout(timer);
      done();
    });
    child.kill('SIGTERM');
  });
}

/** The parent's environment without any HARMONY_* setting that would leak into the server. */
function cleanEnv() {
  const env = { ...process.env };
  for (const key of Object.keys(env)) {
    if (key.startsWith('HARMONY_')) delete env[key];
  }
  return env;
}

/**
 * A socket client over Node's global WebSocket -- the same browser-shaped
 * constructor the desktop client's runtime uses, so nothing here can lean on
 * custom headers. Nothing is sent until `hello()` (or `send`/`request`).
 */
export function wsClient(url, token) {
  const ws = new WebSocket(url);
  const inbox = [];
  const waiters = [];
  ws.addEventListener('message', (event) => {
    const msg = JSON.parse(event.data);
    inbox.push(msg);
    for (let i = waiters.length - 1; i >= 0; i -= 1) {
      if (waiters[i].match(msg)) {
        waiters[i].resolve(msg);
        waiters.splice(i, 1);
      }
    }
  });
  const closed = new Promise((done) => ws.addEventListener('close', (e) => done(e)));

  const client = {
    ws,
    inbox,
    /** Resolves with the close event, whenever the socket closes. */
    closed,

    /** The first message matching `match`, one already received or one still to come. */
    next(match, { timeoutMs = 5000 } = {}) {
      const found = inbox.find(match);
      if (found) return Promise.resolve(found);
      return new Promise((done, fail) => {
        const timer = setTimeout(
          () => fail(new Error(`timed out; saw ${JSON.stringify(inbox.map((m) => m.type))}`)),
          timeoutMs,
        );
        waiters.push({ match, resolve: (m) => { clearTimeout(timer); done(m); } });
      });
    },

    /** A string goes as it is, anything else as JSON. */
    send(payload) {
      ws.send(typeof payload === 'string' ? payload : JSON.stringify(payload));
    },

    /** Send with an rid and wait for the reply carrying it back. */
    request(payload) {
      const rid = Math.random().toString(36).slice(2);
      client.send({ ...payload, rid });
      return client.next((m) => m.rid === rid);
    },

    async ready() {
      if (ws.readyState !== WebSocket.OPEN) {
        await new Promise((done, fail) => {
          ws.addEventListener('open', done, { once: true });
          ws.addEventListener('close', () => fail(new Error('closed before open')), { once: true });
        });
      }
      return client;
    },

    /** Open, then say hello with the token; resolves with the reply, hello-ok or not. */
    async hello(extra = {}) {
      await client.ready();
      return client.request({ type: 'hello', token, ...extra });
    },

    close() {
      ws.close();
      return closed;
    },
  };
  return client;
}

/**
 * Boot the server (src/index.js) against a fake MediaMTX.
 *
 * @param {object} [options]
 * @param {Record<string, string>} [options.env] added to, or overriding, the defaults below
 * @param {(req: http.IncomingMessage, res: http.ServerResponse) => boolean} [options.mediamtx]
 *   answers the fake MediaMTX's requests first; return true when it did (see listReply)
 * @param {string} [options.dataDir] use this directory, and leave it behind on stop
 * @param {string} [options.prefix] the temp directory's name prefix. Start it with a dot to
 *   live like ~/.ciranda does: Express 5 refuses to send files from one unless told to.
 * @param {boolean} [options.echoStderr] copy the server's stderr to this process's, as `[server] ...`
 */
export async function startServer({
  env = {}, mediamtx, dataDir, prefix = 'harmony-test-', echoStderr = true,
} = {}) {
  const ownsDataDir = !dataDir;
  const mtx = await startFakeMediaMtx(mediamtx);

  const harmony = {
    /** http://127.0.0.1:PORT -- changes on restart, so read it at call time. */
    base: null,
    port: null,
    wsUrl: null,
    /** The key the first start printed; kept across a restart that prints none. */
    ownerKey: null,
    dataDir: dataDir ?? mkdtempSync(resolve(tmpdir(), prefix)),
    mtx,
    child: null,
    /** Everything the server has written, across restarts: each stream, and both as they arrived. */
    stdout: '',
    stderr: '',
    log: '',

    api,
    connect: (token) => wsClient(harmony.wsUrl, token),

    /** Stop the process and start another on the same data directory and MediaMTX, with `env` on top. */
    async restart({ env: extra = {} } = {}) {
      await terminate(harmony.child);
      await launch({ ...env, ...extra });
    },

    async stop() {
      await terminate(harmony.child);
      await mtx.close();
      if (ownsDataDir) rmSync(harmony.dataDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
    },
  };

  function launch(extraEnv) {
    return new Promise((done, fail) => {
      const child = spawn(process.execPath, [serverEntry], {
        env: {
          ...cleanEnv(),
          HARMONY_PORT: '0',
          HARMONY_HOST: '127.0.0.1',
          HARMONY_DATA_DIR: harmony.dataDir,
          HARMONY_MEDIAMTX_API: mtx.url,
          HARMONY_POLL_INTERVAL_MS: '200',
          HARMONY_SIGNALING_URL: 'http://media.test:8889',
          ...extraEnv,
        },
        stdio: ['ignore', 'pipe', 'pipe'],
      });
      harmony.child = child;

      let started = false;
      const timer = setTimeout(() => {
        child.kill('SIGKILL');
        fail(new Error(`server did not start:\n${harmony.log}`));
      }, START_TIMEOUT_MS);
      child.once('exit', (code) => {
        if (started) return;
        clearTimeout(timer);
        fail(new Error(`server exited with ${code} before it started:\n${harmony.log}`));
      });

      let out = '';
      child.stdout.on('data', (b) => {
        const text = b.toString();
        out += text;
        harmony.stdout += text;
        harmony.log += text;
        const key = OWNER_KEY_LINE.exec(out);
        if (key) harmony.ownerKey = key[1];
        const ready = !started && READY_LINE.exec(out);
        if (ready) {
          started = true;
          clearTimeout(timer);
          harmony.port = Number(ready[1]);
          harmony.base = `http://127.0.0.1:${harmony.port}`;
          harmony.wsUrl = `ws://127.0.0.1:${harmony.port}/ws`;
          done();
        }
      });
      child.stderr.on('data', (b) => {
        const text = b.toString();
        harmony.stderr += text;
        harmony.log += text;
        if (echoStderr) process.stderr.write(`[server] ${text}`);
      });
    });
  }

  /**
   * One request. `body` goes as JSON, `raw` as bytes of `contentType`;
   * `password` is the server's shared door key, not an account's.
   * A GET given a body is sent as a POST.
   */
  async function api(path, {
    method = 'GET', body, token, raw, contentType, password, headers = {},
  } = {}) {
    const res = await fetch(`${harmony.base}${path}`, {
      method: method === 'GET' && body ? 'POST' : method,
      headers: {
        ...(body ? { 'Content-Type': 'application/json' } : {}),
        ...(raw ? { 'Content-Type': contentType ?? 'application/octet-stream' } : {}),
        ...(token ? { Authorization: `Bearer ${token}` } : {}),
        ...(password ? { 'X-Harmony-Password': password } : {}),
        ...headers,
      },
      ...(body ? { body: JSON.stringify(body) } : {}),
      ...(raw ? { body: raw } : {}),
    });
    const buffer = Buffer.from(await res.arrayBuffer());
    const text = buffer.toString();
    let json = null;
    try { json = JSON.parse(text); } catch { /* empty, binary or not JSON */ }
    return { status: res.status, body: json, text, buffer, headers: res.headers };
  }

  try {
    await launch(env);
  } catch (err) {
    await harmony.stop();
    throw err;
  }
  return harmony;
}
