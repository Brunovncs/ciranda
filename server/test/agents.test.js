// Agents: tokens the owner gives to programs, each held to what it is for.
//
//   node --test server/test/agents.test.js

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';

import { startServer } from './helpers/harness.js';

const DOOR = 'open-sesame';
const ALL = ['sounds', 'messages:read', 'messages:write'];
const OGG = Buffer.from('OggS\u0000\u0002fake audio payload for the test', 'binary');

let harmony;
let owner;
let admin;
let textId;

/** As a person: through the door, with a session. */
const person = (token) => (path, options = {}) => harmony.api(path, { token, password: DOOR, ...options });
/** As an agent: its token, and nothing for the door. */
const agent = (token) => (path, options = {}) => harmony.api(path, { token, ...options });

const make = async (name, scopes) => {
  const res = await owner('/api/agents', { body: { name, scopes } });
  assert.equal(res.status, 201, res.text);
  return res.body;
};
const listed = async (id) => (await owner('/api/agents')).body.agents.find((a) => a.id === id);

before(async () => {
  harmony = await startServer({ prefix: 'harmony-agents-', env: { HARMONY_PASSWORD: DOOR } });
  const register = async (nickname, extra) => (await harmony.api('/api/accounts/register', {
    password: DOOR, body: { nickname, password: 'hunter22', ...extra },
  })).body;
  owner = person((await register('boss', { ownerKey: harmony.ownerKey })).token);
  const second = await register('second');
  admin = person(second.token);
  await owner(`/api/accounts/${second.user.id}/role`, { body: { role: 'admin' } });
  textId = (await owner('/api/channels')).body.channels.find((c) => c.kind === 'text').id;
});

after(() => harmony?.stop());

describe('making an agent', () => {
  it('is the owner\'s alone', async () => {
    assert.equal((await admin('/api/agents', { body: { name: 'x', scopes: ALL } })).status, 403);
    assert.equal((await admin('/api/agents')).status, 403);
    assert.equal((await admin('/api/agents/1/revoke', { method: 'POST' })).status, 403);
  });

  it('gives the token once, and a nickname made of the name', async () => {
    const { agent: made, token } = await make('Claude do João', ['sounds']);
    assert.match(token, /^ciranda_agent_[\w-]{43}$/);
    assert.equal(made.nickname, 'claudedojoao');
    assert.equal(made.name, 'Claude do João');
    assert.deepEqual(made.scopes, ['sounds']);
    assert.equal(made.createdBy, 'boss');
    assert.ok(!(await owner('/api/agents')).text.includes(token));
    assert.equal((await make('Claude do João', ['sounds'])).agent.nickname, 'claudedojoao2');
    assert.equal((await make('🤖', ['sounds'])).agent.nickname, 'agent');
  });

  it('needs a name and known scopes', async () => {
    const refusal = async (body) => (await owner('/api/agents', { body })).body.error;
    assert.equal(await refusal({ name: ' ', scopes: ALL }), 'invalid_name');
    assert.equal(await refusal({ name: 'x'.repeat(33), scopes: ALL }), 'too_long');
    assert.equal(await refusal({ name: 'x\u202Ey', scopes: ALL }), 'bad_characters');
    assert.equal(await refusal({ name: 'x', scopes: [] }), 'bad_scopes');
    assert.equal(await refusal({ name: 'x' }), 'bad_scopes');
    assert.equal(await refusal({ name: 'x', scopes: 'sounds' }), 'bad_scopes');
    assert.equal(await refusal({ name: 'x', scopes: ['sounds', 'everything'] }), 'bad_scopes');
  });

  it('shows everybody a member marked as an agent, and makes nobody of it', async () => {
    const { agent: made } = await make('Marked', ALL);
    const { users } = (await admin('/api/accounts')).body;
    assert.equal(users.find((u) => u.id === made.id).agent, true);
    assert.equal(users.find((u) => u.nickname === 'second').agent, false);
    const role = await owner(`/api/accounts/${made.id}/role`, { body: { role: 'admin' } });
    assert.equal(role.body.error, 'agent_account');
    const login = await harmony.api('/api/accounts/login', { password: DOOR, body: { nickname: 'marked', password: '!' } });
    assert.equal(login.body.error, 'bad_credentials');
  });
});

