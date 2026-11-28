// The server itself -- its name, door, picture and limits -- and the flat
// stream namespace from before channels: who is live, and claiming a name to
// stream under.

import { ROLE } from '../accounts.js';
import { iceServers, signalingBase, whepUrl, whipUrl } from '../config.js';
import { DEFAULT_FILE_BYTES, MAX_FILE_LIMIT, MIN_FILE_LIMIT, imageUploadProblem } from '../file-store.js';
import { requireLogin, requireRole, requireStaff } from '../http/guards.js';
import { LOGIN_REQUIRED, refuse, sendStored } from '../http/respond.js';
import { normalizeUsername } from '../rooms.js';
import { EVENTS } from '../types.js';

/**
 * @param {import('express').Express} app
 * @param {object} deps  see createServer
 */
export function mountServer(app, {
  config, accounts, files, serverSettings, music, monitor, rooms, realtime, serverView, followDoor,
}) {
  app.get('/api/server', requireLogin, (_req, res) => {
    res.json({ server: serverView() });
  });

  /**
   * Rename the server, change the key to its front door, or set its picture.
   *
   * Owner only. `password` is applied only when the field is present at all,
   * so renaming cannot clear the password by omission -- and an empty string
   * IS a value here, meaning "take the door off", which is why the two cases
   * have to be told apart rather than both treated as falsy. `iconHash` works
   * the same way: absent leaves the picture, null removes it. `logo` is the
   * same field under the name the other clients send. The native client sends
   * both, to work against either line's server, so they are ONE field: with
   * `iconHash` present `logo` is not looked at, and the upload is retained
   * and released once.
   *
   * The picture is checked before anything is applied, so a bad hash does not
   * leave a half-made change behind. Its references are juggled as an avatar's
   * are: the new one retained before the old one is released.
   *
   * `maxFileBytes` is the largest file anybody may send, null for the default.
   * It is not checked against the disk: the disk changes, and the floor in
   * FileStore#room is what keeps the server running when it fills.
   */
  app.post('/api/server', requireRole(ROLE.owner), (req, res) => {
    const icon = req.body?.iconHash !== undefined ? req.body.iconHash : req.body?.logo;
    if (icon !== undefined && icon !== null) {
      const problem = imageUploadProblem(files, String(icon), { tooLarge: 'picture_too_large' });
      if (problem) return refuse(res, problem.error, { about: problem.about });
    }
    const rawLimit = req.body?.maxFileBytes;
    const limit = rawLimit === undefined || rawLimit === null ? rawLimit : Math.round(Number(rawLimit));
    if (typeof limit === 'number' && !(limit >= MIN_FILE_LIMIT && limit <= MAX_FILE_LIMIT)) {
      return refuse(res, 'bad_limit');
    }

    if (req.body?.name !== undefined) serverSettings.setName(req.body.name);
    if (typeof req.body?.password === 'string') {
      serverSettings.setPassword(req.body.password);
      followDoor();
    }
    if (icon !== undefined) {
      const hash = icon === null ? null : String(icon);
      if (hash) files.retain(hash);
      // Always the old one's reference back: re-setting the same picture took a
      // second one a moment ago, so the count still comes out at one.
      const previous = serverSettings.setIcon(hash);
      if (previous) files.release(previous);
    }
    if (limit !== undefined) {
      serverSettings.setMaxFileBytes(limit);
      files.maxFileBytes = serverSettings.maxFileBytes ?? DEFAULT_FILE_BYTES;
    }
    if (typeof req.body?.musicEnabled === 'boolean') {
      serverSettings.setMusicEnabled(req.body.musicEnabled);
      // Switched off, it is off now: every channel's music ends, and its files are let go of.
      if (!req.body.musicEnabled) music.stopAll();
    }

    const view = serverView();
    realtime.broadcast({ type: EVENTS.server, server: view });
    return res.json({ server: view });
  });

  /**
   * The server's picture, to anyone through the door, signed in or not.
   *
   * The sign-in screen and the server rail draw it before there is an account
   * to download with, which is why this is not /api/uploads. Only the hash the
   * server currently shows is served, so this cannot be used to read any other
   * upload without signing in. The door password still applies (this sits
   * behind requirePassword), exactly as the server's name does in /api/health.
   */
  app.get('/api/server/icon/:hash', (req, res, next) => {
    const hash = String(req.params.hash);
    if (!hash || hash !== serverSettings.iconHash) return refuse(res, 'no_such_file');
    return sendServerIcon(res, next, hash, 'no_such_file');
  });

  /**
   * The same picture with no hash in the path: whatever it is now, which is
   * how the Electron, browser and Android clients ask for it. X-Harmony-Hash
   * says which one it was, for a client that caches by hash.
   *
   * Not cached as immutable, unlike the hashed path: this URL stays put when
   * the picture changes, and a browser holding last year's copy for a year
   * would never see the new one. Revalidating costs a 304.
   */
  app.get('/api/server/logo', (_req, res, next) => {
    const hash = serverSettings.iconHash;
    if (!hash) return refuse(res, 'no_logo');
    res.set('X-Harmony-Hash', hash);
    return sendServerIcon(res, next, hash, 'no_logo', 'no-cache');
  });

  function sendServerIcon(res, next, hash, notFound, cache = 'public, max-age=31536000, immutable') {
    const info = files.fileInfo(hash);
    if (!info) return refuse(res, notFound);
    res.set('Content-Type', info.content_type);
    res.set('X-Content-Type-Options', 'nosniff');
    res.set('Content-Security-Policy', "default-src 'none'; sandbox");
    res.set('Cache-Control', cache);
    return sendStored(res, next, info.path, notFound);
  }

  /**
   * How much of the upload quota is used. The upload replies carry this too,
   * but somebody looking after the server should not have to upload a file to
   * find out. One SUM over the uploads table: cheap enough to ask for freely.
   */
  app.get('/api/server/storage', requireStaff, (_req, res) => {
    res.json({ usedBytes: files.usedBytes, quotaBytes: files.quotaBytes });
  });

  // -------------------------------------------------------------------------
  // The stream namespace
  // -------------------------------------------------------------------------

  /**
   * Everything needed to watch, without reserving anything.
   *
   * The mosaic opens several streams at once, and going through /api/session for
   * each would be a trap: a name that stops being live between the listing and
   * the call comes back as "free", and the viewer would silently claim someone
   * else's username. Watching is public, so the watch URL belongs here.
   */
  app.get('/api/streams', (req, res) => {
    const base = signalingBase(req.headers.host);
    res.json({
      streams: rooms.listLive().map((stream) => ({ ...stream, whepUrl: whepUrl(stream.username, base) })),
      iceServers: iceServers(),
    });
  });

  // The single entry point behind the username box. Always answers with a role.
  app.post('/api/session', (req, res) => {
    /**
     * Who is allowed to claim what.
     *
     * This endpoint used to let anyone past the door password claim any free
     * name. Once nicknames are permanent identities that is impersonation: log in
     * as `bob`, claim the stream name `alice`, and your screen share appears
     * under her name to everyone watching. So an authenticated caller streams
     * under their own nickname and the body's `username` is ignored outright.
     *
     * The anonymous path survives only while no account exists, so an existing
     * 1.0.0 deployment keeps working right up until someone registers. After
     * that, logging in is required -- leaving it open would leave the hole open.
     */
    /*
     * `kind: 'camera'` claims the caller's OWN derived webcam path.
     *
     * It has to be a flag rather than a username, for the same reason the body's
     * username is ignored above: letting the client name the path is exactly the
     * impersonation this endpoint was fixed to prevent. The `-cam` suffix is
     * appended here, server-side, from the authenticated nickname -- and
     * normalizeUsername refuses anything ending in `-cam` as INPUT, so the
     * namespace cannot be squatted.
     */
    const wantsCamera = req.body?.kind === 'camera';
    if (wantsCamera && !req.user) {
      return refuse(res, LOGIN_REQUIRED, { message: 'Sign in before starting your camera.' });
    }

    const username = req.user
      ? `${req.user.nickname}${wantsCamera ? '-cam' : ''}`
      : normalizeUsername(req.body?.username);

    if (!req.user && !accounts.isEmpty) {
      return refuse(res, LOGIN_REQUIRED, {
        message: 'This server has accounts. Log in to stream under your own name.',
      });
    }

    if (!username) return refuse(res, 'invalid_username');
    if (!monitor.reachable) return refuse(res, 'media_server_down');

    const result = rooms.claim(username, { token: req.body?.token, ip: req.ip });
    const base = signalingBase(req.headers.host);

    if (result.role === 'broadcaster') {
      return res.json({
        role: 'broadcaster',
        username,
        token: result.token,
        whipUrl: whipUrl(username, result.token, base),
        iceServers: iceServers(),
        heartbeatMs: Math.floor(config.claimTtlMs / 3),
      });
    }

    return res.json({
      role: 'viewer',
      username,
      pending: result.pending,
      whepUrl: whepUrl(username, base),
      iceServers: iceServers(),
    });
  });

  app.post('/api/session/heartbeat', (req, res) => {
    const username = normalizeUsername(req.body?.username);
    const ok = username && rooms.heartbeat(username, req.body?.token);
    res.status(ok ? 200 : 404).json({ ok: Boolean(ok), live: username ? rooms.isLive(username) : false });
  });

  app.post('/api/session/release', (req, res) => {
    const username = normalizeUsername(req.body?.username);
    const ok = username && rooms.release(username, req.body?.token);
    res.json({ ok: Boolean(ok) });
  });
}
