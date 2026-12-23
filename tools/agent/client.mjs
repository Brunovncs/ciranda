// What an agent can do on a Ciranda server, for the two ways of asking: the command line
// (ciranda.mjs) and the MCP server (mcp.mjs). No dependencies.
//
// Each server is known by an alias and an agent token its owner made in the app, under Server
// settings > Agents. The token decides what is allowed, on the server; nothing here does.

import { createHash } from 'node:crypto';
import { chmodSync, mkdirSync, readFileSync, renameSync, statSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { basename, dirname, extname, join } from 'node:path';

const MAX_CLIP_BYTES = 2 * 1024 * 1024;
/** The most the server takes in one request (server/src/file-store.js). */
const MAX_FILE_BYTES = 25 * 1024 * 1024;
const TIMEOUT_MS = 60_000;
const LOOPBACK = new Set(['localhost', '127.0.0.1', '[::1]']);

const AUDIO = { '.mp3': 'audio/mpeg', '.ogg': 'audio/ogg', '.oga': 'audio/ogg', '.wav': 'audio/wav', '.m4a': 'audio/mp4' };
const TYPES = {
  ...AUDIO,
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.gif': 'image/gif',
  '.webp': 'image/webp',
  '.mp4': 'video/mp4',
  '.webm': 'video/webm',
  '.pdf': 'application/pdf',
  '.txt': 'text/plain',
};

/** Something to tell whoever asked, with a code a program can match on. */
export class Failure extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

/** Any error as `{error, message}`: what both front ends answer a failure with. */
export const failureOf = (err) => ({ error: err instanceof Failure ? err.code : 'unexpected', message: err.message });

// ------------------------------------------------------------------ the servers it knows

const storePath = () => process.env.CIRANDA_AGENT_CONFIG ?? join(homedir(), '.ciranda-agent', 'servers.json');

function loadServers() {
  let text;
  try {
    text = readFileSync(storePath(), 'utf8');
  } catch (err) {
    if (err.code === 'ENOENT') return {};
    throw err;
  }
  try {
    return JSON.parse(text);
  } catch {
    throw new Failure('bad_config', `${storePath()} is not valid JSON.`);
  }
}

/** Written beside and renamed over, so an interrupted write never loses the other servers. */
function saveServers(servers) {
  const path = storePath();
  mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
  const next = `${path}.${process.pid}.tmp`;
  writeFileSync(next, `${JSON.stringify(servers, null, 2)}\n`, { mode: 0o600 });
  chmodSync(next, 0o600);
  renameSync(next, path);
}

export const listServers = () => ({
  servers: Object.entries(loadServers()).map(([alias, { url }]) => ({ alias, url })),
});

/** The server called `alias`, or the only one there is when it is left out. */
export function pickServer(alias) {
  const servers = loadServers();
  const known = Object.keys(servers);
  if (!known.length) {
    throw new Failure('not_connected', 'Not connected to any server. A person has to run `node tools/agent/ciranda.mjs connect` first.');
  }
  if (!alias && known.length > 1) throw new Failure('which_server', `Say which server: ${known.join(', ')}.`);
  const name = alias ?? known[0];
  if (!Object.hasOwn(servers, name)) throw new Failure('no_such_server', `No server "${name}". Known: ${known.join(', ')}.`);
  return { alias: name, ...servers[name] };
}

function serverUrl(raw) {
  let url;
  try {
    url = new URL(raw);
  } catch {
    throw new Failure('bad_url', 'The address has to be whole, like https://example.org:8444.');
  }
  if (url.protocol !== 'https:' && !(url.protocol === 'http:' && LOOPBACK.has(url.hostname))) {
    throw new Failure('insecure_url', 'Only https, or http to this computer: the token goes over it.');
  }
  return url.origin;
}

/** Checks a token with its server and keeps it under `alias`. `askToken` is asked only once the server is known to have agents. */
export async function connect(alias, address, askToken) {
  const url = serverUrl(address);
  const { features } = await call({ url }, '/api/health');
  if (!features?.includes('agents')) {
    throw new Failure('server_too_old', `${url} does not have agents yet. Update the server first.`);
  }
  const server = { url, token: (await askToken()).trim() };
  const me = await call(server, '/api/agent');
  saveServers({ ...loadServers(), [alias]: server });
  return { alias, url, ...me };
}

/** Forgets the token here. It works until the owner revokes it. */
export function disconnect(alias) {
  const servers = loadServers();
  if (!Object.hasOwn(servers, alias)) throw new Failure('no_such_server', `No server "${alias}".`);
  delete servers[alias];
  saveServers(servers);
  return { forgot: alias, note: 'The token still works until it is revoked in the app.' };
}

// ------------------------------------------------------------------ HTTP

async function call(server, path, { json, bytes, type } = {}) {
  let res;
  try {
    res = await fetch(`${server.url}${path}`, {
      method: json || bytes ? 'POST' : 'GET',
      headers: {
        ...(server.token ? { Authorization: `Bearer ${server.token}` } : {}),
        ...(json ? { 'Content-Type': 'application/json' } : {}),
        ...(bytes ? { 'Content-Type': type } : {}),
      },
      body: bytes ?? (json && JSON.stringify(json)),
      // The token goes to the address it was given for, and no further.
      redirect: 'error',
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
  } catch (err) {
    throw new Failure('unreachable', `Could not reach ${server.url}: ${err.cause?.message ?? err.message}`);
  }
  const reply = await res.json().catch(() => null);
  if (!res.ok) throw new Failure(reply?.error ?? `http_${res.status}`, reply?.message ?? `The server answered ${res.status}.`);
  if (!reply) throw new Failure('bad_reply', `${server.url} did not answer as a Ciranda server.`);
  return reply;
}

function readTyped(path, types, limit) {
  const type = types[extname(path).toLowerCase()];
  if (!type) throw new Failure('type_not_allowed', `${path}: use one of ${Object.keys(types).join(' ')}`);
  try {
    if (statSync(path).size > limit) throw new Failure('file_too_large', `${path}: can be up to ${limit / 1024 ** 2} MB.`);
    return { bytes: readFileSync(path), type };
  } catch (err) {
    throw err instanceof Failure ? err : new Failure('unreadable', `${path}: ${err.message}`);
  }
}

// ------------------------------------------------------------------ what can be done

export const whoami = async (server) => ({ alias: server.alias, url: server.url, ...await call(server, '/api/agent') });

export const listSounds = (server) => call(server, '/api/soundpad');

/** @param {{path: string, name?: string, emoji?: string}[]} sounds */
export async function addSounds(server, sounds) {
  // All read before any is sent, so a wrong path does not leave half of them added.
  const files = sounds.map(({ path, name, emoji }) => ({
    ...readTyped(path, AUDIO, MAX_CLIP_BYTES), name: name ?? basename(path, extname(path)), emoji,
  }));
  const { clips } = await listSounds(server);
  const byHash = new Map(clips.map((clip) => [clip.hash, clip]));
  const added = [];
  const alreadyThere = [];
  for (const file of files) {
    // The server names a file by its sha256. One that is already a sound is not added again, so
    // an agent that retries does not fill the board with copies.
    const hash = createHash('sha256').update(file.bytes).digest('hex');
    if (byHash.has(hash)) {
      alreadyThere.push(byHash.get(hash));
      continue;
    }
    await call(server, '/api/uploads', file);
    const { clip } = await call(server, '/api/soundpad', { json: { name: file.name, emoji: file.emoji, hash } });
    byHash.set(hash, clip);
    added.push(clip);
  }
  return { added, alreadyThere };
}

export async function renameSound(server, id, name, emoji) {
  // The route sets both, and takes no emoji to mean none.
  const current = emoji === undefined && (await listSounds(server)).clips.find((clip) => clip.id === id);
  return call(server, `/api/soundpad/${id}/rename`, { json: { name, emoji: emoji ?? (current?.emoji || null) } });
}

export const deleteSound = (server, id) => call(server, `/api/soundpad/${id}/delete`, { json: {} });

export async function listChannels(server) {
  const { channels, groups } = await call(server, '/api/channels');
  return { channels, groups };
}

async function findChannel(server, wanted) {
  const text = (await listChannels(server)).channels.filter((channel) => channel.kind === 'text');
  const name = String(wanted).replace(/^#/, '').toLowerCase();
  const byId = text.find((channel) => String(channel.id) === name);
  const found = byId ? [byId] : text.filter((channel) => channel.name.toLowerCase() === name);
  if (found.length === 1) return { id: found[0].id, name: found[0].name };
  const list = text.map((channel) => `${channel.id} ${channel.name}`).join(', ');
  throw new Failure('no_such_channel', `${found.length ? 'More than one' : 'No'} text channel "${wanted}". There are: ${list}`);
}

/** The newest messages, oldest first; `before` is a message id, for the page before it. */
export async function readMessages(server, wanted, { limit, before } = {}) {
  const channel = await findChannel(server, wanted);
  const { messages } = await call(server, `/api/channels/${channel.id}/messages${before ? `?before=${before}` : ''}`);
  return { channel, messages: limit ? messages.slice(-limit) : messages };
}

export async function searchMessages(server, wanted, query) {
  const channel = await findChannel(server, wanted);
  const { results } = await call(server, `/api/channels/${channel.id}/search?${new URLSearchParams({ q: query })}`);
  return { channel, messages: results };
}

export async function sendMessage(server, wanted, { text, file } = {}) {
  const attachment = file && readTyped(file, TYPES, MAX_FILE_BYTES);
  const channel = await findChannel(server, wanted);
  const upload = attachment && await call(server, '/api/uploads', attachment);
  return call(server, `/api/channels/${channel.id}/messages`, {
    json: { body: text ?? '', ...(upload ? { attachmentHash: upload.hash, attachmentName: basename(file) } : {}) },
  });
}
