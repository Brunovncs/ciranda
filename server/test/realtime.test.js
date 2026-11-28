// The WebSocket layer: authentication, voice presence, and the force-mute
// path that the Phase 0 spike showed depends on the auth hook rather than on
// kicking the session.
//
//   node --test server/test/realtime.test.js

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';

import { VoiceRooms, VOICE_HARD_CAP, channelPath } from '../src/channels.js';
import { startServer } from './helpers/harness.js';

let harmony;
let ownerToken;
let memberToken;
let voiceChannelId;
let lockedChannelId;

const api = (path, options) => harmony.api(path, options);
const connect = (token) => harmony.connect(token);

before(async () => {
  harmony = await startServer({ prefix: 'harmony-rt-' });

  ownerToken = (await api('/api/accounts/register', {
    method: 'POST', body: { nickname: 'boss', password: 'hunter22', ownerKey: harmony.ownerKey },
  })).body.token;
  memberToken = (await api('/api/accounts/register', {
    method: 'POST', body: { nickname: 'member', password: 'hunter22' },
  })).body.token;

  const channels = (await api('/api/channels', { token: ownerToken })).body.channels;
  voiceChannelId = channels.find((c) => c.kind === 'voice').id;

  lockedChannelId = (await api('/api/channels', {
    method: 'POST',
    body: { kind: 'voice', name: 'Locked Room', password: 'letmein' },
    token: ownerToken,
  })).body.channel.id;
});

after(async () => {
  await harmony?.stop();
});

// ---------------------------------------------------------------------------

describe('the socket handshake', () => {
  it('refuses a bad token and closes', async () => {
    const c = connect('not-a-real-token');
    await c.ready();
    const reply = await c.request({ type: 'hello', token: 'not-a-real-token' });
    assert.equal(reply.type, 'hello-failed');
    const close = await c.closed;
    assert.equal(close.code, 4401, 'a credential rejection must close, so the client stops retrying');
  });

  it('refuses anything before hello', async () => {
    const c = connect(memberToken);
    await c.ready();
    const reply = await c.request({ type: 'voice:join', channelId: voiceChannelId });
    assert.equal(reply.error, 'no_hello');
    c.ws.close();
  });

  it('answers hello with the user, the channels and the cap', async () => {
    const c = connect(memberToken);
    const hello = await c.hello();
    assert.equal(hello.type, 'hello-ok');
    assert.equal(hello.user.nickname, 'member');
    assert.ok(Array.isArray(hello.channels) && hello.channels.length >= 2);
    assert.equal(hello.voiceCap, VOICE_HARD_CAP);
    assert.equal(hello.user.password_hash, undefined);
    c.ws.close();
  });
});

describe('somebody new registering', () => {
  it('is announced to everybody already connected', async () => {
    // The member list is drawn from the accounts a client already holds;
    // without this push a new account appeared in nobody's list until a
    // restart, even with its owner online.
    const watcher = connect(memberToken);
    await watcher.hello();
    const res = await api('/api/accounts/register', {
      method: 'POST', body: { nickname: 'newcomer', password: 'hunter22' },
    });
    assert.equal(res.status, 201);
    const push = await watcher.next((m) => m.type === 'user:updated' && m.user?.nickname === 'newcomer');
    assert.equal(push.user.id, res.body.user.id);
    // The public view only: nothing about the password or the session.
    assert.equal(push.user.passwordHash, undefined);
    assert.equal(push.token, undefined);
    watcher.ws.close();
  });
});

