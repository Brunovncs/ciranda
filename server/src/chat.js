// Text and media channels: messages, pins, attachments and search.
//
// A message's file is an ordinary stored file (file-store.js), which this
// holds a reference to for as long as a message shows it.

import { transaction } from './db.js';
import { SEALED_TYPE, isHash, mediaTypeOf } from './file-store.js';

/** Messages returned by one history request. */
const PAGE_SIZE = 50;

/**
 * Earlier versions kept per message. Enough for anybody fixing typos; a
 * loop of edits cannot grow one message's history without bound.
 */
export const MAX_VERSIONS = 25;

/**
 * Turn arbitrary text into one FTS5 phrase.
 *
 * Verified necessary: `a"b(c` passed to MATCH raw throws "unterminated
 * string", and `*`, `^he` and `NOT bob` are all parsed as query syntax rather
 * than as the text somebody typed. Wrapping in quotes and doubling any
 * internal quote makes every one of them a literal, non-throwing search.
 */
export const ftsPhrase = (query) => `"${String(query).replaceAll('"', '""')}"`;

/**
 * An @mention in message text.
 *
 * The body of the character class is USERNAME_RE from rooms.js, because a
 * mention is a nickname and nothing else -- NOT a display name. Display
 * names may contain spaces and capitals and two people may hold ones that
 * look alike, so there is no answer to "who did they mean"; a nickname is
 * unique, immutable and already folded.
 *
 * The lookbehind refuses a match that follows a word character or another
 * @, so an email address in a message does not quietly notify somebody.
 *
 * THE CLIENT HAS A COPY of this, in app.js, because it has to draw the same
 * thing it sends. If one changes the other has to.
 */
export const MENTION_RE = /(?<![\w@])@([a-z0-9][a-z0-9_-]{0,23})/gi;

/** The one mention that is not a nickname. */
export const EVERYONE = 'everyone';

/**
 * The other ways people write it, which mean the same: whoever is called
 * one of these is called with everybody else.
 */
export const EVERYONE_WORDS = new Set([EVERYONE, 'all', 'todos', 'here']);

/**
 * Who a message is addressed to.
 *
 * Computed from the text rather than stored, and that is deliberate. A
 * mentions table would be a second source of truth for something the body
 * already states: edit the text and the table is wrong, and nothing in the
 * UI would show it. Nicknames cannot be changed, so the text cannot start
 * meaning somebody else later.
 *
 * `idOf` takes a folded nickname and returns a user id or null, so this
 * function needs no database of its own.
 */
export function mentionsIn(body, idOf) {
  const text = String(body ?? '');
  const userIds = [];
  let everyone = false;

  MENTION_RE.lastIndex = 0;
  for (let m = MENTION_RE.exec(text); m; m = MENTION_RE.exec(text)) {
    const name = m[1].toLowerCase();
    if (EVERYONE_WORDS.has(name)) {
      everyone = true;
      continue;
    }
    const id = idOf(name);
    // Deduped: writing somebody's name twice is emphasis, not two pings.
    if (id && !userIds.includes(id)) userIds.push(id);
  }
  return { userIds, everyone };
}

/**
 * The nicknames a message's text calls by name, folded, @everyone and its
 * other spellings left out: what a page of messages needs looked up before
 * mentionsIn can turn them into ids.
 */
export function mentionedNames(body) {
  const names = new Set();
  for (const m of String(body ?? '').matchAll(MENTION_RE)) {
    const name = m[1].toLowerCase();
    if (!EVERYONE_WORDS.has(name)) names.add(name);
  }
  return [...names];
}

/**
 * The attachment's size, beside every message read: how a client decides
 * between showing a file and offering it, since nobody wants a 2 GB video
 * downloading because it scrolled into view. A subquery rather than a join,
 * so every message query takes it the same way. The Electron line's servers
 * send it under the same name.
 */
const ATTACHMENT_BYTES = '(SELECT bytes FROM uploads WHERE hash = m.attachment_hash) AS attachment_bytes';

export class Chat {
  #db;
  #files;
  #q;

