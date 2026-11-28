// Stored files: every upload, kept once by the hash of what is in it.
//
// Uploads are the first thing Harmony stores that grows without bound, and the
// README is explicit that "writing to disk is the one thing that would give the
// server a cost that scales". So the limits here are not defensive padding,
// they are the feature: a per-file cap, a content-type allowlist, and a total
// quota checked before anything is written. The reference host is a Pi with an
// SD card.
//
// What points at a file -- a message, an avatar, a soundpad clip, an emoji, a
// queued song -- lives elsewhere and holds a reference here (retain/release),
// and a file nobody references is the first thing evicted when room is short.

import { createHash, randomBytes } from 'node:crypto';
import {
  createWriteStream, mkdirSync, writeFileSync, renameSync, rmSync, unlinkSync, statSync, statfsSync,
} from 'node:fs';
import { unlink } from 'node:fs/promises';
import { join } from 'node:path';
import { Transform } from 'node:stream';
import { finished } from 'node:stream/promises';

/**
 * What may be uploaded, and what it is called in search.
 *
 * An allowlist rather than a blocklist, and the client's claimed type is not
 * trusted for anything but this check -- the file is served back with the type
 * recorded here, so an .html smuggled in as image/png would still be served as
 * an image and never execute.
 */
const ALLOWED_TYPES = new Map([
  ['image/png', 'image'],
  ['image/jpeg', 'image'],
  ['image/gif', 'image'],
  ['image/webp', 'image'],
  ['video/mp4', 'video'],
  ['video/webm', 'video'],
  ['audio/mpeg', 'audio'],
  ['audio/ogg', 'audio'],
  ['audio/wav', 'audio'],
  ['audio/webm', 'audio'],
  // AAC in MP4 (.m4a): what Cirandinha keeps a song as (music/ytdlp.js).
  ['audio/mp4', 'audio'],
  ['application/pdf', 'file'],
  ['text/plain', 'file'],
]);

export const mediaTypeOf = (contentType) => ALLOWED_TYPES.get(String(contentType).toLowerCase()) ?? null;
export const allowedTypes = () => [...ALLOWED_TYPES.keys()];

/**
 * What a private conversation's attachment is stored as.
 *
 * Deliberately NOT in the allowlist: it is opaque bytes sealed on the
 * client, so there is no content type to check and nothing a browser could
 * do with it. Being outside the list is also what keeps it in its lane --
 * mediaTypeOf() answers null, so it can never become an avatar, an emoji, a
 * clip or a channel attachment, and /api/uploads/:hash refuses to serve it.
 * Only the conversation it was sent in can.
 */
export const SEALED_TYPE = 'application/x-harmony-sealed';

/**
 * The most one request may carry: POST /api/uploads takes a file as a single
 * body, and a private conversation's file is sealed whole on the client, so
 * this stays small whatever the owner allows per file. Anything bigger goes
 * up in pieces, through an upload session (upload-sessions.js).
 */
export const MAX_UPLOAD_BYTES = 25 * 1024 * 1024;

/**
 * The largest file the owner may allow, and what a server allows until they
 * say otherwise. The default is the one-request cap, so a server behaves as
 * it always did until somebody decides its disk can take more. The same key
 * and range as the Electron line's servers.
 */
export const MAX_FILE_LIMIT = 2 * 1024 * 1024 * 1024;
export const MIN_FILE_LIMIT = 1024 * 1024;
export const DEFAULT_FILE_BYTES = MAX_UPLOAD_BYTES;

/**
 * A sealed file is the plaintext plus the client's framing: a version byte,
 * a 24-byte nonce and a 16-byte tag. The plaintext cap is the same as any
 * other one-request upload's, so this is that cap and the overhead, not a
 * bigger one.
 */
const SEALED_OVERHEAD = 64;
export const MAX_SEALED_BYTES = MAX_UPLOAD_BYTES + SEALED_OVERHEAD;

/**
 * Free disk never given to uploads, whatever the quota says.
 *
 * The quota is a number somebody typed into the environment, with no idea
 * what else shares the disk; this is the floor under it. Once the filesystem
 * is full every SQLite write throws, so uploads have to stop while there is
 * still room for the server itself to run.
 */