describe('voice presence', () => {
  it('joins, gets a slot, and publishes a roster to everyone', async () => {
    const watcher = connect(ownerToken);
    await watcher.hello();

    const joiner = connect(memberToken);
    await joiner.hello();
    const joined = await joiner.request({ type: 'voice:join', channelId: voiceChannelId });

    assert.equal(joined.type, 'voice:joined');
    assert.ok(joined.mid >= 1);
    assert.ok(joined.token, 'a media token must come back with the join');
    assert.match(joined.publish.voice, /\/vc-[0-9a-z]+-[0-9a-z]+-v\/whip\?token=/);

    const roster = await watcher.next(
      (m) => m.type === 'voice:roster' && m.channelId === voiceChannelId && m.roster.length === 1,
    );
    assert.equal(roster.roster[0].nickname, 'member');
    assert.equal(roster.roster[0].forceMuted, false);

    joiner.ws.close();
    watcher.ws.close();
  });

  it('takes the mute in the join, so the first roster already shows it', async () => {
    const watcher = connect(ownerToken);
    await watcher.hello();

    const joiner = connect(memberToken);
    await joiner.hello();
    await joiner.request({ type: 'voice:join', channelId: voiceChannelId, muted: true, deafened: false });

    const roster = await watcher.next(
      (m) => m.type === 'voice:roster' && m.channelId === voiceChannelId && m.roster.length === 1,
    );
    assert.equal(roster.roster[0].muted, true);
    assert.equal(roster.roster[0].deafened, false);

    joiner.ws.close();
    watcher.ws.close();
  });

  it('removes presence when the socket drops, with nothing to reconcile', async () => {
    const watcher = connect(ownerToken);
    await watcher.hello();

    const joiner = connect(memberToken);
    await joiner.hello();
    await joiner.request({ type: 'voice:join', channelId: voiceChannelId });
    await watcher.next((m) => m.type === 'voice:roster' && m.roster.length === 1);

    joiner.ws.close();
    const empty = await watcher.next(
      (m) => m.type === 'voice:roster' && m.channelId === voiceChannelId && m.roster.length === 0,
    );
    assert.equal(empty.roster.length, 0);
    watcher.ws.close();
  });

  it('gives a reconnecting member the same slot back', async () => {
    const first = connect(memberToken);
    await first.hello();
    const a = await first.request({ type: 'voice:join', channelId: voiceChannelId });
    first.ws.close();
    await first.closed;

    const second = connect(memberToken);
    await second.hello();
    const b = await second.request({ type: 'voice:join', channelId: voiceChannelId });
    assert.equal(b.mid, a.mid,
      'the same slot means subscribers see the path come back, not a new one');
    second.ws.close();
  });
});

describe('channel passwords', () => {
  it('refuses a locked channel without the password', async () => {
    const c = connect(memberToken);
    await c.hello();
    const res = await c.request({ type: 'voice:join', channelId: lockedChannelId });
    assert.equal(res.type, 'voice:error');
    assert.equal(res.error, 'password_required');
    c.ws.close();
  });

  it('refuses a wrong password', async () => {
    const c = connect(memberToken);
    await c.hello();
    const res = await c.request({
      type: 'voice:join', channelId: lockedChannelId, password: 'guess',
    });
    assert.equal(res.error, 'bad_password');
    c.ws.close();
  });

  it('admits with the right one, and remembers it afterwards', async () => {
    const c = connect(memberToken);
    await c.hello();
    const ok = await c.request({
      type: 'voice:join', channelId: lockedChannelId, password: 'letmein',
    });
    assert.equal(ok.type, 'voice:joined');
    c.ws.close();
    await c.closed;

    const again = connect(memberToken);
    await again.hello();
    const second = await again.request({ type: 'voice:join', channelId: lockedChannelId });
    assert.equal(second.type, 'voice:joined', 'the grant means it is asked once, not every join');
    again.ws.close();
  });
});

