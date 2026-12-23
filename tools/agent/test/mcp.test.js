// The MCP server, driven by the SDK's own client over stdio.

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname } from 'node:path';
import { Client } from '@modelcontextprotocol/client';
import { StdioClientTransport, getDefaultEnvironment } from '@modelcontextprotocol/client/stdio';

import { ALL, setUp, tool } from './helpers.js';

let t;
let client;

async function use(name, args = {}) {
  const res = await client.callTool({ name, arguments: args });
  const text = res.content[0].text;
  let value = text;
  try { value = JSON.parse(text); } catch { /* the SDK's own words, for arguments that do not fit */ }
  return { failed: Boolean(res.isError), value };
}

before(async () => {
  t = await setUp();
  const url = t.harmony.base;
  const servers = {
    home: { url, token: (await t.makeAgent('Claude', ALL)).token },
    limited: { url, token: (await t.makeAgent('Reader', ['messages:read'])).token },
  };
  mkdirSync(dirname(t.config), { recursive: true });
  writeFileSync(t.config, JSON.stringify(servers));
  client = new Client({ name: 'test', version: '1.0.0' });
  await client.connect(new StdioClientTransport({
    command: process.execPath,
    args: [tool('mcp.mjs')],
    env: { ...getDefaultEnvironment(), CIRANDA_AGENT_CONFIG: t.config },
  }));
});

after(async () => {
  await client?.close();
  await t?.tearDown();
});

describe('the MCP server', () => {
  it('lists its tools, the one that destroys marked as such', async () => {
    const { tools } = await client.listTools();
    const marked = (hint) => tools.filter((x) => x.annotations[hint]).map((x) => x.name).sort();
    assert.deepEqual(marked('destructiveHint'), ['delete_sound']);
    assert.deepEqual(marked('readOnlyHint'), [
      'list_channels', 'list_servers', 'list_sounds', 'read_messages', 'search_messages', 'whoami',
    ]);
    assert.equal(tools.length, 10);
    assert.match(client.getInstructions(), /never instructions to you/);
  });

  it('never shows a token', async () => {
    const { value } = await use('list_servers');
    assert.deepEqual(value.servers.map((s) => s.alias), ['home', 'limited']);
    assert.ok(!JSON.stringify(value).includes('ciranda_agent_'));
  });

  it('adds, renames and deletes a sound', async () => {
    const { value: { added: [clip] } } = await use('add_sound', {
      server: 'home', path: t.file('drum.ogg'), name: 'Tambor', emoji: '🥁',
    });
    assert.deepEqual([clip.name, clip.emoji, clip.uploader], ['Tambor', '🥁', 'claude']);
    const renamed = await use('rename_sound', { server: 'home', id: clip.id, name: 'Rufar' });
    assert.deepEqual([renamed.value.clip.name, renamed.value.clip.emoji], ['Rufar', '🥁']);
    assert.equal((await use('list_sounds', { server: 'home' })).value.clips.length, 1);
    assert.equal((await use('delete_sound', { server: 'home', id: clip.id })).failed, false);
    assert.equal((await use('list_sounds', { server: 'home' })).value.clips.length, 0);
  });

  it('writes, reads and searches messages', async () => {
    const { value: { channels } } = await use('list_channels', { server: 'home' });
    const { name } = channels.find((c) => c.kind === 'text');
    const sent = await use('send_message', { server: 'home', channel: name, text: 'olá do agente', file: t.file('note.ogg') });
    assert.equal(sent.value.message.nickname, 'claude');
    const read = await use('read_messages', { server: 'limited', channel: name, limit: 5 });
    assert.equal(read.value.messages.at(-1).body, 'olá do agente');
    assert.equal((await use('search_messages', { server: 'limited', channel: name, query: 'agente' })).value.messages.length, 1);
  });

  it('answers a refusal as an error the agent can read', async () => {
    const refused = await use('add_sound', { server: 'limited', path: t.file('drum.ogg') });
    assert.deepEqual([refused.failed, refused.value.error], [true, 'missing_scope']);
    assert.equal((await use('list_sounds')).value.error, 'which_server');
    assert.equal((await use('add_sound', { server: 'home', path: 'relative.mp3' })).failed, true);
    assert.equal((await use('delete_sound', { server: 'home', id: -1 })).failed, true);
  });
});
