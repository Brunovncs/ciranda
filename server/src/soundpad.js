// The soundpad: short clips anybody in a voice channel can play to the room.

import { transaction } from './db.js';
import { isHash, mediaTypeOf } from './file-store.js';

/**
 * Per-clip ceiling for the soundpad, far below the generic upload cap.
 *
 * Clips are prefetched by every client on sign-in so the first press of a
 * button is not a download, which makes their size a cost paid N times on
 * every join rather than once. Two megabytes is about a minute of 128 kbps
 * audio -- longer than anything anyone actually puts on a soundpad.
 */
export const MAX_CLIP_BYTES = 2 * 1024 * 1024;

/**
 * Soundpad clips.
 *
 * Only the registry lives here -- the audio itself is an ordinary upload, so
 * it inherits the allowlist, the per-file cap and the disk quota for free.
 *
 * Playback is NOT mixed into anyone's microphone. The server broadcasts "play
 * clip X" and every client plays its own cached copy, for four reasons: the
 * mixed alternative re-encodes music through a 32 kbps speech codec, the
 * clicker's echo cancellation ducks it, only people subscribed to that one
 * person would hear it, and a force-muted user's soundpad would go silent too.
 */
export class Soundpad {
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
        SELECT c.*, u.nickname AS uploader FROM soundpad_clips c
        LEFT JOIN users u ON u.id = c.uploaded_by
        ORDER BY c.position, c.id
      `),
      // Joined, so a freshly created clip has the same shape as a listed one.
      // Without the join the 201 response says uploader: null and the list
      // says the nickname, which is the kind of inconsistency a client ends up
      // working around rather than reporting.
      byId: db.prepare(`
        SELECT c.*, u.nickname AS uploader FROM soundpad_clips c
        LEFT JOIN users u ON u.id = c.uploaded_by
        WHERE c.id = ?
      `),
      insert: db.prepare(
        'INSERT INTO soundpad_clips '
        + '(name, emoji, file_hash, uploaded_by, position, created_at) '
        + 'VALUES (?, ?, ?, ?, ?, ?)',
      ),
      rename: db.prepare('UPDATE soundpad_clips SET name = ?, emoji = ? WHERE id = ?'),
      nextPosition: db.prepare('SELECT COALESCE(MAX(position), -1) + 1 AS p FROM soundpad_clips'),
      setPosition: db.prepare('UPDATE soundpad_clips SET position = ? WHERE id = ?'),
      remove: db.prepare('DELETE FROM soundpad_clips WHERE id = ?'),
    };
  }

  list() {
    return this.#q.all.all();
  }

  /** Change a clip's label. The audio behind it is not touched. */
  rename(id, name, emoji) {
    const clip = this.#q.byId.get(Number(id));
    if (!clip) return { ok: false, error: 'no_such_clip' };
    const clean = String(name ?? '').trim().slice(0, 32);
    if (!clean) return { ok: false, error: 'invalid_name' };
    this.#q.rename.run(clean, Soundpad.emojiOf(emoji), clip.id);
    return { ok: true, clip: this.#q.byId.get(clip.id) };
  }

  /**
   * One emoji, or nothing.
   *
   * Taken as the FIRST grapheme rather than validated as "an emoji": there
   * is no cheap, correct test for that, every approximation refuses
   * something somebody wanted, and the worst case here is a clip labelled
   * with a letter -- which is fine, and is what several of them will be
   * anyway.
   *
   * \p{C} is refused for the same reason it is on a display name: a
   * right-to-left override in a grid of buttons reverses the labels around
   * it.
   */
  static emojiOf(raw) {
    const value = String(raw ?? '').trim();
    if (!value) return null;
    if (/\p{C}/u.test(value)) return null;
    return [...value][0] ?? null;
  }

  add({ name, emoji, fileHash, userId }) {
    const clean = String(name ?? '').trim().slice(0, 32);
    if (!clean) return { ok: false, error: 'invalid_name' };

    // A missing hash cannot even be bound to the query: node:sqlite throws.
    const upload = isHash(fileHash) ? this.#files.row(fileHash) : null;
    if (!upload) return { ok: false, error: 'no_such_upload' };
    if (mediaTypeOf(upload.content_type) !== 'audio') {
      return { ok: false, error: 'not_audio' };
    }
    // Checked against the stored row rather than the request: the upload may
    // have been made by somebody else, or reused from an old message, and the
    // cap has to hold either way.
    if (upload.bytes > MAX_CLIP_BYTES) return { ok: false, error: 'clip_too_large' };

    return transaction(this.#db, () => {
      const info = this.#q.insert.run(
        clean,
        Soundpad.emojiOf(emoji),
        fileHash,
        userId,
        this.#q.nextPosition.get().p,
        Date.now(),
      );
      // Referenced, so cache eviction and orphan cleanup both leave it alone.
      this.#files.retain(fileHash);
      return { ok: true, clip: this.#q.byId.get(Number(info.lastInsertRowid)) };
    });
  }

  remove(id) {
    const clip = this.#q.byId.get(id);
    if (!clip) return { ok: false, error: 'no_such_clip' };
    transaction(this.#db, () => {
      this.#q.remove.run(id);
      this.#files.release(clip.file_hash);
    });
    return { ok: true, clip };
  }

  /**
   * Put the clips in exactly this order.
   *
   * The whole list, for the same reason Channels.reorder takes the whole list:
   * two admins dragging at once cannot interleave into an order neither of
   * them chose.
   */
  reorder(ids) {
    const existing = this.list().map((c) => c.id);
    const wanted = [...new Set(ids.map((n) => Number(n)))];
    if (wanted.length !== existing.length || wanted.some((id) => !existing.includes(id))) {
      return { ok: false, error: 'bad_order' };
    }
    transaction(this.#db, () => {
      wanted.forEach((id, index) => this.#q.setPosition.run(index, id));
    });
    return { ok: true, clips: this.list() };
  }

  get(id) {
    return this.#q.byId.get(id) ?? null;
  }
}

export const publicClip = (c) => (c ? {
  id: c.id,
  name: c.name,
  emoji: c.emoji ?? null,
  hash: c.file_hash,
  uploader: c.uploader ?? null,
  createdAt: c.created_at,
} : null);
