// Agents: programs (an AI, a script) the owner lets act on this server.
//
// An agent has a token instead of a password, and a list of what the token is
// for. It is not a session: nothing here ever answers `resolveSession`, so a
// socket refuses it, and over HTTP it reaches what AGENT_ROUTES names and
// nothing else. That table is the whole of what an agent can do. A route
// added tomorrow is closed to agents until somebody writes it down there.
//
// Behind each one is a row in `users`, because a message has to have an
// author. That account has no password that could ever match, no role worth
// having, and is marked `is_agent` so that nobody gives it either.

import { createHash, randomBytes } from 'node:crypto';

import { normalizeNickname } from './accounts.js';
import { transaction } from './db.js';

/** What a token can be for. Also the wording of the protocol: a client shows its own text for each. */
export const SCOPE = Object.freeze({
  sounds: 'sounds',
  read: 'messages:read',
  write: 'messages:write',
});
const SCOPES = Object.freeze(Object.values(SCOPE));

/** So a token is known for one on sight, by this server and by whatever scans for leaked secrets. */
const TOKEN_PREFIX = 'ciranda_agent_';

export const MAX_AGENTS = 20;
/** How many of an agent's latest actions are kept. */
const KEPT_ACTIONS = 200;
/** How many of them the owner's list shows. */
const SHOWN_ACTIONS = 5;
const MAX_ABOUT = 80;
/** How stale last_used_at may get before a request refreshes it: a write per read would wear the Pi's card. */
const USED_TOUCH_MS = 60 * 1000;

const tokenHash = (token) => createHash('sha256').update(String(token)).digest('hex');

export const isAgentToken = (token) => String(token ?? '').startsWith(TOKEN_PREFIX);

/**
 * Everything an agent may ask for: the method and path, the scopes any one of
 * which opens it (none: every agent), and for what changes something, the name
 * it is kept under and a few words on what it was about -- read before the
 * route runs, so that a deleted sound can still be named.
 */
export const AGENT_ROUTES = Object.freeze([
  { method: 'GET', path: /^\/api\/agent$/, scopes: [] },

  { method: 'GET', path: /^\/api\/soundpad$/, scopes: [SCOPE.sounds] },
  {
    method: 'POST', path: /^\/api\/soundpad$/, scopes: [SCOPE.sounds],
    action: 'sound.add', about: (_id, body) => body?.name,
  },
  {
    method: 'POST', path: /^\/api\/soundpad\/(\d+)\/rename$/, scopes: [SCOPE.sounds],
    action: 'sound.rename', about: (id, body, { soundpad }) => `${soundpad.get(id)?.name} → ${body?.name}`,
  },
  {
    method: 'POST', path: /^\/api\/soundpad\/(\d+)\/delete$/, scopes: [SCOPE.sounds],
    action: 'sound.delete', about: (id, _body, { soundpad }) => soundpad.get(id)?.name,
  },

  // A sound's audio, or a message's attachment. What is made of it is what gets kept.
  { method: 'POST', path: /^\/api\/uploads$/, scopes: [SCOPE.sounds, SCOPE.write] },

  { method: 'GET', path: /^\/api\/channels$/, scopes: [SCOPE.read, SCOPE.write] },
  { method: 'GET', path: /^\/api\/channels\/(\d+)\/messages$/, scopes: [SCOPE.read] },
  { method: 'GET', path: /^\/api\/channels\/(\d+)\/search$/, scopes: [SCOPE.read] },
  {
    method: 'POST', path: /^\/api\/channels\/(\d+)\/messages$/, scopes: [SCOPE.write],
    action: 'message.send', about: (id, _body, { channels }) => channels.get(id)?.name,
  },
]);

export class Agents {
  #db;
  #accounts;
  #q;

