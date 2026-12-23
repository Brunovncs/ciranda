// Accounts: registration, login, session tokens and roles.
//
// The shared HARMONY_PASSWORD is unchanged and still the outer door -- accounts
// sit behind it. A stranger cannot reach these endpoints at all, let alone
// enumerate who has an account.
//
// Passwords are hashed with scrypt rather than encrypted with an AES key from
// the environment. That is both simpler and stronger: there is nothing to
// decrypt, no key to lose or rotate, and a stolen database reveals nothing.

import { randomBytes, createHash, timingSafeEqual, scrypt as scryptCb } from 'node:crypto';
import { promisify } from 'node:util';

import { isSystemName, normalizeName } from './rooms.js';
import { transaction } from './db.js';

const scrypt = promisify(scryptCb);

/**
 * scrypt cost.
 *
 * N=16384 is the ceiling under Node's DEFAULT maxmem: scrypt needs 128*N*r
 * bytes = 16 MiB here, and N=32768 would need 32 MiB and fail outright against
 * the 32 MiB default unless maxmem is passed explicitly. Measured at ~20 ms on
 * a desktop, which is roughly 100-150 ms on a Pi 4 -- about right for a login
 * on the weakest host Harmony targets.
 *
 * Stored self-describing (scrypt$N$r$p$salt$hash) so these can be raised later
 * without a migration: an old hash still carries the parameters it was made
 * with.
 */
const SCRYPT = { N: 16384, r: 8, p: 1, keylen: 32 };
/** How stale a session's last_seen may get before a request refreshes it. */
const SESSION_TOUCH_MS = 60 * 60 * 1000;

const NICKNAME_RE = /^[a-z0-9][a-z0-9_-]{1,19}$/;

/** The most nicknames idsByNickname looks up by name; more are matched against the member list. */
const MAX_LOOKUP = 200;

/*
 * How long a display name may be, in CODE POINTS rather than UTF-16 units.
 *
 * `.length` counts an emoji as two and a flag as four, so a limit written
 * against it refuses names that are visibly shorter than the ones it
 * accepts -- which is exactly the kind of rule that looks arbitrary and
 * racist from the outside.
 */
const MAX_DISPLAY_NAME = 32;

/** The roles by name, so a typo in one is a ReferenceError rather than a check that never passes. */
export const ROLE = Object.freeze({ owner: 'owner', admin: 'admin', member: 'member' });

/** Roles, most privileged first. */
export const ROLES = Object.freeze([ROLE.owner, ROLE.admin, ROLE.member]);

/** The roles that moderate: may delete anybody's message, run channels, move people. */
export const STAFF = Object.freeze([ROLE.owner, ROLE.admin]);

/**
 * Whether a user row is staff. Only as current as the row: a socket's user
 * was read at hello, so for anything that outlives a request ask byId() first.
 */
export const isStaff = (user) => STAFF.includes(user?.role);

/**
 * "Pedro Lucas" is accepted and stored as `pedrolucas` -- the nickname becomes
 * a MediaMTX path and part of a URL, so it cannot keep the capitals or the
 * space, but there is no reason to make someone discover that by being
 * rejected. The 20-character cap applies to the NORMALISED form, and is 20
 * rather than 24 because a nickname has to leave room for the `-cam` suffix its
 * webcam path appends.
 *
 * The system-namespace ban is imported rather than repeated: two copies of this
 * rule is how one of them ends up not being updated, which is exactly the bug
 * the shared validator in rooms.js was split to prevent.
 */
export function normalizeNickname(raw) {
  const value = normalizeName(raw);
  if (!NICKNAME_RE.test(value)) return null;
  return isSystemName(value) ? null : value;
}

/**
 * Hash a password. Always async.
 *
 * NEVER use scryptSync on a request path. This same process serves
 * /mediamtx/auth, which MediaMTX calls on every publish and every read; a
 * 150 ms event-loop stall there is a visible stream failure, not a slow login.
 */
export async function hashPassword(password, params = SCRYPT) {
  const salt = randomBytes(16);
  const key = await scrypt(password, salt, params.keylen, {
    N: params.N, r: params.r, p: params.p,
  });
  return [
    'scrypt', params.N, params.r, params.p,
    salt.toString('base64url'), key.toString('base64url'),
  ].join('$');
}

/**
 * Verify a password against a stored hash.
 *
 * Returns false rather than throwing on a malformed hash: a corrupted row
 * should lock that one account out, not 500 the login endpoint.
 */
