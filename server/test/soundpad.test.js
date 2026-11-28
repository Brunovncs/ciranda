// The soundpad: admin-only uploads, and a play event that reaches everyone in
// the channel rather than being mixed into anyone's microphone.
//
//   node --test server/test/soundpad.test.js

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';

import { startServer } from './helpers/harness.js';

let harmony;
let ownerToken;
let memberToken;
let voiceChannelId;
let clipId;
let audioHash;

/** A few bytes that are allowed by content type; contents do not matter here. */
const OGG = Buffer.from('OggS\u0000\u0002fake audio payload for the test', 'binary');

const api = (path, options) => harmony.api(path, options);
const connect = (token) => harmony.connect(token);

before(async () => {
  harmony = await startServer({ prefix: 'harmony-sp-' });

  ownerToken = (await api('/api/accounts/register', {
    method: 'POST', body: { nickname: 'boss', password: 'hunter22', ownerKey: harmony.ownerKey },
  })).body.token;
  memberToken = (await api('/api/accounts/register', {
    method: 'POST', body: { nickname: 'member', password: 'hunter22' },
  })).body.token;

  voiceChannelId = (await api('/api/channels', { token: ownerToken }))
    .body.channels.find((c) => c.kind === 'voice').id;

  audioHash = (await api('/api/uploads', {
    method: 'POST', raw: OGG, contentType: 'audio/ogg', token: ownerToken,
  })).body.hash;
});

after(async () => {
  await harmony?.stop();
});

// ---------------------------------------------------------------------------

describe('soundpad clips', () => {
  it('does not let a member add one', async () => {
    const res = await api('/api/soundpad', {
      method: 'POST', body: { name: 'airhorn', hash: audioHash }, token: memberToken,
    });
    assert.equal(res.status, 403);
  });

  it('lets an admin add one', async () => {
    const res = await api('/api/soundpad', {
      method: 'POST', body: { name: 'airhorn', hash: audioHash }, token: ownerToken,
    });
    assert.equal(res.status, 201);
    assert.equal(res.body.clip.name, 'airhorn');
    assert.equal(res.body.clip.hash, audioHash);
    clipId = res.body.clip.id;
  });

  it('refuses a clip that is not audio', async () => {
    const png = Buffer.from(
      'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==',
      'base64',
    );
    const hash = (await api('/api/uploads', {
      method: 'POST', raw: png, contentType: 'image/png', token: ownerToken,
    })).body.hash;

    const res = await api('/api/soundpad', {
      method: 'POST', body: { name: 'not audio', hash }, token: ownerToken,
    });
    assert.equal(res.status, 400);
    assert.equal(res.body.error, 'not_audio');
  });

  it('refuses a clip whose audio was never uploaded', async () => {
    const res = await api('/api/soundpad', {
      method: 'POST', body: { name: 'ghost', hash: 'a'.repeat(64) }, token: ownerToken,
    });
    assert.equal(res.status, 400);
    assert.equal(res.body.error, 'no_such_upload');
  });

  it('lists clips to any signed-in user', async () => {
    const res = await api('/api/soundpad', { token: memberToken });
    assert.equal(res.status, 200);
    assert.ok(res.body.clips.some((c) => c.id === clipId));
  });

  /*
   * The emoji is a label, not a validated type.
   *
   * There is no cheap correct test for "is this an emoji", every
   * approximation refuses something somebody wanted, and the worst case is
   * a clip labelled with a letter -- which is fine, and is what several of
   * them will be. So: one grapheme, no control characters, or nothing.
   */
  describe('the emoji on a clip', () => {
    it('is kept, and comes back on the clip', async () => {
      const res = await api('/api/soundpad', {
        method: 'POST',
        body: { name: 'horn', emoji: '\u{1F4EF}', hash: audioHash },
        token: ownerToken,
      });
      assert.equal(res.status, 201);
      assert.equal(res.body.clip.emoji, '\u{1F4EF}');
    });

    it('is cut to one character, so one clip cannot take a whole row', async () => {
      const res = await api('/api/soundpad', {
        method: 'POST',
        body: { name: 'many', emoji: '\u{1F4EF}\u{1F4EF}\u{1F4EF}', hash: audioHash },
        token: ownerToken,
      });
      assert.equal(res.status, 201);
      assert.equal(res.body.clip.emoji, '\u{1F4EF}');
    });

    it('is optional, and absent reads as null rather than empty', async () => {
      const res = await api('/api/soundpad', {
        method: 'POST', body: { name: 'bare', hash: audioHash }, token: ownerToken,
      });
      assert.equal(res.status, 201);
      assert.equal(res.body.clip.emoji, null);
    });

    it('refuses control characters, which are invisible', async () => {
      const res = await api('/api/soundpad', {
        method: 'POST',
        // A right-to-left override would reverse the labels either side of
        // it in a grid of buttons.
        body: { name: 'sneaky', emoji: '\u202E', hash: audioHash },
        token: ownerToken,
      });
      assert.equal(res.status, 201);
      assert.equal(res.body.clip.emoji, null);
    });
  });

  describe('renaming a clip', () => {
    it('changes the label and leaves the audio alone', async () => {
      const res = await api(`/api/soundpad/${clipId}/rename`, {
        method: 'POST', body: { name: 'AIR HORN', emoji: '\u{1F6A8}' }, token: ownerToken,
      });
      assert.equal(res.status, 200);
      assert.equal(res.body.clip.name, 'AIR HORN');
      assert.equal(res.body.clip.emoji, '\u{1F6A8}');
      assert.equal(res.body.clip.hash, audioHash, 'the audio must not move');
    });

    it('is refused to non-admins', async () => {
      const res = await api(`/api/soundpad/${clipId}/rename`, {
        method: 'POST', body: { name: 'mine now' }, token: memberToken,
      });
      assert.equal(res.status, 403);
    });

    it('refuses an empty name', async () => {
      const res = await api(`/api/soundpad/${clipId}/rename`, {
        method: 'POST', body: { name: '   ' }, token: ownerToken,
      });
      assert.equal(res.status, 400);
      assert.equal(res.body.error, 'invalid_name');
    });
  });
});