describe('admin force-mute actually stops the publish', () => {
  it('is refused to non-admins', async () => {
    const c = connect(memberToken);
    await c.hello();
    const res = await c.request({
      type: 'admin:force-mute', channelId: voiceChannelId, mid: 1, muted: true,
    });
    assert.equal(res.error, 'forbidden');
    c.ws.close();
  });

  it('flips the auth hook from 204 to 401 for that slot', async () => {
    const victim = connect(memberToken);
    await victim.hello();
    const joined = await victim.request({ type: 'voice:join', channelId: voiceChannelId });

    const path = channelPath(voiceChannelId, joined.mid, 'voice');
    const query = `token=${encodeURIComponent(joined.token)}`;

    const before = await api('/mediamtx/auth', {
      method: 'POST', body: { action: 'publish', path, query },
    });
    assert.equal(before.status, 204, 'the member can publish to their own slot');

    const admin = connect(ownerToken);
    await admin.hello();
    const muted = await admin.request({
      type: 'admin:force-mute', channelId: voiceChannelId, mid: joined.mid, muted: true,
    });
    assert.equal(muted.type, 'voice:ok');

    // THIS is the enforcement. The spike showed kicking the live session alone
    // does nothing lasting -- the path is immediately re-publishable -- so if
    // this stays 204 a force-muted user simply reconnects and is audible again.
    const after = await api('/mediamtx/auth', {
      method: 'POST', body: { action: 'publish', path, query },
    });
    assert.equal(after.status, 401, 'force-mute must refuse the republish');

    // Reading is unaffected: being muted is not being deafened.
    const read = await api('/mediamtx/auth', {
      method: 'POST', body: { action: 'read', path, query },
    });
    assert.equal(read.status, 204);

    const unmuted = await admin.request({
      type: 'admin:force-mute', channelId: voiceChannelId, mid: joined.mid, muted: false,
    });
    assert.equal(unmuted.type, 'voice:ok');
    const restored = await api('/mediamtx/auth', {
      method: 'POST', body: { action: 'publish', path, query },
    });
    assert.equal(restored.status, 204);

    victim.ws.close();
    admin.ws.close();
  });

  it('tells the muted client before the kick, because WebRTC will not', async () => {
    const victim = connect(memberToken);
    await victim.hello();
    const joined = await victim.request({ type: 'voice:join', channelId: voiceChannelId });

    const admin = connect(ownerToken);
    await admin.hello();
    await admin.request({
      type: 'admin:force-mute', channelId: voiceChannelId, mid: joined.mid, muted: true,
    });

    // The measured gap is about nine seconds of the victim's peer connection
    // still reporting `connected`, so this push is the only timely signal.
    const roster = await victim.next(
      (m) => m.type === 'voice:roster'
        && m.channelId === voiceChannelId
        && m.roster.some((r) => r.mid === joined.mid && r.forceMuted),
    );
    assert.ok(roster, 'the victim must learn of the mute from the roster');

    await admin.request({
      type: 'admin:force-mute', channelId: voiceChannelId, mid: joined.mid, muted: false,
    });
    victim.ws.close();
    admin.ws.close();
  });
});

describe('a socket is only as good as the session and the role behind it', () => {
  const register = async (nickname) => (await api('/api/accounts/register', {
    method: 'POST', body: { nickname, password: 'hunter22' },
  })).body;
  const login = async (nickname, password = 'hunter22') => (await api('/api/accounts/login', {
    method: 'POST', body: { nickname, password },
  })).body.token;

  it('stops honouring admin powers once the admin is demoted', async () => {
    const deputy = await register('deputy');
    await api(`/api/accounts/${deputy.user.id}/role`, {
      method: 'POST', body: { role: 'admin' }, token: ownerToken,
    });
    const admin = connect(deputy.token);
    await admin.hello();
    const victim = connect(memberToken);
    const victimId = (await victim.hello()).user.id;
    const joined = await victim.request({ type: 'voice:join', channelId: voiceChannelId });

    const allowed = await admin.request({
      type: 'admin:force-mute', channelId: voiceChannelId, mid: joined.mid, muted: false,
    });
    assert.equal(allowed.type, 'voice:ok', 'an admin may, to begin with');

    const demoted = await api(`/api/accounts/${deputy.user.id}/role`, {
      method: 'POST', body: { role: 'member' }, token: ownerToken,
    });
    assert.equal(demoted.status, 200);
    // Same socket, same hello: the role it was opened with is not the role now.
    const mute = await admin.request({
      type: 'admin:force-mute', channelId: voiceChannelId, mid: joined.mid, muted: true,
    });
    assert.equal(mute.error, 'forbidden');
    const move = await admin.request({ type: 'admin:move', userId: victimId, toChannelId: null });
    assert.equal(move.error, 'forbidden');

    await victim.request({ type: 'voice:leave', channelId: voiceChannelId });
    victim.ws.close();
    admin.ws.close();
  });

  it('hangs up the sockets of a session that signs out, and only those', { timeout: 10_000 }, async () => {
    const leaver = await register('leaver');
    const other = await login('leaver');
    const a = connect(leaver.token);
    const b = connect(other);
    await a.hello();
    await b.hello();

    const out = await api('/api/accounts/logout', { method: 'POST', token: leaver.token });
    assert.equal(out.status, 200);
    const close = await a.closed;
    assert.equal(close.code, 4401, 'what a refused hello closes with: signed out, do not retry');
    assert.equal((await b.request({ type: 'ping' })).type, 'pong', 'another device of theirs carries on');
    b.ws.close();
  });

  it('hangs up every other session on a password change, a stolen one included', { timeout: 10_000 }, async () => {
    const changer = await register('changer');
    const stolen = await login('changer');
    const mine = connect(changer.token);
    const theirs = connect(stolen);
    await mine.hello();
    await theirs.hello();

    const changed = await api('/api/accounts/password', {
      method: 'POST', body: { current: 'hunter22', password: 'hunter33' }, token: changer.token,
    });
    assert.equal(changed.status, 200);
    assert.equal((await theirs.closed).code, 4401);
    assert.equal((await mine.request({ type: 'ping' })).type, 'pong',
      'the socket of the session that changed it carries on, under the new token');

    const fresh = connect(changed.body.token);
    assert.equal((await fresh.hello()).type, 'hello-ok');
    const old = connect(changer.token);
    assert.equal((await old.hello()).type, 'hello-failed');

    // Signing out with the new token ends the socket that carried on, too.
    await api('/api/accounts/logout', { method: 'POST', token: changed.body.token });
    assert.equal((await mine.closed).code, 4401);
    assert.equal((await fresh.closed).code, 4401);
  });
});

