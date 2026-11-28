// HARMONY_SIGNALING_URL=auto: every client is sent to MediaMTX on the host it
// used to reach this server, so a server known by a LAN address and a
// Tailscale address gives media to clients on either.
//
//   node --test server/test/signaling.test.js

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import WebSocket from 'ws';

import { parseSignaling, signalingBaseFor } from '../src/config.js';
import { startServer } from './helpers/harness.js';

const LAN = '192.168.1.10:8080';
const TAILSCALE = '100.101.102.103:8080';

describe('parsing HARMONY_SIGNALING_URL', () => {
  it('leaves an explicit URL alone, whatever host the client used', () => {
    const s = parseSignaling('https://media.example.com/');
    assert.equal(s.auto, null);
    assert.equal(signalingBaseFor(s, LAN), 'https://media.example.com');
    assert.equal(parseSignaling(undefined).base, 'http://localhost:8889');
  });

  it('auto keeps the scheme, port and path and takes the host from the request', () => {
    const bare = parseSignaling('auto');
    assert.equal(signalingBaseFor(bare, LAN), 'http://192.168.1.10:8889');
    assert.equal(signalingBaseFor(bare, TAILSCALE), 'http://100.101.102.103:8889');
    assert.equal(signalingBaseFor(bare, '[fd7a:115c::1]:8080'), 'http://[fd7a:115c::1]:8889');
    assert.equal(signalingBaseFor(bare, 'pi.local'), 'http://pi.local:8889');

    const proxied = parseSignaling('https://auto/mtx/');
    assert.equal(signalingBaseFor(proxied, 'harmony.example.com'), 'https://harmony.example.com/mtx');
  });

  it('falls back to localhost for a missing or odd Host header', () => {
    const s = parseSignaling('auto');
    for (const host of [undefined, '', 'evil.example/path', 'user@host', 'a b']) {
      assert.equal(signalingBaseFor(s, host), 'http://localhost:8889', String(host));
    }
  });
});

let harmony;

/** An HTTP request that claims to have come in through `host`. */
function request(method, path, host, body, token) {
  return new Promise((done, fail) => {
    const data = body ? JSON.stringify(body) : null;
    const req = http.request(
      {
        host: '127.0.0.1',
        port: harmony.port,
        method,
        path,
        headers: {
          Host: host,
          ...(data ? { 'Content-Type': 'application/json' } : {}),
          ...(token ? { Authorization: `Bearer ${token}` } : {}),
        },
      },
      (res) => {
        let text = '';
        res.on('data', (c) => { text += c; });
        res.on('end', () => done({ status: res.statusCode, body: text ? JSON.parse(text) : null }));
      },
    );
    req.on('error', fail);
    req.end(data);
  });
}

/** Opens a socket through `host`, says hello, and sends one request. */
async function overSocket(host, token, payload) {
  const ws = new WebSocket(harmony.wsUrl, { headers: { Host: host } });
  const replies = new Map();
  ws.on('message', (data) => {
    const msg = JSON.parse(String(data));
    replies.get(msg.rid)?.(msg);
  });
  await new Promise((done, fail) => { ws.once('open', done); ws.once('error', fail); });
  const ask = (body) => new Promise((done) => {
    const rid = Math.random().toString(36).slice(2);
    replies.set(rid, done);
    ws.send(JSON.stringify({ ...body, rid }));
  });
  assert.equal((await ask({ type: 'hello', token })).type, 'hello-ok');
  const reply = await ask(payload);
  ws.close();
  return reply;
}

describe('a server on auto', () => {
  before(async () => {
    harmony = await startServer({
      prefix: 'harmony-sig-',
      env: { HARMONY_POLL_INTERVAL_MS: '100', HARMONY_SIGNALING_URL: 'auto' },
    });
    await new Promise((r) => setTimeout(r, 300));
  });

  after(async () => {
    await harmony?.stop();
  });

  it('reports a signaling base per address in /api/health', async () => {
    assert.equal((await request('GET', '/api/health', LAN)).body.signalingBase, 'http://192.168.1.10:8889');
    assert.equal((await request('GET', '/api/health', TAILSCALE)).body.signalingBase, 'http://100.101.102.103:8889');
  });

  it('hands out WHIP and WHEP URLs on the address the client used', async () => {
    const res = await request('POST', '/api/session', TAILSCALE, { username: 'carol' });
    assert.equal(res.status, 200);
    assert.match(res.body.whipUrl, /^http:\/\/100\.101\.102\.103:8889\/carol\/whip\?token=/);

    const streams = await request('GET', '/api/streams', LAN);
    assert.equal(streams.status, 200);
  });

  it('gives each socket channel URLs on its own address', async () => {
    const reg = await request('POST', '/api/accounts/register', LAN, { nickname: 'dave', password: 'hunter22', ownerKey: harmony.ownerKey });
    assert.equal(reg.status, 201, JSON.stringify(reg.body));
    const token = reg.body.token;
    const channels = (await request('GET', '/api/channels', LAN, null, token)).body.channels;
    const voice = channels.find((c) => c.kind === 'voice').id;

    const fromLan = await overSocket(LAN, token, { type: 'voice:join', channelId: voice });
    assert.equal(fromLan.type, 'voice:joined');
    assert.equal(fromLan.whepBase, 'http://192.168.1.10:8889');
    assert.match(fromLan.publish.voice, /^http:\/\/192\.168\.1\.10:8889\/vc-/);

    const fromTailscale = await overSocket(TAILSCALE, token, { type: 'voice:join', channelId: voice });
    assert.equal(fromTailscale.whepBase, 'http://100.101.102.103:8889');
    assert.match(fromTailscale.publish.cam, /^http:\/\/100\.101\.102\.103:8889\/vc-.*\/whip\?token=/);
  });
});