describe('what a token opens', () => {
  it('says who it is, without the door password', async () => {
    const { token } = await make('Whoami', ['sounds']);
    const res = await agent(token)('/api/agent');
    assert.equal(res.status, 200);
    assert.equal(res.body.agent.name, 'Whoami');
    assert.deepEqual(res.body.agent.scopes, ['sounds']);
  });

  it('is only what its scopes name', async () => {
    const { agent: { id }, token } = await make('Sounds only', ['sounds']);
    const as = agent(token);
    const { hash } = (await as('/api/uploads', { method: 'POST', raw: OGG, contentType: 'audio/ogg' })).body;
    const { clip } = (await as('/api/soundpad', { body: { name: 'drum', emoji: '🥁', hash } })).body;
    assert.equal(clip.uploader, 'soundsonly');
    assert.equal((await as(`/api/soundpad/${clip.id}/rename`, { body: { name: 'roll' } })).status, 200);
    assert.equal((await as('/api/soundpad')).body.clips.length, 1);
    assert.equal((await as(`/api/soundpad/${clip.id}/delete`, { method: 'POST' })).status, 200);
    assert.equal((await as('/api/soundpad/999/delete', { method: 'POST' })).status, 404);

    for (const res of [
      await as('/api/channels'),
      await as(`/api/channels/${textId}/messages`),
      await as(`/api/channels/${textId}/messages`, { body: { body: 'hi' } }),
    ]) assert.deepEqual([res.status, res.body.error], [403, 'missing_scope']);

    // Newest first, the refused and the merely read left out.
    const { actions, lastUsedAt } = await listed(id);
    assert.deepEqual(actions.map((a) => [a.action, a.about]), [
      ['sound.delete', 'roll'], ['sound.rename', 'drum → roll'], ['sound.add', 'drum'],
    ]);
    assert.ok(lastUsedAt > 0);
  });

  it('tells reading from writing', async () => {
    const reader = agent((await make('Reader', ['messages:read'])).token);
    const writer = agent((await make('Writer', ['messages:write'])).token);
    const said = await writer(`/api/channels/${textId}/messages`, { body: { body: 'from a program' } });
    assert.equal(said.status, 201);
    assert.equal(said.body.message.nickname, 'writer');
    assert.equal((await writer(`/api/channels/${textId}/messages`)).body.error, 'missing_scope');
    assert.equal((await writer('/api/channels')).status, 200);
    const read = await reader(`/api/channels/${textId}/messages`);
    assert.equal(read.body.messages.at(-1).body, 'from a program');
    assert.equal((await reader(`/api/channels/${textId}/search?q=program`)).status, 200);
    assert.equal((await reader(`/api/channels/${textId}/messages`, { body: { body: 'x' } })).body.error, 'missing_scope');
  });

  it('is nothing else, with every scope there is', async () => {
    const { agent: { id }, token } = await make('Everything', ALL);
    const as = agent(token);
    const post = (body = {}) => ({ method: 'POST', body });
    const closed = [
      // Asks for no login at all behind the door: a way to become a member.
      ['/api/accounts/register', post({ nickname: 'sneaky', password: 'hunter22' })],
      ['/api/accounts/login', post({ nickname: 'boss', password: 'hunter22' })],
      ['/api/accounts/password', post({ current: '!', password: 'hunter22' })],
      ['/api/accounts/me'], ['/api/accounts'], [`/api/accounts/${id}/role`, post({ role: 'admin' })],
      ['/api/agents'], ['/api/agents', post({ name: 'child', scopes: ALL })], [`/api/agents/${id}/revoke`, post()],
      ['/api/server'], ['/api/server', post({ name: 'mine' })], ['/api/server/storage'],
      ['/api/channels', post({ kind: 'text', name: 'mine' })], [`/api/channels/${textId}/delete`, post()],
      ['/api/soundpad/reorder', post({ ids: [] })], ['/api/session', post({ username: 'x' })], ['/api/streams'],
      ['/api/emojis'], ['/api/dms'], ['/api/inbox'], ['/api/media-key'], ['/api/health'],
      ['/api/soundpad/1/delete/'], ['/API/server'], [`/api/channels/${textId}/messages/../../server`],
    ];
    for (const [path, options] of closed) {
      const res = await as(path, options);
      assert.deepEqual([path, res.status, res.body?.error], [path, 403, 'not_for_agents']);
    }
    const socket = harmony.connect(token);
    const hello = await socket.hello();
    assert.notEqual(hello.type, 'hello-ok');
    await socket.close();
  });

  it('is refused in a loop, before the thirtieth sound', async () => {
    const as = agent((await make('Looping', ['messages:write'])).token);
    let refused = null;
    for (let i = 0; i < 30 && !refused; i += 1) {
      const res = await as(`/api/channels/${textId}/messages`, { body: { body: `n ${i}` } });
      if (res.status !== 201) refused = res;
    }
    assert.equal(refused?.status, 429);
    assert.ok(refused.body.retryAfterSec > 0);
  });
});

describe('revoking an agent', () => {
  it('ends the token at once, and keeps what it wrote', async () => {
    const { agent: { id }, token } = await make('Going', ALL);
    await agent(token)(`/api/channels/${textId}/messages`, { body: { body: 'last words' } });
    assert.equal((await owner(`/api/agents/${id}/revoke`, { method: 'POST' })).status, 200);
    const after_ = await agent(token)('/api/agent');
    assert.deepEqual([after_.status, after_.body.error], [401, 'bad_agent_token']);
    assert.equal(await listed(id), undefined);
    assert.ok(!(await owner('/api/accounts')).body.users.some((u) => u.id === id));
    const { messages } = (await owner(`/api/channels/${textId}/messages`)).body;
    assert.equal(messages.find((m) => m.body === 'last words').nickname, 'going');
    assert.equal((await owner(`/api/agents/${id}/revoke`, { method: 'POST' })).body.error, 'no_such_agent');
  });

  it('leaves nothing of one that wrote nothing, its sounds aside', async () => {
    const { agent: { id }, token } = await make('Quiet', ['sounds']);
    const { hash } = (await agent(token)('/api/uploads', { method: 'POST', raw: OGG, contentType: 'audio/ogg' })).body;
    const { clip } = (await agent(token)('/api/soundpad', { body: { name: 'stays', hash } })).body;
    await owner(`/api/agents/${id}/revoke`, { method: 'POST' });
    const kept = (await owner('/api/soundpad')).body.clips.find((c) => c.id === clip.id);
    assert.equal(kept.uploader, null);
    assert.equal((await make('Quiet', ['sounds'])).agent.nickname, 'quiet');
  });
});