  /**
   * @param {import('node:sqlite').DatabaseSync} db
   * @param {import('./file-store.js').FileStore} files  where a message's file is, and its references
   */
  constructor(db, files) {
    this.#db = db;
    this.#files = files;
    this.#q = {
      insertMessage: db.prepare(
        'INSERT INTO messages '
        + '(channel_id, user_id, body, attachment_hash, attachment_name, media_type, reply_to, created_at) '
        + 'VALUES (?, ?, ?, ?, ?, ?, ?, ?)',
      ),
      insertFts: db.prepare(
        'INSERT INTO messages_fts (rowid, body, nickname, media_type) VALUES (?, ?, ?, ?)',
      ),
      deleteFts: db.prepare('DELETE FROM messages_fts WHERE rowid = ?'),
      editMessage: db.prepare('UPDATE messages SET body = ?, edited_at = ? WHERE id = ?'),
      keepVersion: db.prepare(
        'INSERT INTO message_edits (message_id, body, written_at) VALUES (?, ?, ?)',
      ),
      trimVersions: db.prepare(`
        DELETE FROM message_edits WHERE message_id = :id AND id NOT IN
          (SELECT id FROM message_edits WHERE message_id = :id ORDER BY id DESC LIMIT :keep)
      `),
      versions: db.prepare(
        'SELECT body, written_at FROM message_edits WHERE message_id = ? ORDER BY id',
      ),
      setAttachment: db.prepare(
        'UPDATE messages SET attachment_hash = ?, attachment_name = ?, media_type = ?, '
        + 'edited_at = ? WHERE id = ?',
      ),
      deleteMessage: db.prepare('DELETE FROM messages WHERE id = ?'),
      messageById: db.prepare(`
        SELECT m.*, u.nickname, ${ATTACHMENT_BYTES} FROM messages m JOIN users u ON u.id = m.user_id
        WHERE m.id = ?
      `),
      history: db.prepare(`
        SELECT m.*, u.nickname, ${ATTACHMENT_BYTES} FROM messages m JOIN users u ON u.id = m.user_id
        WHERE m.channel_id = ? AND m.id < ?
        ORDER BY m.id DESC LIMIT ?
      `),
      pinned: db.prepare(`
        SELECT m.*, u.nickname, ${ATTACHMENT_BYTES} FROM messages m JOIN users u ON u.id = m.user_id
        WHERE m.channel_id = ? AND m.pinned = 1
        ORDER BY m.id DESC LIMIT 50
      `),
      setPinned: db.prepare('UPDATE messages SET pinned = ? WHERE id = ?'),

      searchFts: db.prepare(`
        SELECT m.*, u.nickname, ${ATTACHMENT_BYTES} FROM messages_fts f
        JOIN messages m ON m.id = f.rowid
        JOIN users u ON u.id = m.user_id
        WHERE messages_fts MATCH ? AND m.channel_id = ?
        ORDER BY m.id DESC LIMIT ?
      `),
      searchLike: db.prepare(`
        SELECT m.*, u.nickname, ${ATTACHMENT_BYTES} FROM messages m JOIN users u ON u.id = m.user_id
        WHERE m.channel_id = ?
          AND (m.body LIKE ? ESCAPE '\\' OR u.nickname LIKE ? ESCAPE '\\'
            OR IFNULL(m.media_type, '') LIKE ? ESCAPE '\\')
        ORDER BY m.id DESC LIMIT ?
      `),

      react: db.prepare(
        'INSERT OR IGNORE INTO message_reactions (message_id, user_id, emoji, created_at) '
        + 'VALUES (?, ?, ?, ?)',
      ),
      unreact: db.prepare(
        'DELETE FROM message_reactions WHERE message_id = ? AND user_id = ? AND emoji = ?',
      ),
    };
  }

  /**
   * A filename that can be written to disk and cannot escape a directory.
   *
   * Only the last segment is kept, so "../../.ssh/authorized_keys" becomes
   * "authorized_keys" -- the client picks where a download goes, but the
   * name must never be able to choose for it. Separators are stripped on
   * BOTH conventions, because the machine that uploads and the machine
   * that downloads need not be the same kind.
   */
  static cleanFilename(raw) {
    const value = String(raw ?? '').split(/[\\/]/).pop() ?? '';
    const safe = value
      .replace(/[\u0000-\u001f\u007f]/g, '')
      .replace(/^\.+/, '')
      .trim()
      .slice(0, 120);
    return safe || null;
  }

  /**
   * Post a message. The FTS row is written here and nowhere else.
   *
   * One write path rather than triggers: a trigger that silently stops firing
   * produces a search index that is quietly wrong, which is far harder to
   * notice than a function that throws.
   */
  post({ channelId, user, body = '', attachmentHash = null, attachmentName = null, replyTo = null }) {
    const text = String(body ?? '').slice(0, 4000);
    if (!text.trim() && !attachmentHash) return { ok: false, error: 'empty_message' };

    // Only a message in the same channel can be answered. One that is gone
    // (or never was) drops the reply rather than the message: it was deleted
    // while this was being typed, and the words are still worth sending.
    const answered = Number.isSafeInteger(Number(replyTo)) ? this.#q.messageById.get(Number(replyTo)) : null;
    const reply = answered?.channel_id === channelId ? answered.id : null;

    let mediaType = null;
    if (attachmentHash) {
      const upload = isHash(attachmentHash) ? this.#files.row(attachmentHash) : null;
      // A conversation's sealed file is not a channel's to show.
      if (!upload || upload.content_type === SEALED_TYPE) return { ok: false, error: 'no_such_upload' };
      mediaType = mediaTypeOf(upload.content_type);
    }

    return transaction(this.#db, () => {
      const info = this.#q.insertMessage.run(
        channelId,
        user.id,
        text,
        attachmentHash,
        attachmentHash ? Chat.cleanFilename(attachmentName) : null,
        mediaType,
        reply,
        Date.now(),
      );
      const id = Number(info.lastInsertRowid);
      this.#q.insertFts.run(id, text, user.nickname, mediaType ?? '');
      if (attachmentHash) this.#files.retain(attachmentHash);
      return { ok: true, message: this.#q.messageById.get(id) };
    });
  }

  get(id) {
    return this.#q.messageById.get(id) ?? null;
  }

  /**
   * Several messages by id, as a Map: what a page of replies answers, in one
   * query rather than one per reply. Prepared on the spot, as reactionsFor
   * is, because the list varies in length.
   */
  byIds(ids) {
    const wanted = [...new Set(ids.filter(Number.isSafeInteger))];
    if (!wanted.length) return new Map();
    const rows = this.#db.prepare(`
      SELECT m.*, u.nickname, ${ATTACHMENT_BYTES} FROM messages m JOIN users u ON u.id = m.user_id
      WHERE m.id IN (${wanted.map(() => '?').join(',')})
    `).all(...wanted);
    return new Map(rows.map((m) => [m.id, m]));
  }

  /**
   * Change what a message says.
   *
   * The FTS row is rewritten here, in the same transaction, for the same
   * reason post() writes it: one write path, nothing hidden in a trigger.
   * Deleting and re-inserting rather than updating, because that is the
   * pair of operations the index is kept in step with everywhere else and
   * an fts5 UPDATE is a different code path for no gain.
   *
   * An attachment cannot be edited -- only the words beside it. So a
   * message with a picture may be edited down to nothing, and one without
   * may not: the rule is the same one post() applies, which is that a
   * message has to be something.
   */
  edit(id, body) {
    const message = this.#q.messageById.get(id);
    if (!message) return { ok: false, error: 'no_such_message' };

    const text = String(body ?? '').slice(0, 4000);
    if (!text.trim() && !message.attachment_hash) {
      return { ok: false, error: 'empty_message' };
    }
    if (text === message.body) return { ok: true, message, unchanged: true };

    transaction(this.#db, () => {
      this.#q.keepVersion.run(id, message.body, message.edited_at ?? message.created_at);
      this.#q.trimVersions.run({ id, keep: MAX_VERSIONS });
      this.#q.editMessage.run(text, Date.now(), id);
      this.#q.deleteFts.run(id);
      this.#q.insertFts.run(id, text, message.nickname, message.media_type ?? '');
    });
    return { ok: true, message: this.#q.messageById.get(id) };
  }

  /**
   * Every text a message has had, oldest first, the current one last: what
   * the "edited" marker opens. Each with the moment it was written.
   */
  versions(id) {
    const message = this.#q.messageById.get(id);
    if (!message) return null;
    return [
      ...this.#q.versions.all(id).map((v) => ({ body: v.body, at: v.written_at })),
      { body: message.body, at: message.edited_at ?? message.created_at },
    ];
  }

  remove(id) {
    const message = this.#q.messageById.get(id);
    if (!message) return { ok: false, error: 'no_such_message' };

    transaction(this.#db, () => {
      this.#q.deleteFts.run(id);
      this.#q.deleteMessage.run(id);
      if (message.attachment_hash) this.#files.release(message.attachment_hash);
    });
    return { ok: true, message };
  }

  // ------------------------------------------------------------- reactions

  /**
   * Reactions for a page of messages, grouped and counted.
   *
   * One query for the whole page rather than one per message: a fifty-row
   * history would otherwise be fifty-one trips into SQLite for something
   * most messages do not have at all.
   *
   * Prepared on the spot because the id list varies in length and
   * node:sqlite has no array binding. The tempting alternative -- a BETWEEN
   * over the page's first and last id -- is wrong the moment somebody
   * deletes a message, because a page stops being a contiguous id range.
   *
   * Grouped in insertion order (rowid), so the first reaction anybody chose
   * stays leftmost as others pile onto it.
   */
  reactionsFor(ids) {
    const out = new Map(ids.map((id) => [id, []]));
    if (!ids.length) return out;

    const rows = this.#db.prepare(
      'SELECT message_id, emoji, user_id FROM message_reactions '
      + `WHERE message_id IN (${ids.map(() => '?').join(',')}) ORDER BY rowid`,
    ).all(...ids);

    const groups = new Map();
    for (const row of rows) {
      const key = `${row.message_id}\u0000${row.emoji}`;
      let group = groups.get(key);
      if (!group) {
        group = { emoji: row.emoji, count: 0, userIds: [] };
        groups.set(key, group);
        out.get(row.message_id)?.push(group);
      }
      group.count += 1;
      group.userIds.push(row.user_id);
    }
    return out;
  }

  reactions(messageId) {
    return this.reactionsFor([messageId]).get(messageId) ?? [];
  }

  /**
   * Add or remove one person's reaction. Idempotent in both directions.
   *
   * INSERT OR IGNORE rather than a read-then-write: two clicks racing each
   * other cannot produce two rows, because the primary key refuses the
   * second regardless of what either one read first.
   */
  react({ messageId, userId, emoji, on = true }) {
    const message = this.#q.messageById.get(messageId);
    if (!message) return { ok: false, error: 'no_such_message' };

    const key = Chat.reactionKey(emoji);
    if (!key) return { ok: false, error: 'bad_emoji' };

    if (on) this.#q.react.run(messageId, userId, key, Date.now());
    else this.#q.unreact.run(messageId, userId, key);

    return { ok: true, message, reactions: this.reactions(messageId) };
  }

  /**
   * What counts as something to react with.
   *
   * ":name:" for a custom one, or a short run of emoji. The cap matters:
   * the column is TEXT and without it a "reaction" can be a second message
   * body, rendering as a button the width of the pane.
   *
   * The control-character rule has one deliberate hole. \p{C} would be the
   * obvious test and it is WRONG here -- U+200D ZERO WIDTH JOINER is
   * Cf, and it is what holds together every family, every profession and
   * most of the people emoji anyone would actually use. It is allowed by
   * name; the other format characters, which is where a right-to-left
   * override would come in and reverse the row around it, are not.
   */
  static reactionKey(raw) {
    const value = String(raw ?? '').trim();
    if (!value) return null;
    if (/^:[a-z0-9_]{2,32}:$/.test(value)) return value;

    if (/[\p{Cc}\p{Cs}]/u.test(value)) return null;
    if (/\p{Cf}/u.test(value.replaceAll('\u200d', ''))) return null;
    if ([...value].length > 16) return null;
    return value;
  }

  /**
   * Swap the file on a message, or take it off.
   *
   * The reference counting is the whole of this. An upload is shared by
   * everything that points at it, so putting a new file on a message means
   * taking a reference AND giving the old one back -- miss the second half
   * and the old file is never evictable, miss the first and it can be swept
   * out from under the message that is now showing it.
   *
   * The FTS row carries media_type, so it is rewritten too: searching for
   * "image" has to stop finding a message whose image has become a video.
   *
   * Removing is allowed only when there are words left, which is the same
   * rule post() and edit() apply -- a message has to be something.
   */
  setAttachment(id, { hash = null, name = null } = {}) {
    const message = this.#q.messageById.get(id);
    if (!message) return { ok: false, error: 'no_such_message' };

    let mediaType = null;
    if (hash) {
      const upload = isHash(hash) ? this.#files.row(hash) : null;
      if (!upload || upload.content_type === SEALED_TYPE) return { ok: false, error: 'no_such_upload' };
      mediaType = mediaTypeOf(upload.content_type);
    } else if (!message.body.trim()) {
      return { ok: false, error: 'empty_message' };
    }

    const previous = message.attachment_hash ?? null;
    if (previous === hash) return { ok: true, message, unchanged: true };

    transaction(this.#db, () => {
      this.#q.setAttachment.run(
        hash,
        hash ? Chat.cleanFilename(name) : null,
        mediaType,
        Date.now(),
        id,
      );
      if (hash) this.#files.retain(hash);
      if (previous) this.#files.release(previous);
      this.#q.deleteFts.run(id);
      this.#q.insertFts.run(id, message.body, message.nickname, mediaType ?? '');
    });
    return { ok: true, message: this.#q.messageById.get(id) };
  }

  history(channelId, { before = Number.MAX_SAFE_INTEGER, limit = PAGE_SIZE } = {}) {
    return this.#q.history
      .all(channelId, before, Math.min(limit, PAGE_SIZE))
      .reverse(); // oldest first, which is the order a chat pane renders
  }

  pinned(channelId) {
    return this.#q.pinned.all(channelId);
  }

  setPinned(id, pinned) {
    const message = this.#q.messageById.get(id);
    if (!message) return { ok: false, error: 'no_such_message' };
    this.#q.setPinned.run(pinned ? 1 : 0, id);
    return { ok: true, message: this.#q.messageById.get(id) };
  }

  /**
   * Search one channel by text, author or media type.
   *
   * Returns the mode it used, because the two differ in a way a user can
   * notice: trigram cannot match fewer than 3 characters at all, so short
   * queries silently fall back to LIKE. Surfacing it makes that testable
   * rather than mysterious.
   */
  search(channelId, query, { limit = PAGE_SIZE } = {}) {
    const text = String(query ?? '').trim();
    if (!text) return { mode: 'none', results: [] };

    if (text.length < 3) {
      // SQLite's LIKE has no escape character unless the query names one.
      const like = `%${text.replace(/[\\%_]/g, '\\$&')}%`;
      return {
        mode: 'like',
        results: this.#q.searchLike.all(channelId, like, like, like, Math.min(limit, PAGE_SIZE)),
      };
    }

    return {
      mode: 'fts',
      results: this.#q.searchFts.all(ftsPhrase(text), channelId, Math.min(limit, PAGE_SIZE)),
    };
  }
}

/**
 * The message a reply answers, cut to a preview; just the id once it is
 * deleted, which the client draws as "original message deleted".
 */
export const publicReply = (id, m) => (m ? {
  id: m.id,
  userId: m.user_id,
  nickname: m.nickname,
  body: [...m.body].slice(0, 200).join(''),
  attachmentName: m.attachment_name ?? null,
  mediaType: m.media_type ?? null,
} : { id, deleted: true });

/**
 * A message as the client sees it.
 *
 * Reactions are passed in rather than looked up here, because they are a
 * second query and this is called in a loop over a page. Defaulting to []
 * means a caller that has not got them yet renders an empty strip rather
 * than throwing -- which is also exactly right for a message created one
 * line ago.
 */
export const publicMessage = (m, reactions = [], mentions = null, reply = null) => (m ? {
  id: m.id,
  channelId: m.channel_id,
  userId: m.user_id,
  nickname: m.nickname,
  body: m.body,
  attachmentHash: m.attachment_hash ?? null,
  attachmentName: m.attachment_name ?? null,
  attachmentBytes: m.attachment_bytes ?? null,
  mediaType: m.media_type ?? null,
  pinned: Boolean(m.pinned),
  editedAt: m.edited_at ?? null,
  replyTo: m.reply_to ?? null,
  reply,
  reactions,
  // Ids, not names: the client already has the roster and would otherwise
  // have to fold and match nicknames a second time to know whether one of
  // them is you.
  mentions: mentions?.userIds ?? [],
  mentionsEveryone: Boolean(mentions?.everyone),
  createdAt: m.created_at,
} : null);
