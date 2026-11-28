// Custom emoji: pictures anybody may add, called up in text by :name:.

import { transaction } from './db.js';
import { isHash, mediaTypeOf } from './file-store.js';

/**
 * Per-custom-emoji ceiling, and how many there may be.
 *
 * Both are paid by everyone: an emoji is downloaded by every client that
 * opens the picker and kept out of cache eviction for as long as it exists,
 * the same bargain the soundpad makes. 256 KB is generous for something
 * drawn at 22 pixels, and the client downscales before it uploads anyway.
 *
 * The count cap exists because the name is a shared, server-wide namespace
 * that any member may write to. Without it the backstop is the disk quota,
 * which is the wrong place to discover that somebody scripted a thousand
 * uploads.
 */
export const MAX_EMOJI_BYTES = 256 * 1024;
export const MAX_EMOJIS = 200;

/**
 * Custom emoji.
 *
 * A registry over ordinary uploads, exactly like the soundpad -- so the
 * allowlist, the per-file cap and the disk quota all apply without this
 * class knowing they exist.
 *
 * Any member may add one. That is a deliberate departure from the soundpad,
 * which is admin-only: the soundpad plays out loud in everybody's ears and
 * an emoji sits in a picker until somebody chooses it. Removal is the
 * uploader's or an admin's, so a bad one can always be taken back without
 * making every addition a request.
 */
export class Emojis {
  #db;
  #files;
  #q;

  /**
   * @param {import('node:sqlite').DatabaseSync} db
   * @param {import('./file-store.js').FileStore} files
   */
  constructor(db, files) {
    this.#db = db;
    this.#files = files;
    this.#q = {
      all: db.prepare(`
        SELECT e.*, u.nickname AS uploader FROM emojis e
        LEFT JOIN users u ON u.id = e.uploaded_by
        ORDER BY e.name
      `),
      byId: db.prepare(`
        SELECT e.*, u.nickname AS uploader FROM emojis e
        LEFT JOIN users u ON u.id = e.uploaded_by
        WHERE e.id = ?
      `),
      byName: db.prepare('SELECT * FROM emojis WHERE name = ?'),
      insert: db.prepare(
        'INSERT INTO emojis (name, file_hash, uploaded_by, created_at) VALUES (?, ?, ?, ?)',
      ),
      remove: db.prepare('DELETE FROM emojis WHERE id = ?'),
      count: db.prepare('SELECT COUNT(*) AS n FROM emojis'),
    };
  }

  list() {
    return this.#q.all.all();
  }

  /**
   * Fold what somebody typed into a name that can be a trigger.
   *
   * Lowercased, spaces and dashes to underscores, surrounding colons
   * dropped so pasting ":shrug:" does what it looks like it does. The
   * result has to match exactly, because the trigger is a literal match in
   * message text -- there is no second chance to be lenient at render time.
   */
  static normalizeName(raw) {
    const value = String(raw ?? '').trim().toLowerCase()
      .replace(/^:+|:+$/g, '')
      .replace(/[\s-]+/g, '_');
    return /^[a-z0-9_]{2,32}$/.test(value) ? value : null;
  }

  add({ name, fileHash, userId }) {
    const clean = Emojis.normalizeName(name);
    if (!clean) return { ok: false, error: 'invalid_name' };
    if (this.#q.byName.get(clean)) return { ok: false, error: 'name_taken' };
    if (this.#q.count.get().n >= MAX_EMOJIS) return { ok: false, error: 'too_many_emojis' };

    const upload = isHash(fileHash) ? this.#files.row(fileHash) : null;
    if (!upload) return { ok: false, error: 'no_such_upload' };
    if (mediaTypeOf(upload.content_type) !== 'image') return { ok: false, error: 'not_an_image' };
    // Against the stored row, not the request: the upload may be one
    // somebody else made, and the cap has to hold either way.
    if (upload.bytes > MAX_EMOJI_BYTES) return { ok: false, error: 'emoji_too_large' };

    return transaction(this.#db, () => {
      const info = this.#q.insert.run(clean, fileHash, userId, Date.now());
      this.#files.retain(fileHash);
      return { ok: true, emoji: this.#q.byId.get(Number(info.lastInsertRowid)) };
    });
  }

  get(id) {
    return this.#q.byId.get(id) ?? null;
  }

  remove(id) {
    const emoji = this.#q.byId.get(id);
    if (!emoji) return { ok: false, error: 'no_such_emoji' };
    transaction(this.#db, () => {
      this.#q.remove.run(id);
      this.#files.release(emoji.file_hash);
    });
    return { ok: true, emoji };
  }
}

export const publicEmoji = (e) => (e ? {
  id: e.id,
  name: e.name,
  hash: e.file_hash,
  uploadedBy: e.uploaded_by ?? null,
  uploader: e.uploader ?? null,
  createdAt: e.created_at,
} : null);
