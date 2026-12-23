#!/usr/bin/env node
// Ciranda from a terminal, for scripts and for connecting the MCP server (mcp.mjs) to a server.
//
// Results are JSON on stdout. A failure is `{error, message}` on stderr and exit code 1.

import { createInterface } from 'node:readline';
import { Writable } from 'node:stream';
import { parseArgs } from 'node:util';

import * as ciranda from './client.mjs';

const { Failure } = ciranda;

const HELP = `Usage: node tools/agent/ciranda.mjs <command> [--server <alias>]

Connecting (the owner makes the token in the app: Server settings > Agents)
  connect <alias> <url>     asks for the token
  disconnect <alias>        forgets it here; revoke it in the app
  servers                   the servers connected to
  whoami                    the agent's name and what it may do

Soundboard (sounds)
  sounds
  sound-add <file...> [--name <name>] [--emoji <emoji>]   mp3, ogg, wav or m4a, up to 2 MB
  sound-rename <id> <name> [--emoji <emoji>]              keeps its emoji unless given one
  sound-delete <id>

Channels (messages:read, messages:write)
  channels
  messages <channel> [--limit <n>] [--before <message id>]
  search <channel> <words>
  say <channel> <text> [--file <path>]

<channel> is an id or a name. --server may be left out when connected to only one.`;

function need(ok, usage) {
  if (!ok) throw new Failure('usage', `Usage: ${usage}`);
}

function numberOf(raw, usage) {
  need(/^[1-9]\d*$/.test(raw ?? ''), usage);
  return Number(raw);
}

/** Asked for without echoing, or the first line of a pipe; never an argument, which other programs can see. */
async function askToken() {
  const tty = Boolean(process.stdin.isTTY);
  const silent = new Writable({ write: (_chunk, _encoding, done) => done() });
  const rl = createInterface({ input: process.stdin, output: silent, terminal: tty });
  rl.on('SIGINT', () => process.exit(130));
  try {
    if (tty) process.stderr.write('Agent token: ');
    const { value } = await rl[Symbol.asyncIterator]().next();
    if (tty) process.stderr.write('\n');
    if (!value?.trim()) throw new Failure('no_token', 'No token given. Run this in a terminal of your own.');
    return value;
  } finally {
    rl.close();
  }
}

const COMMANDS = {
  whoami: (server) => ciranda.whoami(server),
  sounds: (server) => ciranda.listSounds(server),
  'sound-add': (server, paths, { name, emoji }) => {
    need(paths.length, 'sound-add <file...> [--name <name>] [--emoji <emoji>]');
    need(!name || paths.length === 1, 'sound-add <file> --name <name> (a name is for one file)');
    return ciranda.addSounds(server, paths.map((path) => ({ path, name, emoji })));
  },
  'sound-rename': (server, [id, name], { emoji }) => {
    const usage = 'sound-rename <id> <name> [--emoji <emoji>]';
    need(name, usage);
    return ciranda.renameSound(server, numberOf(id, usage), name, emoji);
  },
  'sound-delete': (server, [id]) => ciranda.deleteSound(server, numberOf(id, 'sound-delete <id>')),
  channels: (server) => ciranda.listChannels(server),
  messages: (server, [channel], { limit, before }) => {
    const usage = 'messages <channel> [--limit <n>] [--before <message id>]';
    need(channel, usage);
    return ciranda.readMessages(server, channel, {
      limit: limit && numberOf(limit, usage), before: before && numberOf(before, usage),
    });
  },
  search: (server, [channel, ...words]) => {
    need(channel && words.length, 'search <channel> <words>');
    return ciranda.searchMessages(server, channel, words.join(' '));
  },
  say: (server, [channel, text], { file }) => {
    need(channel && (text || file), 'say <channel> <text> [--file <path>]');
    return ciranda.sendMessage(server, channel, { text, file });
  },
};

async function run(argv) {
  const text = { type: 'string' };
  let parsed;
  try {
    parsed = parseArgs({
      args: argv,
      allowPositionals: true,
      options: {
        server: text, name: text, emoji: text, file: text, limit: text, before: text, help: { type: 'boolean', short: 'h' },
      },
    });
  } catch (err) {
    throw new Failure('usage', err.message);
  }
  const { values, positionals: [command, ...args] } = parsed;
  if (values.help || !command) return HELP;
  if (command === 'connect') {
    need(args.length === 2, 'connect <alias> <url>');
    return ciranda.connect(...args, askToken);
  }
  if (command === 'disconnect') {
    need(args.length === 1, 'disconnect <alias>');
    return ciranda.disconnect(args[0]);
  }
  if (command === 'servers') return ciranda.listServers();
  if (!Object.hasOwn(COMMANDS, command)) throw new Failure('usage', `No command "${command}". See --help.`);
  return COMMANDS[command](ciranda.pickServer(values.server), args, values);
}

try {
  const result = await run(process.argv.slice(2));
  console.log(typeof result === 'string' ? result : JSON.stringify(result, null, 2));
} catch (err) {
  console.error(JSON.stringify(ciranda.failureOf(err)));
  process.exitCode = 1;
}
