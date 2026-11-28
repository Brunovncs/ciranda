// Ink: someone watching a screen share draws on it. The strokes are passed on
// to the rest of the room as they are drawn and kept nowhere.
//
//   node --test server/test/ink.test.js

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';

import { startServer } from './helpers/harness.js';

let harmony;
let ownerToken;
let memberToken;
let thirdToken;
let voiceChannelId;

const api = (path, options) => harmony.api(path, options);
const connect = (token) => harmony.connect(token);

before(async () => {
  harmony = await startServer({ prefix: 'harmony-ink-' });
  const register = async (nickname, extra = {}) => (await api('/api/accounts/register', {
    method: 'POST', body: { nickname, password: 'hunter22', ...extra },
  })).body.token;
  ownerToken = await register('boss', { ownerKey: harmony.ownerKey });
  memberToken = await register('member');
  thirdToken = await register('third');
  voiceChannelId = (await api('/api/channels', { token: ownerToken }))
    .body.channels.find((c) => c.kind === 'voice').id;
});

after(async () => {
  await harmony?.stop();
});

// ---------------------------------------------------------------------------

/** The owner shares their screen; the member and the third person watch. */
async function room() {
  const sharer = connect(ownerToken);
  const viewer = connect(memberToken);
  const other = connect(thirdToken);
  await sharer.hello(); await viewer.hello(); await other.hello();
  const joined = await sharer.request({ type: 'voice:join', channelId: voiceChannelId });
  await viewer.request({ type: 'voice:join', channelId: voiceChannelId });
  await other.request({ type: 'voice:join', channelId: voiceChannelId });
  await sharer.request({ type: 'voice:publishing', channelId: voiceChannelId, kind: 's', on: true });
  const close = async () => {
    for (const c of [sharer, viewer, other]) {
      await c.request({ type: 'voice:leave', channelId: voiceChannelId });
      c.ws.close();
    }
  };
  return { sharer, viewer, other, mid: joined.mid, close };
}

const stroke = (mid, extra = {}) => ({
  type: 'ink', channelId: voiceChannelId, mid, id: 1, color: '#ff4d6d', points: [100, 200, 300, 400], ...extra,
});

describe('ink on a screen share', () => {
  it('reaches the sharer and the other viewers, not the one drawing', async () => {
    const r = await room();
    const toSharer = r.sharer.next((m) => m.type === 'ink');
    const toOther = r.other.next((m) => m.type === 'ink');
    const ok = await r.viewer.request(stroke(r.mid, { end: true }));
    assert.equal(ok.type, 'voice:ok');
    for (const event of [await toSharer, await toOther]) {
      assert.equal(event.mid, r.mid);
      assert.equal(event.channelId, voiceChannelId);
      assert.deepEqual(event.points, [100, 200, 300, 400]);
      assert.equal(event.color, '#ff4d6d');
      assert.equal(event.end, true);
      assert.equal(event.clear, false);
      assert.equal(typeof event.by, 'number');
    }
    await assert.rejects(r.viewer.next((m) => m.type === 'ink', { timeoutMs: 300 }));
    await r.close();
  });

  it('is refused on someone who is not sharing', async () => {
    const r = await room();
    const viewerMid = (await r.viewer.request({ type: 'voice:join', channelId: voiceChannelId })).mid;
    const res = await r.other.request(stroke(viewerMid ?? r.mid + 1));
    assert.equal(res.error, 'not_sharing');
    await r.close();
  });

  it('is refused from somebody not in the channel', async () => {
    const r = await room();
    await r.other.request({ type: 'voice:leave', channelId: voiceChannelId });
    const res = await r.other.request(stroke(r.mid));
    assert.equal(res.error, 'not_in_channel');
    await r.close();
  });

  it('refuses points off the picture, an odd count, or a colour that is not one', async () => {
    const r = await room();
    for (const bad of [{ points: [0, 10_001] }, { points: [1, 2, 3] }, { points: [1.5, 2] }, { color: 'red' }, { id: -1 }]) {
      const res = await r.viewer.request(stroke(r.mid, bad));
      assert.equal(res.error, 'bad_ink', JSON.stringify(bad));
    }
    await r.close();
  });

  it('is advertised in health', async () => {
    const res = await api('/api/health');
    assert.ok(res.body.features.includes('ink'));
  });
});