describe('muting', () => {
  it('lets somebody toggle freely, and a script only so fast', async () => {
    const toggler = (await api('/api/accounts/register', {
      method: 'POST', body: { nickname: 'toggler', password: 'hunter22' },
    })).body;
    const c = connect(toggler.token);
    await c.hello();
    await c.request({ type: 'voice:join', channelId: voiceChannelId });

    const rosters = () => c.inbox.filter((m) => m.type === 'voice:roster' && m.channelId === voiceChannelId);
    const before = rosters().length;
    const replies = await Promise.all(Array.from({ length: 40 }, (_, i) => c.request({
      type: 'voice:mute', channelId: voiceChannelId, muted: i % 2 === 0,
    })));
    assert.ok(replies.every((r) => r.type === 'voice:ok'), 'every toggle is kept');
    // The last toggle (unmuted) reaches the room a moment later, in one roster
    // for all the toggles the limit held back.
    await new Promise((done) => { setTimeout(done, 1500); });
    const sent = rosters().slice(before);
    assert.ok(sent.length >= 20 && sent.length < 40, `a burst of rosters goes out, not forty: got ${sent.length}`);
    assert.equal(sent.at(-1).roster.find((m) => m.nickname === 'toggler').muted, false);

    await c.request({ type: 'voice:leave', channelId: voiceChannelId });
    c.ws.close();
  });
});

describe('the voice cap', () => {
  // Sixteen real sockets would be a slow test for a rule that lives entirely
  // in one data structure, so this one is a unit test on purpose.
  it('refuses the seventeenth member', () => {
    const rooms = new VoiceRooms();
    for (let i = 1; i <= VOICE_HARD_CAP; i += 1) {
      const res = rooms.join(1, { id: i, nickname: `u${i}` });
      assert.equal(res.ok, true, `member ${i} should fit`);
    }
    const overflow = rooms.join(1, { id: 999, nickname: 'late' });
    assert.equal(overflow.ok, false);
    assert.equal(overflow.error, 'channel_full');
  });

  it('reuses a freed slot rather than counting upwards forever', () => {
    const rooms = new VoiceRooms();
    rooms.join(1, { id: 1, nickname: 'a' });
    const second = rooms.join(1, { id: 2, nickname: 'b' });
    rooms.join(1, { id: 3, nickname: 'c' });

    rooms.leave(1, 2);
    const replacement = rooms.join(1, { id: 4, nickname: 'd' });
    assert.equal(replacement.mid, second.mid,
      'slots stay small so paths stay short');
  });
});