export const DISK_RESERVE_BYTES = 512 * 1024 * 1024;

/** Free space on the filesystem holding `dir`, or null where it cannot be asked. */
function freeBytesOn(dir) {
  try {
    const { bavail, bsize } = statfsSync(dir);
    return Number(bavail) * Number(bsize);
  } catch {
    return null;
  }
}

/**
 * Per-avatar ceiling.
 *
 * Refused rather than resized: resizing means an image library, and a library
 * is a dependency. The client downscales on a canvas before uploading, which
 * costs nothing and keeps the decision about quality on the machine that can
 * see the picture.
 */
export const MAX_AVATAR_BYTES = 256 * 1024;

/** A stored file's name as a request may carry it: a sha256 in hex, or nothing. */
export const isHash = (value) => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);

export class FileStore {
  #dir;
  #incoming;
  #maxBytes;
  #maxFileBytes = DEFAULT_FILE_BYTES;
  /** SUM(bytes) over uploads, kept here: only this class adds or deletes a row. */
  #used = 0;
  /** Bytes reserved by uploads still arriving. */
  #arriving = 0;
  #diskFree;
  #diskReserve;
  #q;

  /**
   * `diskFree` and `diskReserveBytes` are there for the tests, which cannot
   * fill a real disk to see the floor hold.
   */
  constructor(db, {
    dataDir, maxDiskBytes, diskReserveBytes = DISK_RESERVE_BYTES, diskFree = null,
  }) {
    this.#dir = join(dataDir, 'uploads');
    this.#maxBytes = maxDiskBytes;
    this.#diskReserve = diskReserveBytes;
    this.#diskFree = diskFree ?? (() => freeBytesOn(this.#dir));
    mkdirSync(this.#dir, { recursive: true });
    // Files still arriving. Inside uploads/ so moving one into place is a
    // rename on the same filesystem; anything here at startup is an upload
    // the last run never finished.
    this.#incoming = join(this.#dir, 'incoming');
    rmSync(this.#incoming, { recursive: true, force: true });
    mkdirSync(this.#incoming, { recursive: true });

    this.#q = {
      upload: db.prepare('SELECT * FROM uploads WHERE hash = ?'),
      insertUpload: db.prepare(
        'INSERT INTO uploads (hash, content_type, bytes, created_at, refs) VALUES (?, ?, ?, ?, 0) '
        + 'ON CONFLICT(hash) DO NOTHING',
      ),
      addRef: db.prepare('UPDATE uploads SET refs = refs + 1 WHERE hash = ?'),
      dropRef: db.prepare('UPDATE uploads SET refs = MAX(0, refs - 1) WHERE hash = ?'),
      totalBytes: db.prepare('SELECT COALESCE(SUM(bytes), 0) AS n FROM uploads'),
      orphans: db.prepare('SELECT hash, bytes FROM uploads WHERE refs <= 0 ORDER BY created_at LIMIT 200'),
      deleteUpload: db.prepare('DELETE FROM uploads WHERE hash = ?'),
    };
    this.#used = this.#q.totalBytes.get().n;
  }

  get usedBytes() {
    return this.#used;
  }

  get quotaBytes() {
    return this.#maxBytes;
  }

  /** Free space on the disk the uploads are on, or null where it cannot be asked. */
  get diskFreeBytes() {
    return this.#diskFree();
  }

  /** The largest file one upload may be: the owner's choice, from server settings. */
  get maxFileBytes() {
    return this.#maxFileBytes;
  }

  set maxFileBytes(bytes) {
    const n = Math.round(Number(bytes));
    this.#maxFileBytes = Number.isFinite(n) && n > 0 ? Math.min(MAX_FILE_LIMIT, n) : DEFAULT_FILE_BYTES;
  }

  /**
   * The most one request may carry: the one-request cap, or the owner's
   * per-file limit when that is lower. A sealed file has room for its framing.
   */
  requestLimit({ sealed = false } = {}) {
    const plain = Math.min(MAX_UPLOAD_BYTES, this.#maxFileBytes);
    return sealed ? plain + SEALED_OVERHEAD : plain;
  }

  /** Where files still arriving are written. Same filesystem as the store, so keeping one is a rename. */
  get incomingDir() {
    return this.#incoming;
  }

  /**
   * Hold room for `bytes` that have yet to arrive, against both the quota and
   * the free disk, so twenty uploads at once cannot each be told there is
   * room for theirs alone and between them fill the disk.
   *
   * @returns {{ok: true, release: () => void} | {ok: false, error: string}}
   *   `release` gives the room back; calling it twice gives it back once.
   */
  reserve(bytes) {
    const refused = this.#room(bytes);
    if (refused) return refused;
    this.#arriving += bytes;
    let held = true;
    return {
      ok: true,
      release: () => {
        if (held) this.#arriving -= bytes;
        held = false;
      },
    };
  }

  /**
   * Why `bytes` more cannot be let in on top of everything still arriving, or
   * null when they can. Unreferenced files are evicted, oldest first, when the
   * quota is what is short; nothing can be evicted to make the disk bigger.
   */
  #room(bytes) {
    const needed = this.#arriving + bytes;
    if (this.#used + needed > this.#maxBytes) {
      this.#evictOrphans(needed);
      if (this.#used + needed > this.#maxBytes) return { ok: false, error: 'server_full' };
    }
    if (!this.#diskHolds(needed)) return { ok: false, error: 'disk_full' };
    return null;
  }

  /**
   * Whether the disk can take `bytes` more and keep its reserve. Counts what
   * is arriving at its full size although some of it is already written --
   * cautious by at most the files in flight, which is the right side to err on.
   */
  #diskHolds(bytes) {
    const free = this.#diskFree();
    return free === null || free - bytes >= this.#diskReserve;
  }

  /** Sharded, so one directory never holds tens of thousands of entries. */
  pathFor(hash) {
    return join(this.#dir, hash.slice(0, 2), hash.slice(2, 4), hash);
  }

  /**
   * Store a file, keyed by the hash of its contents.
   *
   * Content addressing means uploading the same image twice costs nothing the
   * second time, and that a file's name can never collide with or escape into
   * another's -- the hash is the only thing that reaches the filesystem.
   *
   * `sealed` stores a private conversation's ciphertext: no type to check,
   * recorded as SEALED_TYPE, and the cap allows for the encryption's framing.
   *
   * @returns {{ok: true, upload: object} | {ok: false, error: string}}
   */
  store(buffer, contentType, { sealed = false } = {}) {
    if (!sealed && !mediaTypeOf(contentType)) return { ok: false, error: 'type_not_allowed' };
    if (!buffer?.length) return { ok: false, error: 'empty_file' };
    if (buffer.length > this.requestLimit({ sealed })) {
      return { ok: false, error: 'file_too_large' };
    }

    const hash = createHash('sha256').update(buffer).digest('hex');
    const refused = this.#admit(hash, buffer.length, sealed);
    if (refused) return refused;
    if (!this.#diskHolds(this.#arriving + buffer.length)) return { ok: false, error: 'disk_full' };

    // Write then rename, so a crash mid-write cannot leave a truncated file
    // sitting at the name its hash promises.
    const temp = join(this.#incoming, randomBytes(12).toString('hex'));
    writeFileSync(temp, buffer);
    return this.#keep(temp, hash, buffer.length, sealed ? SEALED_TYPE : contentType);
  }

  /**
   * store(), for a file still arriving: `source` is a readable stream, the
   * request itself. The bytes go to a file in uploads/incoming as they come
   * and the hash is taken on the way past, so neither 25 MB in memory nor a
   * synchronous write to the SD card holds up everybody else in the meantime.
   *
   * A file over the cap is refused the moment it gets there, not once it has
   * all been read. `source` is never destroyed: whoever passed it still has
   * an answer to give on the same connection.
   *
   * The quota is checked once the size is known, before the file is moved
   * into place. Until then it costs at most the per-request cap on disk, and
   * only while it arrives. The disk's floor is checked before a byte is
   * written, since by the time the size is known the bytes are already there.
   *
   * @returns {Promise<{ok: true, upload: object, deduplicated: boolean}
   *   | {ok: false, error: string}>} `aborted` when the sender went away.
   */
  async receive(source, contentType, { sealed = false } = {}) {
    if (!sealed && !mediaTypeOf(contentType)) return { ok: false, error: 'type_not_allowed' };
    const limit = this.requestLimit({ sealed });
    // What's still arriving counts against the room left, at the size it says
    // it is (or the cap): twenty uploads at once would otherwise fill the disk
    // with files the quota never saw, and a full disk stops SQLite too.
    const declared = Number(source.headers?.['content-length']);
    const room = this.reserve(Number.isFinite(declared) && declared > 0 && declared <= limit ? declared : limit);
    if (!room.ok) return room;
    try {
      return await this.#receive(source, contentType, sealed, limit);
    } finally {
      room.release();
    }
  }

  /**
   * Keep a file an upload session finished writing in incoming/ (see
   * upload-sessions.js), hashed as it arrived. The same door as every other
   * upload -- the type, the quota, and a hash already kept as the other kind
   * -- and then a rename into place. The file at `temp` is this function's
   * from here: kept, or deleted.
   */
  adopt(temp, { hash, bytes, contentType }) {
    const refused = mediaTypeOf(contentType) ? this.#admit(hash, bytes, false) : { ok: false, error: 'type_not_allowed' };
    if (refused) {
      try { unlinkSync(temp); } catch { /* already gone */ }
      return refused;
    }
    return this.#keep(temp, hash, bytes, contentType);
  }

  async #receive(source, contentType, sealed, limit) {
    const temp = join(this.#incoming, randomBytes(12).toString('hex'));
    const digest = createHash('sha256');
    let bytes = 0;
    let refusal = null;

    const meter = new Transform({
      transform(chunk, _encoding, done) {
        bytes += chunk.length;
        if (bytes > limit) {
          refusal = 'file_too_large';
          return done(new Error(refusal));
        }
        digest.update(chunk);
        return done(null, chunk);
      },
    });
    const file = createWriteStream(temp);
    meter.pipe(file);
    meter.on('error', (err) => file.destroy(err));
    // An ordinary pipe rather than stream.pipeline, which would destroy the
    // request -- and the socket with it -- on the first refusal.
    const gone = () => {
      if (!source.readableEnded) {
        refusal ??= 'aborted';
        meter.destroy(new Error(refusal));
      }
    };
    source.on('error', gone);
    source.on('close', gone);
    source.pipe(meter);

    try {
      await finished(file);
    } catch (err) {
      await unlink(temp).catch(() => {});
      if (refusal) {
        source.unpipe(meter);
        return { ok: false, error: refusal };
      }
      throw err;
    } finally {
      source.off('error', gone);
      source.off('close', gone);
    }

    if (bytes === 0) {
      await unlink(temp).catch(() => {});
      return { ok: false, error: 'empty_file' };
    }
    // From here to the row being written is synchronous on purpose, so two
    // uploads finishing together cannot both be let into the last of the quota.
    const hash = digest.digest('hex');
    const refused = this.#admit(hash, bytes, sealed);
    if (refused) {
      await unlink(temp).catch(() => {});
      return refused;
    }
    return this.#keep(temp, hash, bytes, sealed ? SEALED_TYPE : contentType);
  }

  /**
   * Why a file with this hash and size is not stored afresh: it already is
   * (which is a success), it is stored as the other kind, or there is no room.
   * Null when it should be.
   */
  #admit(hash, bytes, sealed) {
    const existing = this.#q.upload.get(hash);
    // A hash already stored as the other kind is refused rather than shared:
    // a sealed row must never be readable through the public route, nor a
    // public file be swept into a conversation's private ones. Sealed bytes
    // carry a random nonce, so this only ever happens on purpose.
    if (existing && (existing.content_type === SEALED_TYPE) !== sealed) {
      return { ok: false, error: 'type_not_allowed' };
    }
    if (existing) return { ok: true, upload: existing, deduplicated: true };

    // Checked BEFORE the file is kept, and it is not only about uploads: once
    // the filesystem is full every SQLite write throws too, so an unbounded
    // uploads directory does not degrade the server, it stops it.
    if (this.#used + bytes > this.#maxBytes) {
      this.#evictOrphans(bytes);
      if (this.#used + bytes > this.#maxBytes) return { ok: false, error: 'server_full' };
    }
    return null;
  }

  /** Move a finished file from incoming/ to the name its hash promises, and record it. */
  #keep(temp, hash, bytes, contentType) {
    const target = this.pathFor(hash);
    mkdirSync(join(target, '..'), { recursive: true });
    renameSync(temp, target);
    if (this.#q.insertUpload.run(hash, String(contentType).toLowerCase(), bytes, Date.now()).changes) {
      this.#used += bytes;
    }
    return { ok: true, upload: this.#q.upload.get(hash), deduplicated: false };
  }

  /** Whether a stored file is a private conversation's, and so not for the public routes. */
  isSealed(hash) {
    return this.#q.upload.get(hash)?.content_type === SEALED_TYPE;
  }

  /**
   * Delete unreferenced files until there is room, oldest first.
   *
   * The row goes first and the file only once it has. The other way round,
   * a row that would not go -- a message still naming the file although its
   * count says nobody does, which the foreign key refuses, or a full disk --
   * left a row promising a file that was no longer there.
   */
  #evictOrphans(needed) {
    for (const { hash, bytes } of this.#q.orphans.all()) {
      let dropped;
      try {
        dropped = this.#q.deleteUpload.run(hash).changes > 0;
      } catch (err) {
        console.warn(`[uploads] could not evict ${hash}: ${err.message}`);
        continue;
      }
      if (!dropped) continue;
      this.#used -= bytes;
      try {
        unlinkSync(this.pathFor(hash));
      } catch { /* already gone */ }
      if (this.#used + needed <= this.#maxBytes) return;
    }
  }

  /**
   * Take a reference on a stored file, so eviction leaves it alone.
   *
   * Public because messages are not the only thing that points at an upload:
   * avatars and soundpad clips do too, and each of those lives in its own
   * module. Reference counting in one place and the owners in another is how a
   * file somebody is still using gets swept.
   */
  retain(hash) {
    this.#q.addRef.run(hash);
  }

  /** Give one back. Dropping to zero makes the file eligible for eviction. */
  release(hash) {
    if (hash) this.#q.dropRef.run(hash);
  }

  /** The uploads row for a hash, or null. */
  row(hash) {
    return this.#q.upload.get(hash) ?? null;
  }

  /**
   * A stored file's row and where it is on disk, or null when there is no
   * row. Whether the file itself is still there is not asked: a server of
   * it answers that by trying (res.sendFile's 404), which is one stat
   * rather than two. Anything that has to know before it relies on the
   * file asks exists().
   */
  fileInfo(hash) {
    const row = this.#q.upload.get(hash);
    if (!row) return null;
    return { ...row, path: this.pathFor(hash) };
  }

  /** Whether a file is stored: its row, and the bytes its row promises. */
  exists(hash) {
    if (!hash || !this.#q.upload.get(hash)) return false;
    try {
      statSync(this.pathFor(hash));
      return true;
    } catch {
      return false;
    }
  }
}

/**
 * Why a stored file cannot be somebody's picture -- a profile picture, the
 * server's -- or null when it can. `{error, about}`, for refuse(): `tooLarge`
 * is the code a picture over the cap is refused with, and `what` is what it
 * was for, as a sentence starts ('A profile picture').
 *
 * The rules are an avatar's, size cap included, whatever the picture is
 * for: each is drawn as small, as often.
 */
export function imageUploadProblem(files, hash, { tooLarge, what = 'A picture' }) {
  if (!isHash(hash)) return { error: 'bad_hash' };
  const upload = files.exists(hash) ? files.row(hash) : null;
  if (!upload) return { error: 'no_such_upload', about: 'picture' };
  if (mediaTypeOf(upload.content_type) !== 'image') return { error: 'not_an_image', about: what };
  if (upload.bytes > MAX_AVATAR_BYTES) return { error: tooLarge };
  return null;
}