describe('playing a clip', () => {
  it('reaches everyone in the channel, not just the clicker', async () => {
    const a = connect(ownerToken);
    const b = connect(memberToken);
    await a.hello();
    await b.hello();
    await a.request({ type: 'voice:join', channelId: voiceChannelId });
    await b.request({ type: 'voice:join', channelId: voiceChannelId });

    const heardByB = b.next((m) => m.type === 'soundpad:play');
    const ok = await a.request({
      type: 'soundpad:play', channelId: voiceChannelId, clipId,
    });
    assert.equal(ok.type, 'voice:ok');

    const event = await heardByB;
    assert.equal(event.clipId, clipId);
    assert.equal(event.hash, audioHash,
      'the hash is what lets each client play its own cached copy');
    assert.equal(event.by, 'boss');

    // Leave rather than only close. Closing is leaving too, but the server
    // learns of it when the close reaches it, and the next test connects as
    // the same member at once -- so under load it could find them still here.
    await a.request({ type: 'voice:leave', channelId: voiceChannelId });
    await b.request({ type: 'voice:leave', channelId: voiceChannelId });
    a.ws.close();
    b.ws.close();
  });

  it('refuses from somebody not in the channel', async () => {
    const c = connect(memberToken);
    await c.hello();
    const res = await c.request({
      type: 'soundpad:play', channelId: voiceChannelId, clipId,
    });
    assert.equal(res.error, 'not_in_channel');
    c.ws.close();
  });

  it('refuses a clip that does not exist', async () => {
    const c = connect(ownerToken);
    await c.hello();
    await c.request({ type: 'voice:join', channelId: voiceChannelId });
    const res = await c.request({
      type: 'soundpad:play', channelId: voiceChannelId, clipId: 99999,
    });
    assert.equal(res.error, 'no_such_clip');
    c.ws.close();
  });
});

describe('moving a user between channels', () => {
  it('is refused to non-admins', async () => {
    const c = connect(memberToken);
    await c.hello();
    const res = await c.request({ type: 'admin:move', userId: 1, toChannelId: voiceChannelId });
    assert.equal(res.error, 'forbidden');
    c.ws.close();
  });

  it('tells the moved user where to go', async () => {
    const admin = connect(ownerToken);
    const target = connect(memberToken);
    await admin.hello();
    const hello = await target.hello();
    await target.request({ type: 'voice:join', channelId: voiceChannelId });

    const moved = target.next((m) => m.type === 'voice:moved');
    const ok = await admin.request({
      type: 'admin:move', userId: hello.user.id, toChannelId: null,
    });
    assert.equal(ok.type, 'voice:ok');

    const event = await moved;
    assert.equal(event.channelId, null, 'null means disconnected');
    assert.equal(event.by, 'boss');

    admin.ws.close();
    target.ws.close();
  });

  it('checks where to before taking anybody out of where they are', async () => {
    const admin = connect(ownerToken);
    const target = connect(memberToken);
    await admin.hello();
    const hello = await target.hello();
    await target.request({ type: 'voice:join', channelId: voiceChannelId });
    const textChannelId = (await api('/api/channels', { token: ownerToken }))
      .body.channels.find((c) => c.kind === 'text').id;

    for (const toChannelId of [99999, textChannelId]) {
      const res = await admin.request({ type: 'admin:move', userId: hello.user.id, toChannelId });
      assert.equal(res.error, 'no_such_channel');
    }
    const { rosters } = (await api('/api/channels', { token: ownerToken })).body;
    assert.ok(rosters[voiceChannelId]?.some((m) => m.userId === hello.user.id),
      'a refused move leaves them where they were');
    await assert.rejects(target.next((m) => m.type === 'voice:moved', { timeoutMs: 300 }),
      'and tells them nothing, since nothing happened');

    await target.request({ type: 'voice:leave', channelId: voiceChannelId });
    admin.ws.close();
    target.ws.close();
  });
});