export async function verifyPassword(password, stored) {
  try {
    const [scheme, N, r, p, saltB64, hashB64] = String(stored ?? '').split('$');
    if (scheme !== 'scrypt') return false;

    const salt = Buffer.from(saltB64, 'base64url');
    const expected = Buffer.from(hashB64, 'base64url');
    const actual = await scrypt(password, salt, expected.length, {
      N: Number(N), r: Number(r), p: Number(p),
    });
    // Equal length by construction (we asked for expected.length), so
    // timingSafeEqual cannot throw and leak a length.
    return timingSafeEqual(actual, expected);
  } catch {
    return false;
  }
}

/**
 * Session tokens are hashed with sha256, not scrypt.
 *
 * A 256-bit uniform random value has no guessable structure, so a KDF buys
 * nothing against a stolen database and would cost 20 ms on every
 * authenticated request. Same reasoning as the publish tokens in rooms.js.
 */
const tokenHash = (token) => createHash('sha256').update(String(token)).digest('hex');

/** What a session is known by once issued: the token_hash a resolved row carries. */
export const sessionHash = tokenHash;

export class Accounts {
  #db;
  #q;

  constructor(db) {
    this.#db = db;
    this.#q = {
      byNickname: db.prepare('SELECT * FROM users WHERE nickname = ?'),
      byId: db.prepare('SELECT * FROM users WHERE id = ?'),
      insert: db.prepare(
        'INSERT INTO users (nickname, password_hash, role, created_at) VALUES (?, ?, ?, ?)',
      ),
      count: db.prepare('SELECT COUNT(*) AS n FROM users'),
      countOwners: db.prepare("SELECT COUNT(*) AS n FROM users WHERE role = 'owner'"),
      setRole: db.prepare('UPDATE users SET role = ? WHERE id = ?'),
      setDisplayName: db.prepare('UPDATE users SET display_name = ? WHERE id = ?'),
      setAvatar: db.prepare('UPDATE users SET avatar_hash = ? WHERE id = ?'),
      setNameFx: db.prepare('UPDATE users SET name_fx = ? WHERE id = ?'),
      // Not the banned: to everybody else on the server they are gone, as if
      // removed, though their row stays to keep the name taken.
      list: db.prepare(
        'SELECT id, nickname, display_name, role, avatar_hash, name_fx, created_at, is_agent '
        + 'FROM users WHERE banned_at IS NULL ORDER BY nickname',
      ),
      listAll: db.prepare(
        'SELECT id, nickname, display_name, role, avatar_hash, name_fx, created_at, banned_at, is_agent '
        + 'FROM users ORDER BY nickname',
      ),
      countBanned: db.prepare('SELECT COUNT(*) AS n FROM users WHERE banned_at IS NOT NULL'),
      setBanned: db.prepare('UPDATE users SET banned_at = ? WHERE id = ?'),
      demoteOwners: db.prepare("UPDATE users SET role = 'admin' WHERE role = 'owner' RETURNING id"),

      addSession: db.prepare(
        'INSERT INTO sessions (token_hash, user_id, created_at, last_seen) VALUES (?, ?, ?, ?)',
      ),
      // A banned account's sessions are dropped when it is banned; this is
      // what still refuses one that slipped in between.
      //
      // Named columns, never u.*: this row is req.user for the request and
      // client.user for the whole life of a socket, and the password hash has
      // no business sitting in either. Whatever needs it asks byId().
      findSession: db.prepare(
        'SELECT u.id, u.nickname, u.display_name, u.role, u.avatar_hash, u.name_fx, u.created_at, u.banned_at, '
        + 's.token_hash, s.last_seen AS session_seen FROM sessions s JOIN users u ON u.id = s.user_id '
        + 'WHERE s.token_hash = ? AND u.banned_at IS NULL',
      ),
      touchSession: db.prepare('UPDATE sessions SET last_seen = ? WHERE token_hash = ?'),
      dropSession: db.prepare('DELETE FROM sessions WHERE token_hash = ?'),
      dropUserSessions: db.prepare('DELETE FROM sessions WHERE user_id = ?'),
      expireSessions: db.prepare('DELETE FROM sessions WHERE last_seen < ?'),

      // --- removing an account, below -------------------------------------
      countMessages: db.prepare('SELECT COUNT(*) AS n FROM messages WHERE user_id = ?'),
      dropMessageFts: db.prepare(
        'DELETE FROM messages_fts WHERE rowid IN (SELECT id FROM messages WHERE user_id = ?)',
      ),
      // One decrement per MESSAGE, not per distinct file: somebody who posted
      // the same picture twice holds two references to it.
      releaseAttachments: db.prepare(`
        UPDATE uploads SET refs = MAX(0, refs - (
          SELECT COUNT(*) FROM messages m
          WHERE m.user_id = ? AND m.attachment_hash = uploads.hash
        ))
        WHERE hash IN (
          SELECT attachment_hash FROM messages
          WHERE user_id = ? AND attachment_hash IS NOT NULL
        )
      `),
      dropMessages: db.prepare('DELETE FROM messages WHERE user_id = ?'),
      // Their private conversations go whole, both sides: the other person
      // has nobody left to talk to there, and the sealed history is only
      // ever readable with keys that are going too. The files are released
      // one reference per message, as a channel's are; the rows themselves
      // cascade from the conversation.
      releaseDmAttachments: db.prepare(`
        UPDATE uploads SET refs = MAX(0, refs - (
          SELECT COUNT(*) FROM dm_messages m JOIN dm_conversations c ON c.id = m.conversation_id
          WHERE (c.user_a = :user OR c.user_b = :user) AND m.attachment_hash = uploads.hash
        ))
        WHERE hash IN (
          SELECT m.attachment_hash FROM dm_messages m JOIN dm_conversations c ON c.id = m.conversation_id
          WHERE (c.user_a = :user OR c.user_b = :user) AND m.attachment_hash IS NOT NULL
        )
      `),
      dropConversations: db.prepare('DELETE FROM dm_conversations WHERE user_a = ? OR user_b = ?'),
      releaseAvatar: db.prepare('UPDATE uploads SET refs = MAX(0, refs - 1) WHERE hash = ?'),
      // The clip and the emoji stay. They are server-wide things other
      // people are using; only the credit for them goes.
      disownClips: db.prepare('UPDATE soundpad_clips SET uploaded_by = NULL WHERE uploaded_by = ?'),
      disownEmojis: db.prepare('UPDATE emojis SET uploaded_by = NULL WHERE uploaded_by = ?'),
      // The journal names them; the server's totals lose their share with them.
      dropVoiceSessions: db.prepare('DELETE FROM voice_sessions WHERE user_id = ?'),
      dropActivitySessions: db.prepare('DELETE FROM activity_sessions WHERE user_id = ?'),
      dropUser: db.prepare('DELETE FROM users WHERE id = ?'),
    };
  }

  get isEmpty() {
    return this.#q.count.get().n === 0;
  }

  get hasOwner() {
    return this.#q.countOwners.get().n > 0;
  }

  find(nickname) {
    return this.#q.byNickname.get(nickname) ?? null;
  }

  /**
   * One account by id, or null.
   *
   * The raw row, password hash included -- publicUser() is what shapes it
   * for a response, and callers inside the server need the role to decide
   * whether the person asking is allowed to do what they are asking.
   */
  byId(userId) {
    return this.#q.byId.get(Number(userId)) ?? null;
  }

  list() {
    return this.#q.list.all();
  }

  /**
   * Ids by nickname, for those of these nicknames that are somebody here
   * (not banned, as list() leaves them out): what a page of messages'
   * mentions resolve against, without reading the whole member list for a
   * message that names nobody. Prepared on the spot, as the list varies.
   *
   * @param {string[]} nicknames  folded
   * @returns {Map<string, number>}
   */
  idsByNickname(nicknames) {
    const wanted = [...new Set(nicknames)];
    if (!wanted.length) return new Map();
    // A page can name more people than a friends' server has -- fifty
    // messages of @-anything -- and past SQLite's limit on bound values the
    // query would throw. More names than that is cheaper to answer from the
    // member list, which is what this used to read every time.
    if (wanted.length > MAX_LOOKUP) {
      const everyone = new Map(this.list().map((u) => [u.nickname, u.id]));
      return new Map(wanted.filter((n) => everyone.has(n)).map((n) => [n, everyone.get(n)]));
    }
    const rows = this.#db.prepare(
      `SELECT id, nickname FROM users WHERE banned_at IS NULL AND nickname IN (${wanted.map(() => '?').join(',')})`,
    ).all(...wanted);
    return new Map(rows.map((r) => [r.nickname, r.id]));
  }

  /** Every account, the banned included, for the operations API. */
  listAll() {
    return this.#q.listAll.all();
  }

  get count() {
    return this.#q.count.get().n;
  }

  get bannedCount() {
    return this.#q.countBanned.get().n;
  }

  /**
   * Create an account.
   *
   * @returns {Promise<{ok: true, user: object} | {ok: false, error: string}>}
   */
  async register(nickname, password, { role = 'member' } = {}) {
    const name = normalizeNickname(nickname);
    if (!name) return { ok: false, error: 'invalid_nickname' };
    if (typeof password !== 'string' || password.length < 6) {
      return { ok: false, error: 'weak_password' };
    }
    if (this.find(name)) return { ok: false, error: 'nickname_taken' };

    const hash = await hashPassword(password);
    try {
      this.#q.insert.run(name, hash, role, Date.now());
    } catch (err) {
      // UNIQUE violation: someone registered the same name between the check
      // above and here. The constraint is the real guard; the check is only for
      // a nicer error.
      if (/UNIQUE/i.test(err.message)) return { ok: false, error: 'nickname_taken' };
      throw err;
    }
    return { ok: true, user: this.find(name) };
  }

  /**
   * Check a password. Returns the user row or null.
   *
   * Deliberately does nothing about rate limiting -- the caller owns that, so
   * the same LoginLimiter can be keyed by both nickname and IP.
   */
  async verify(nickname, password) {
    const name = normalizeNickname(nickname);
    if (!name) return null;
    const user = this.find(name);
    if (!user) {
      // Hash anyway, so "no such account" and "wrong password" take the same
      // time. Otherwise this endpoint is a user-enumeration oracle.
      await hashPassword(String(password ?? ''));
      return null;
    }
    return (await verifyPassword(String(password ?? ''), user.password_hash)) ? user : null;
  }

  async changePassword(userId, password) {
    if (typeof password !== 'string' || password.length < 6) {
      return { ok: false, error: 'weak_password' };
    }
    if (this.byId(userId)?.is_agent) return { ok: false, error: 'agent_account' };
    const hash = await hashPassword(password);
    this.#db.prepare('UPDATE users SET password_hash = ? WHERE id = ?').run(hash, userId);
    // Every other device holding a session for this account loses it, which is
    // the point of changing a password.
    this.#q.dropUserSessions.run(userId);
    return { ok: true };
  }

  /** Issue a bearer token. The plaintext is returned once and never stored. */
  startSession(userId) {
    const token = randomBytes(32).toString('base64url');
    const now = Date.now();
    this.#q.addSession.run(tokenHash(token), userId, now, now);
    return token;
  }

  /** Resolve a bearer token to a user, refreshing its last_seen. */
  resolveSession(token) {
    if (!token) return null;
    const row = this.#q.findSession.get(tokenHash(token));
    if (!row) return null;
    // Sessions expire after a month idle, so the minute doesn't matter, and
    // writing it on every request (a background client polls every 15 s)
    // is a steady stream of writes to the Pi's SD card for nothing.
    const now = Date.now();
    if (now - row.session_seen > SESSION_TOUCH_MS) this.#q.touchSession.run(now, row.token_hash);
    return row;
  }

  endSession(token) {
    if (!token) return false;
    this.#q.dropSession.run(tokenHash(token));
    return true;
  }

  /** Sign somebody out everywhere. They can sign straight back in. */
  endSessions(userId) {
    this.#q.dropUserSessions.run(userId);
  }

  /**
   * Keep somebody out: no signing in, no session. The row stays, so the
   * nickname cannot be registered again by the same person under it.
   *
   * The owner cannot be banned, for the reason the owner cannot be removed.
   */
  ban(userId) {
    const user = this.#q.byId.get(userId);
    if (!user) return { ok: false, error: 'no_such_user' };
    if (user.role === ROLE.owner) return { ok: false, error: 'cannot_ban_owner' };
    // Banning twice keeps the first date: that is when it happened.
    if (user.banned_at == null) this.#q.setBanned.run(Date.now(), userId);
    this.#q.dropUserSessions.run(userId);
    return { ok: true, user: this.#q.byId.get(userId) };
  }

  unban(userId) {
    const user = this.#q.byId.get(userId);
    if (!user) return { ok: false, error: 'no_such_user' };
    this.#q.setBanned.run(null, userId);
    return { ok: true, user: this.#q.byId.get(userId) };
  }

  /**
   * Make every owner an admin, so the server is waiting to be claimed again.
   *
   * Not through setRole, whose whole point is refusing exactly this; the
   * caller issues the owner key that ends the wait in the same breath.
   *
   * @returns {number[]} who was demoted
   */
  demoteOwners() {
    return this.#q.demoteOwners.all().map((r) => r.id);
  }

  /** Drop sessions nobody has used in a while. Called on a timer. */
  expireSessions(maxIdleMs) {
    this.#q.expireSessions.run(Date.now() - maxIdleMs);
  }

  setRole(userId, role) {
    if (!ROLES.includes(role)) return { ok: false, error: 'invalid_role' };
    const user = this.#q.byId.get(userId);
    if (!user) return { ok: false, error: 'no_such_user' };
    if (user.is_agent) return { ok: false, error: 'agent_account' };
    // The last owner cannot demote themselves: a server with no owner has no
    // way back short of editing the database by hand.
    if (user.role === ROLE.owner && role !== ROLE.owner && this.#q.countOwners.get().n <= 1) {
      return { ok: false, error: 'last_owner' };
    }
    this.#q.setRole.run(role, userId);
    return { ok: true, user: this.#q.byId.get(userId) };
  }

  /**
   * Set, or clear, somebody's display name.
   *
   * Almost nothing is refused. This is a label rather than an identity --
   * nothing is looked up by it, no path is built from it, no uniqueness is
   * claimed for it -- so capitals, spaces, accents and emoji are all fine,
   * and two people may choose the same one. Only three things are checked:
   *
   *   - a length, so one person cannot push every other name off the
   *     sidebar;
   *   - control characters, which are invisible and would let somebody
   *     plant a right-to-left override or a zero-width join in a name
   *     everybody else has to read;
   *   - all-whitespace, which renders as a person with no name at all.
   *
   * Empty clears it, and the nickname shows again.
   *
   * The client renders every name with textContent, never innerHTML, so
   * markup in a name is text. That is where the XSS answer lives; this is
   * not the place to start a second, weaker one.
   */
  setDisplayName(userId, raw) {
    const user = this.#q.byId.get(Number(userId));
    if (!user) return { ok: false, error: 'no_such_user' };

    const value = String(raw ?? '').trim();
    if (value === '') {
      this.#q.setDisplayName.run(null, user.id);
      return { ok: true, user: this.#q.byId.get(user.id) };
    }
    if ([...value].length > MAX_DISPLAY_NAME) return { ok: false, error: 'too_long' };
    // \p{C} is every control, format and unassigned code point, which
    // covers the bidi overrides and the zero-width characters together.
    if (/\p{C}/u.test(value)) return { ok: false, error: 'bad_characters' };

    this.#q.setDisplayName.run(value, user.id);
    return { ok: true, user: this.#q.byId.get(user.id) };
  }

  /**
   * Delete an account and everything written under it.
   *
   * ONE place that knows a person's whole footprint, because the pieces are
   * spread across five tables and three of them have no foreign key back to
   * users at all:
   *
   *   sessions, channel_grants, message_reactions  -- ON DELETE CASCADE,
   *       so they go on their own and are not mentioned below.
   *   messages                                     -- references users(id)
   *       with NO cascade, so deleting the row would be REFUSED outright
   *       while any message of theirs survives. Deleting them is also what
   *       was asked for, so this is not a workaround.
   *   messages_fts                                 -- not a real foreign
   *       key at all. A search index that still answers with deleted rows
   *       is the quiet half of this bug.
   *   uploads.refs                                 -- a count this module
   *       does not own, so every reference taken has to be given back or
   *       the files never become evictable.
   *   soundpad_clips, emojis                       -- reference users(id)
   *       and would block the delete. The clip and the emoji are shared
   *       things other people use; only the credit is dropped.
   *   dm_conversations and everything under them   -- would cascade on
   *       their own, but their files hold upload references that a cascade
   *       would never give back, so they are released and dropped here.
   *       user_keys and dm_blocks cascade.
   *
   * All in one transaction. Half a deleted account is worse than none.
   */
  remove(userId) {
    const user = this.#q.byId.get(userId);
    if (!user) return { ok: false, error: 'no_such_user' };
    // A server with no owner has no way back short of editing the database
    // by hand -- the same reason the last owner cannot demote themselves.
    if (user.role === ROLE.owner) return { ok: false, error: 'cannot_remove_owner' };

    const messages = this.#q.countMessages.get(userId).n;

    transaction(this.#db, () => {
      this.#q.releaseAttachments.run(userId, userId);
      this.#q.dropMessageFts.run(userId);
      this.#q.dropMessages.run(userId);
      this.#q.releaseDmAttachments.run({ user: userId });
      this.#q.dropConversations.run(userId, userId);
      if (user.avatar_hash) this.#q.releaseAvatar.run(user.avatar_hash);
      this.#q.disownClips.run(userId);
      this.#q.disownEmojis.run(userId);
      this.#q.dropVoiceSessions.run(userId);
      this.#q.dropActivitySessions.run(userId);
      this.#q.dropUser.run(userId);
    });
    return { ok: true, user, messages };
  }

  /** Set, or clear with null, the effect on somebody's name. Only the ones in NAME_FX. */
  setNameFx(userId, fx) {
    const user = this.#q.byId.get(Number(userId));
    if (!user) return { ok: false, error: 'no_such_user' };
    if (fx != null && !NAME_FX.includes(fx)) return { ok: false, error: 'bad_name_fx' };
    this.#q.setNameFx.run(fx ?? null, user.id);
    return { ok: true, user: this.#q.byId.get(user.id) };
  }

  /**
   * Point this account at a stored file, or at nothing.
   *
   * Returns the hash it was pointing at before, because the caller owns the
   * reference counting: setting a new picture has to give the old file's
   * reference back or the uploads directory only ever grows.
   */
  setAvatar(userId, hash) {
    const user = this.#q.byId.get(userId);
    if (!user) return { ok: false, error: 'no_such_user' };
    this.#q.setAvatar.run(hash ?? null, userId);
    return { ok: true, previous: user.avatar_hash ?? null, user: this.#q.byId.get(userId) };
  }
}

/**
 * The effects a name can wear. The client draws them; the server only keeps
 * the choice and refuses one it has never heard of, so an old client shows a
 * new one as a plain name.
 */
// The second row are name styles that go with the colour themes: a typeface of their own, and
// colour on some. Advertised as the 'name-styles' feature.
export const NAME_FX = [
  'rainbow', 'aurora', 'fire', 'ocean', 'gold', 'candy',
  'vicecity', 'middleearth', 'bullworth', 'division', 'blocks', 'nightcity', 'outerwilds',
];

/** Shape a user row for the wire. Never leaks password_hash. */
export const publicUser = (u) => (u ? {
  id: u.id,
  nickname: u.nickname,
  // What to show. Resolved here rather than in each client, so that every
  // client resolves it the same way and a null stays a null on the wire.
  displayName: u.display_name || u.nickname,
  customName: Boolean(u.display_name),
  role: u.role,
  avatarHash: u.avatar_hash ?? null,
  // An effect on their name, one of NAME_FX, or null for a plain one.
  nameFx: u.name_fx ?? null,
  createdAt: u.created_at,
  // A program with a token (agents.js), and not somebody who can be online or answer.
  agent: Boolean(u.is_agent),
} : null);

/**
 * The owner bootstrap string.
 *
 * On a server with no owner, generate one and print it. stdout is the only
 * place a Docker operator can see it -- there is no console, no email and no
 * config file they are already editing. The first account to present it becomes
 * owner and the string is consumed.
 *
 * Not regenerated once an owner exists, so restarting the server does not spray
 * fresh admin credentials into the logs.
 */
export function ensureOwnerToken(accounts, metaStore) {
  if (accounts.hasOwner) {
    metaStore.delete('owner_token');
    return null;
  }
  const token = metaStore.get('owner_token') ?? issueOwnerToken(metaStore);
  console.log(`
  ┌──────────────────────────────────────────────────────────────┐
  │  This server has no owner yet.                               │
  │                                                              │
  │  Register in the client and paste this string into the       │
  │  "owner key" box to claim ownership:                         │
  │                                                              │
  │      ${token.padEnd(56)}│
  │                                                              │
  │  It works once. Anyone who reads this log can use it, so     │
  │  claim it now.                                               │
  └──────────────────────────────────────────────────────────────┘
`);
  return token;
}

/** A fresh owner string, replacing any there was. */
export function issueOwnerToken(metaStore) {
  const token = randomBytes(16).toString('base64url');
  metaStore.set('owner_token', token);
  return token;
}

/**
 * Consume the owner string. Timing-safe because it is a 128-bit secret sitting
 * behind an endpoint anyone past the door password can reach.
 */
export function claimOwner(accounts, metaStore, userId, offered) {
  const expected = metaStore.get('owner_token');
  if (!expected || !offered) return false;
  const a = createHash('sha256').update(String(offered)).digest();
  const b = createHash('sha256').update(expected).digest();
  if (!timingSafeEqual(a, b)) return false;
  accounts.setRole(userId, ROLE.owner);
  metaStore.delete('owner_token');
  console.log('[accounts] owner claimed');
  return true;
}
