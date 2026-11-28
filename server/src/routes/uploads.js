// Uploads: a file in one request, or in pieces through an upload session,
// and serving one back.

import { CHUNK_BYTES } from '../upload-sessions.js';
import { MAX_UPLOAD_BYTES, isHash, mediaTypeOf } from '../file-store.js';
import { mintMediaKey } from '../media-keys.js';
import { requireLogin } from '../http/guards.js';
import { formatBytes, refuse, sendStored, tooMany } from '../http/respond.js';
import { Throttle } from '../throttle.js';

/**
 * The body of GET /api/uploads/:hash, and of GET /api/media/:hash.
 *
 * Always with the content type recorded at upload, never one the request
 * asks for, and always as an attachment-safe type: a file smuggled in as
 * image/png is served as image/png and cannot execute. X-Content-Type-Options
 * stops a browser sniffing its way to a different conclusion.
 *
 * `scope` is the Cache-Control audience. A media URL carries its key, and a
 * shared cache told to ignore query strings would hand the file to anybody
 * with the bare path -- so that one is `private`: the browser still keeps it.
 *
 * @param {import('../file-store.js').FileStore} files
 */
export function uploadSender(files) {
  return (req, res, next, { scope = 'public' } = {}) => {
    const hash = String(req.params.hash);
    if (!isHash(hash)) return refuse(res, 'bad_hash');

    // A private conversation's file is served by that conversation's own route,
    // to its two people; here it does not exist, whoever asks and whatever they know.
    const info = files.isSealed(hash) ? null : files.fileInfo(hash);
    if (!info) return refuse(res, 'no_such_file');

    res.set('Content-Type', info.content_type);
    res.set('X-Content-Type-Options', 'nosniff');
    res.set('Content-Security-Policy', "default-src 'none'; sandbox");
    // Content-addressed, so it can never change: cache it forever.
    res.set('Cache-Control', `${scope}, max-age=31536000, immutable`);
    return sendStored(res, next, info.path);
  };
}

/**
 * @param {import('express').Express} app
 * @param {object} deps  see createServer
 */
