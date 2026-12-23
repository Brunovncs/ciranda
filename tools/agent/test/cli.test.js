// The command line, run as a process against a real server.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import http from 'node:http';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

import { ALL, setUp, tool } from './helpers.js';

let t;
let made;

/** Run it, with `input` on stdin; whatever it printed, parsed. */
function cli(args, { input = '', config = t.config } = {}) {
  return new Promise((done, fail) => {
    const child = spawn(process.execPath, [tool('ciranda.mjs'), ...args], {
      env: { ...process.env, CIRANDA_AGENT_CONFIG: config },
    });
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', (b) => { stdout += b; });
    child.stderr.on('data', (b) => { stderr += b; });
    child.once('error', fail);
    child.once('close', (code) => {
      const parse = (text) => { try { return JSON.parse(text); } catch { return null; } };
      done({ code, stderr, out: parse(stdout), err: parse(stderr) });
    });
    child.stdin.end(input);
  });
}

const clips = async () => (await cli(['sounds'])).out.clips;

before(async () => { t = await setUp(); });
after(() => t?.tearDown());

describe('connecting', () => {
  it('comes before anything else', async () => {
    const res = await cli(['sounds']);
    assert.equal(res.code, 1);
    assert.equal(res.err.error, 'not_connected');
  });

  it('will not send a token over plain http to another machine', async () => {
    assert.equal((await cli(['connect', 'x', 'http://example.org'], { input: 'x\n' })).err.error, 'insecure_url');
  });

  it('says so when the server is too old to have agents', async () => {
    const old = http.createServer((_req, res) => res.end(JSON.stringify({ ok: true, features: ['inbox'] })));
    await new Promise((done) => { old.listen(0, '127.0.0.1', done); });
    const res = await cli(['connect', 'x', `http://127.0.0.1:${old.address().port}`], { input: 'x\n' });
    old.close();
    assert.equal(res.err.error, 'server_too_old');
  });

  it('keeps nothing when the token is wrong or missing', async () => {
    const url = t.harmony.base;
    assert.equal((await cli(['connect', 'home', url], { input: 'ciranda_agent_nope\n' })).err.error, 'bad_agent_token');
    assert.equal((await cli(['connect', 'home', url])).err.error, 'no_token');
    assert.ok(!existsSync(t.config));
  });

  it('takes the token from stdin and says who it is', async () => {
    made = await t.makeAgent('Claude', ALL);
    const res = await cli(['connect', 'home', t.harmony.base], { input: `${made.token}\n` });
    assert.equal(res.code, 0, res.stderr);
    assert.equal(res.out.agent.name, 'Claude');
    assert.deepEqual((await cli(['servers'])).out.servers, [{ alias: 'home', url: t.harmony.base }]);
    assert.deepEqual((await cli(['whoami'])).out.agent.scopes, ALL);
  });
});

describe('sounds', () => {
  it('are added with a name and an emoji', async () => {
    const res = await cli(['sound-add', t.file('drum.ogg'), '--name', 'Tambor', '--emoji', '🥁']);
    assert.equal(res.code, 0, res.stderr);
    assert.deepEqual([res.out.added[0].name, res.out.added[0].emoji], ['Tambor', '🥁']);
  });

  it('are named after their files, and never added twice', async () => {
    const res = await cli(['sound-add', t.file('drum.ogg'), t.file('palmas.ogg'), t.file('copy.ogg', 'palmas.ogg')]);
    assert.deepEqual(res.out.added.map((c) => c.name), ['palmas']);
    assert.deepEqual(res.out.alreadyThere.map((c) => c.name), ['Tambor', 'palmas']);
    assert.equal((await clips()).length, 2);
  });

  it('are not added at all when one of the files is wrong', async () => {
    const big = join(t.dir, 'big.ogg');
    writeFileSync(big, Buffer.alloc(2 * 1024 * 1024 + 1));
    const errorOf = async (path) => (await cli(['sound-add', t.file('fine.ogg'), path])).err.error;
    assert.equal(await errorOf(join(t.dir, 'missing.ogg')), 'unreadable');
    assert.equal(await errorOf(big), 'file_too_large');
    assert.equal(await errorOf(t.file('notes.txt')), 'type_not_allowed');
    assert.equal((await clips()).length, 2);
  });

  it('keep their emoji when renamed, and can be deleted', async () => {
    const [drum] = await clips();
    const { out: { clip } } = await cli(['sound-rename', String(drum.id), 'Rufar']);
    assert.deepEqual([clip.name, clip.emoji], ['Rufar', '🥁']);
    assert.equal((await cli(['sound-delete', String(drum.id)])).code, 0);
    assert.equal((await cli(['sound-delete', String(drum.id)])).err.error, 'no_such_clip');
    assert.equal((await cli(['sound-delete', 'drum'])).err.error, 'usage');
  });
});

describe('messages', () => {
  it('are sent by channel name, with a file, read back and found', async () => {
    const channel = (await cli(['channels'])).out.channels.find((c) => c.kind === 'text');
    await cli(['say', channel.name, 'first']);
    const said = await cli(['say', `#${channel.name}`, 'olá, ação', '--file', t.file('note.ogg')]);
    assert.equal(said.code, 0, said.stderr);
    const { out: { messages } } = await cli(['messages', String(channel.id), '--limit', '1']);
    assert.deepEqual(messages.map((m) => [m.body, m.attachmentName]), [['olá, ação', 'note.ogg']]);
    const older = await cli(['messages', channel.name, '--before', String(messages[0].id)]);
    assert.deepEqual(older.out.messages.map((m) => m.body), ['first']);
    assert.equal((await cli(['search', channel.name, 'ação'])).out.messages.length, 1);
    assert.equal((await cli(['say', 'nowhere', 'x'])).err.error, 'no_such_channel');
  });
});

describe('several servers', () => {
  it('have to be told apart', async () => {
    const config = join(t.dir, 'two.json');
    const { home } = JSON.parse(readFileSync(t.config, 'utf8'));
    writeFileSync(config, JSON.stringify({ home, other: home }));
    assert.equal((await cli(['sounds'], { config })).err.error, 'which_server');
    assert.equal((await cli(['sounds', '--server', 'home'], { config })).code, 0);
    assert.equal((await cli(['sounds', '--server', 'nope'], { config })).err.error, 'no_such_server');
    assert.equal((await cli(['disconnect', 'other'], { config })).code, 0);
    assert.equal((await cli(['sounds'], { config })).code, 0);
  });
});

it('says a revoked token was revoked', async () => {
  await t.owner(`/api/agents/${made.agent.id}/revoke`, { method: 'POST' });
  assert.equal((await cli(['sounds'])).err.error, 'bad_agent_token');
});