  /**
   * @param {import('node:sqlite').DatabaseSync} db
   * @param {import('./accounts.js').Accounts} accounts
   */
  constructor(db, accounts) {
    this.#db = db;
    this.#accounts = accounts;
    const columns = 'a.user_id, a.scopes, a.created_at, a.last_used_at, u.nickname, u.display_name, c.nickname AS creator';
    const from = 'FROM agents a JOIN users u ON u.id = a.user_id LEFT JOIN users c ON c.id = a.created_by';
    this.#q = {
      list: db.prepare(`SELECT ${columns} ${from} WHERE u.banned_at IS NULL ORDER BY a.user_id`),
      byId: db.prepare(`SELECT ${columns} ${from} WHERE a.user_id = ?`),
      byToken: db.prepare(`SELECT ${columns} ${from} WHERE a.token_hash = ? AND u.banned_at IS NULL`),
      count: db.prepare('SELECT COUNT(*) AS n FROM agents'),
      // '!' is no hash verifyPassword knows, so no password is ever this account's.
      insertUser: db.prepare(
        "INSERT INTO users (nickname, display_name, password_hash, role, created_at, is_agent) VALUES (?, ?, '!', 'member', ?, 1)",
      ),
      insert: db.prepare(
        'INSERT INTO agents (user_id, token_hash, scopes, created_by, created_at) VALUES (?, ?, ?, ?, ?)',
      ),
      touch: db.prepare('UPDATE agents SET last_used_at = ? WHERE user_id = ?'),
      remove: db.prepare('DELETE FROM agents WHERE user_id = ?'),
      hasMessages: db.prepare('SELECT 1 FROM messages WHERE user_id = ? LIMIT 1'),
      note: db.prepare('INSERT INTO agent_actions (user_id, action, about, at) VALUES (?, ?, ?, ?)'),
      trim: db.prepare(`
        DELETE FROM agent_actions WHERE user_id = :id AND id NOT IN (
          SELECT id FROM agent_actions WHERE user_id = :id ORDER BY id DESC LIMIT ${KEPT_ACTIONS}
        )
      `),
      actions: db.prepare(
        `SELECT action, about, at FROM agent_actions WHERE user_id = ? ORDER BY id DESC LIMIT ${SHOWN_ACTIONS}`,
      ),
    };
  }

  list() {
    return this.#q.list.all().map((row) => ({ ...row, actions: this.#q.actions.all(row.user_id) }));
  }

  /**
   * A new agent and its token, which is returned here once and never stored.
   *
   * @param {{name: string, scopes: string[], createdBy: number}} what
   */
  create({ name, scopes, createdBy }) {
    const shown = String(name ?? '').trim();
    if (!shown) return { ok: false, error: 'invalid_name' };
    if ([...shown].length > 32) return { ok: false, error: 'too_long' };
    if (/\p{C}/u.test(shown)) return { ok: false, error: 'bad_characters' };
    const wanted = SCOPES.filter((scope) => Array.isArray(scopes) && scopes.includes(scope));
    if (!wanted.length || wanted.length !== new Set(scopes).size) return { ok: false, error: 'bad_scopes' };
    if (this.#q.count.get().n >= MAX_AGENTS) return { ok: false, error: 'too_many_agents' };

    const token = TOKEN_PREFIX + randomBytes(32).toString('base64url');
    const now = Date.now();
    const id = transaction(this.#db, () => {
      const userId = Number(this.#q.insertUser.run(this.#freeNickname(shown), shown, now).lastInsertRowid);
      this.#q.insert.run(userId, tokenHash(token), wanted.join(' '), createdBy, now);
      return userId;
    });
    return { ok: true, token, agent: this.#q.byId.get(id), user: this.#accounts.byId(id) };
  }

  /** "Claude do João" as a nickname nobody has: claudedojoao, or claudedojoao2. */
  #freeNickname(name) {
    const plain = name.normalize('NFKD').toLowerCase().replace(/[^a-z0-9]/g, '');
    const base = plain.length >= 2 ? plain : 'agent';
    for (let n = 1; ; n += 1) {
      const suffix = n === 1 ? '' : String(n);
      const nickname = normalizeNickname(base.slice(0, 20 - suffix.length) + suffix);
      if (nickname && !this.#accounts.find(nickname)) return nickname;
    }
  }

  /** Whose token it is, or null: unknown, revoked, or an account the host banned. */
  resolve(token) {
    if (!isAgentToken(token)) return null;
    const row = this.#q.byToken.get(tokenHash(token));
    if (!row) return null;
    const now = Date.now();
    if (now - (row.last_used_at ?? 0) > USED_TOUCH_MS) this.#q.touch.run(now, row.user_id);
    return row;
  }

  /**
   * The token stops working now. What the agent wrote stays, under its name,
   * as a banned person's does; one that never wrote anything goes entirely.
   */
  revoke(id) {
    const agent = this.#q.byId.get(id);
    if (!agent) return { ok: false, error: 'no_such_agent' };
    if (this.#q.hasMessages.get(id)) {
      this.#q.remove.run(id);
      this.#accounts.ban(id);
    } else {
      this.#accounts.remove(id);
    }
    return { ok: true, agent };
  }

  note(id, action, about) {
    transaction(this.#db, () => {
      this.#q.note.run(id, action, about, Date.now());
      this.#q.trim.run({ id });
    });
  }
}

/** The words kept about an action: one short line, whatever the request said. */
export const aboutLine = (raw) => String(raw ?? '').replace(/[\p{C}\s]+/gu, ' ').trim().slice(0, MAX_ABOUT).toWellFormed();

const scopesOf = (agent) => agent.scopes.split(' ');

export const agentMay = (agent, route) => (
  !route.scopes.length || route.scopes.some((scope) => scopesOf(agent).includes(scope))
);

export const publicAgent = (a) => ({
  id: a.user_id,
  nickname: a.nickname,
  name: a.display_name,
  scopes: scopesOf(a),
  createdBy: a.creator ?? null,
  createdAt: a.created_at,
  lastUsedAt: a.last_used_at ?? null,
  actions: a.actions ?? [],
});