export function mountUploads(app, { accounts, files, uploads, sendUpload, mediaKeySecret }) {
  /**
   * Uploads per person: a burst for somebody adding a set of emoji or a few
   * screenshots, then one every five seconds. Each can be 25 MB written to an
   * SD card, and the quota only stops the disk filling, not the churn.
   *
   * A piece of a big file spends its share of a token: its size over the
   * one-request cap, so a file in pieces costs about what the same bytes would
   * as whole uploads -- 20 x 25 MB at once, then 5 MB a second -- and a 2 GB
   * file is paced rather than turned away.
   */
  const uploadThrottle = new Throttle({ burst: 20, perSecond: 0.2 });

  /** The throttle's answer as a 429, or null to go on. */
  function uploadGate(req, res, cost = 1) {
    const gate = uploadThrottle.take(req.user.id, cost);
    if (gate.allowed) return null;
    if (!req.complete) res.set('Connection', 'close');
    return tooMany(res, gate, 'slow_down', 'Too many uploads at once. Wait a moment and try again.');
  }

  /**
   * Why an upload was refused, as an HTTP answer. What the session-only
   * codes say is about the session; file_too_large says the owner's limit.
   */
  const refuseUpload = (res, result) => refuse(res, result.error, {
    about: result.error === 'file_too_large' ? files.maxFileBytes : 'session',
    ...(result.received !== undefined ? { received: result.received } : {}),
  });

  /** What a stored upload is answered with, however it arrived. */
  const uploadReply = (result) => ({
    hash: result.upload.hash,
    contentType: result.upload.content_type,
    bytes: result.upload.bytes,
    deduplicated: result.deduplicated,
    usedBytes: files.usedBytes,
    quotaBytes: files.quotaBytes,
  });

  /**
   * Upload a file: the raw bytes as the body, its type as Content-Type.
   *
   * Read as a stream into a file rather than through express.raw, which held
   * the whole body in memory and left hashing and writing it to a synchronous
   * call -- 25 MB of both with every other request waiting. See
   * FileStore.receive. The global JSON parser is content-type gated, so these
   * bodies pass through it untouched.
   *
   * A type off the allowlist is refused unread as `empty_file`, which is what
   * express.raw's type filter used to make of it.
   */
  app.post('/api/uploads', requireLogin, async (req, res) => {
    // A refusal before the body is all read hangs up after answering. Node
    // would otherwise read the rest to throw it away, and a body sent in
    // chunks has no length to stop at.
    const unread = () => { if (!req.complete) res.set('Connection', 'close'); };
    const unreadRefusal = (code, extra) => {
      unread();
      return refuse(res, code, extra);
    };
    const tooLarge = () => unreadRefusal('file_too_large', {
      message: files.requestLimit() < files.maxFileBytes
        ? `Files are limited to ${formatBytes(files.requestLimit())} in one request. `
          + 'Newer versions of Ciranda send bigger ones in pieces.'
        : `Files are limited to ${formatBytes(files.requestLimit())}.`,
    });

    if (uploadGate(req, res)) return undefined;

    const type = req.get('content-type')?.split(';')[0]?.trim().toLowerCase();
    if (!mediaTypeOf(type)) return unreadRefusal('empty_file');
    // Stored as it arrives, so a compressed body would be stored compressed.
    // No client sends one.
    if ((req.get('content-encoding') ?? 'identity').toLowerCase() !== 'identity') {
      return unreadRefusal('unsupported_encoding');
    }
    // Said up front by every client that knows the size, so it is refused
    // before a byte is read.
    if (Number(req.get('content-length')) > files.requestLimit()) return tooLarge();

    let result;
    try {
      result = await files.receive(req, type);
    } catch (err) {
      unread();
      throw err;
    }
    if (!result.ok) {
      if (result.error === 'aborted') return undefined;
      if (result.error === 'file_too_large') return tooLarge();
      unread();
      if (result.error === 'empty_file') return refuse(res, 'empty_file');
      return refuseUpload(res, result);
    }

    return res.status(201).json(uploadReply(result));
  });

  /*
   * Upload sessions: a file of any size up to the owner's limit, in pieces,
   * straight to disk. See upload-sessions.js for the shape and the reasons.
   *
   * Opening one spends a whole token of the upload throttle, as a POST to
   * /api/uploads does; each piece then spends its share by size.
   */
  app.post('/api/uploads/sessions', requireLogin, async (req, res) => {
    if (uploadGate(req, res)) return undefined;
    const result = await uploads.open({
      userId: req.user.id,
      size: Number(req.body?.size),
      contentType: req.body?.contentType,
    });
    if (!result.ok) return refuseUpload(res, result);
    return res.status(201).json({ id: result.id, chunkBytes: result.chunkBytes });
  });

  /*
   * One piece, at ?offset=. The raw body, unparsed: the JSON parser only reads
   * application/json, and a piece is sent as application/octet-stream. A
   * refusal before the piece is read hangs up after answering, as
   * /api/uploads does, rather than read 8 MB only to throw them away.
   */
  app.post('/api/uploads/sessions/:id/chunk', requireLogin, async (req, res) => {
    const declared = Number(req.get('content-length'));
    const cost = (Number.isFinite(declared) && declared > 0 ? declared : CHUNK_BYTES) / MAX_UPLOAD_BYTES;
    if (uploadGate(req, res, Math.min(1, cost))) return undefined;
    if ((req.get('content-encoding') ?? 'identity').toLowerCase() !== 'identity') {
      res.set('Connection', 'close');
      return refuse(res, 'unsupported_encoding');
    }
    const result = await uploads.append({
      id: String(req.params.id),
      userId: req.user.id,
      offset: Number(req.query.offset),
      body: req,
    });
    if (!result.ok) {
      if (result.error === 'aborted') return undefined;
      if (!req.complete) res.set('Connection', 'close');
      return refuseUpload(res, result);
    }
    return res.json({ received: result.received });
  });

  app.post('/api/uploads/sessions/:id/finish', requireLogin, async (req, res) => {
    const result = await uploads.finish({ id: String(req.params.id), userId: req.user.id });
    if (!result.ok) return refuseUpload(res, result);
    return res.status(201).json(uploadReply(result));
  });

  app.post('/api/uploads/sessions/:id/cancel', requireLogin, async (req, res) => {
    await uploads.cancel({ id: String(req.params.id), userId: req.user.id });
    return res.json({ ok: true });
  });

  /** Serve a stored file: see uploadSender. */
  app.get('/api/uploads/:hash', requireLogin, (req, res, next) => sendUpload(req, res, next));

  /** A key for loading uploads without headers. See GET /api/media/:hash. */
  app.get('/api/media-key', requireLogin, (req, res) => {
    // The full row: a session's row leaves the password hash out on purpose.
    res.json({ key: mintMediaKey(mediaKeySecret(accounts.byId(req.user.id)), req.user.id) });
  });
}
