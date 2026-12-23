// The way in: the little that may be asked before the door password, the
// door itself, and who a request is from once it is through.

import { signalingBase } from '../config.js';
import { claimedMediaKeyAccount, verifyMediaKey } from '../media-keys.js';
import { formatWait, refuse, tooMany } from '../http/respond.js';

/**
 * @param {import('express').Express} app
 * @param {object} deps  see createServer
 */
export function mountDoor(app, {
  serverSettings, limiter, monitor, rooms, accounts, mediaKeySecret, sendUpload, warnQuietly,
}) {
  /**
   * Gate for everything except /api/health.
   *
   * On an open server this is a no-op, so the un-passworded deployment keeps
   * exactly the behaviour it had. The password may arrive as a header or in the
   * JSON body; the header is what the client uses, the body form is there so the
   * endpoint can be exercised with curl.
   */
  function requirePassword(req, res, next) {
    if (!serverSettings.passwordRequired) return next();
    // Its token was the owner's to give, and the gate has already held it to what it may ask.
    if (req.agent) return next();

    const key = req.ip ?? 'unknown';
    const gate = limiter.check(key);
    if (!gate.allowed) return tooMany(res, gate, 'locked_out');

    const offered = req.get('x-harmony-password') ?? req.body?.password;

    // Offering nothing is not a guess, and must not burn an attempt. The client
    // asks for the stream list as soon as it opens, before the user has typed
    // anything -- counting that would let someone lock themselves out of their
    // own server in three refreshes without ever getting a password wrong.
    if (!offered) return refuse(res, 'password_required');

    if (serverSettings.matches(offered)) {
      limiter.succeed(key);
      return next();
    }

    const result = limiter.fail(key);
    warnQuietly(
      'door',
      `[auth] wrong password from ${key}` +
        (result.locked ? ` -- locked out for ${formatWait(result.retryAfterSec)}` : ''),
    );
    if (result.locked) return tooMany(res, result, 'locked_out');
    return refuse(res, 'bad_password', { attemptsLeft: result.attemptsLeft });
  }

  /**
   * Deliberately outside the password gate: the client has to be able to ask
   * "does this server want a password?" before it can sensibly prompt for one.
   * It gives away nothing but that answer until the caller authenticates.
   */
  app.get('/api/health', (req, res) => {
    // Checking the password here used to be free: no rate limiting, so
    // `authenticated` flipped to true on a correct guess without ever burning an
    // attempt -- an unmetered oracle sitting next to a metered one. Offering
    // nothing is still free, because the client probes this endpoint before the
    // user has typed anything.
    let authed = !serverSettings.passwordRequired;
    if (serverSettings.passwordRequired) {
      const offered = req.get('x-harmony-password');
      const key = req.ip ?? 'unknown';
      const gate = limiter.check(key);
      if (offered && !gate.allowed) return tooMany(res, gate, 'locked_out');
      if (offered) {
        authed = serverSettings.matches(offered);
        if (authed) limiter.succeed(key);
        else limiter.fail(key);
      }
    }
    return res.json({
      ok: monitor.reachable,
      mediamtx: monitor.reachable ? 'up' : 'down',
      passwordRequired: serverSettings.passwordRequired,
      authenticated: authed,
      // `inbox`: GET /api/inbox and `scope: 'private'` sockets, so a client can
      // keep this server's private messages in the background cheaply.
      // `mentions`: a `private` socket also hears the mentions that call you.
      // `activity`: `presence:activity` and the `activity` broadcast (what people play).
      // `name-fx`: POST /api/accounts/name-fx. `name-styles`: it also takes the theme
      // styles in NAME_FX (vicecity…). `retro`: GET /api/retro/:year.
      // `agents`: the owner's list of them, /api/agents.
      features: ['inbox', 'replies', 'edit-history', 'ink', 'dm-clear', 'mentions', 'activity', 'name-fx', 'name-styles', 'retro', 'typing', 'agents'],
      ...(authed
        ? {
            name: serverSettings.name,
            // The picture's hash, downloadable from /api/server/icon/:hash (or
            // /api/server/logo) without an account. Under the Electron line's
            // name only: native clients from 4.0.8 read `logo` as `iconHash` and
            // refuse a reply that carries both. See publicView.
            logo: serverSettings.iconHash,
            signalingBase: signalingBase(req.headers.host),
            liveStreams: rooms.listLive().length,
            // Lets the client show "create the first account" rather than a
            // login form on a brand new server.
            hasAccounts: !accounts.isEmpty,
            needsOwner: !accounts.hasOwner,
          }
        : {}),
    });
  });

  /**
   * A stored file, by media key rather than by headers.
   *
   * For clients that load uploads straight into <img>/<video>/<audio> -- the
   * browser and Android builds -- which cannot attach the door password or a
   * session token to those requests. The key stands in for both: it is only
   * issued behind the door and a login (GET /api/media-key), and it names the
   * account, which must still exist. Registered BEFORE the door on purpose;
   * the key is what was checked at the door. See media-keys.js.
   *
   * It opens what /api/uploads opens -- sendUpload is shared -- so a private
   * conversation's sealed file is not here either.
   */
  app.get('/api/media/:hash', (req, res, next) => {
    const user = accounts.byId(claimedMediaKeyAccount(req.query.k));
    if (!user || user.banned_at != null || verifyMediaKey(mediaKeySecret(user), req.query.k) !== user.id) {
      return refuse(res, 'bad_media_key');
    }
    return sendUpload(req, res, next, { scope: 'private' });
  });

  app.use('/api', requirePassword);

  /**
   * Resolve `Authorization: Bearer <token>` to req.user, or leave it undefined.
   *
   * Never rejects on its own -- plenty of routes are usable logged out, and the
   * ones that are not say so themselves (http/guards.js). That keeps "who may
   * do this" next to the thing being done rather than in a middleware chain.
   *
   * These sit BEHIND the shared password: it is still the door, accounts are
   * the rooms. A stranger cannot reach any of this, let alone enumerate
   * nicknames.
   */
  app.use('/api', (req, _res, next) => {
    const header = req.get('authorization') ?? '';
    const token = header.startsWith('Bearer ') ? header.slice(7) : null;
    if (token) {
      const user = accounts.resolveSession(token);
      if (user) {
        req.user = user;
        req.sessionToken = token;
      }
    }
    next();
  });
}
