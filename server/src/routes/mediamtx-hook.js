// The MediaMTX auth hook.
//
// MediaMTX POSTs { user, password, token, ip, action, path, protocol, id,
// query, userAgent } and reads only the status code: 2xx allows, anything else
// denies.

import { secretsMatch } from '../auth.js';
import { Calls } from '../calls.js';
import { MEDIA_KINDS, TOKEN_FLAGS, parseCallPath, parseChannelPath, readChannelToken } from '../channels.js';
import { normalizePath } from '../rooms.js';

/**
 * @param {import('express').Express} app
 * @param {object} deps  see createServer
 */
export function mountMediaMtxHook(app, {
  config, accounts, channels, voice, calls, rooms, mediaSecret, warnQuietly,
}) {
  /** The account exists and is not banned. */
  function accountInGoodStanding(userId) {
    const user = accounts.byId(userId);
    return Boolean(user) && user.banned_at == null;
  }

  /**
   * Whether this person may be in this channel now: as the join decides it,
   * asked again for every session MediaMTX opens.
   */
  function mayEnterChannel(channelId, userId) {
    const channel = channels.get(channelId);
    if (!channel || !accountInGoodStanding(userId)) return false;
    return channels.mayRead(channel, userId);
  }

  app.post('/mediamtx/auth', (req, res) => {
    const { action, path, query } = req.body ?? {};

    // api / metrics / pprof are already excluded in mediamtx.yml, but MediaMTX
    // will ask if that config is ever edited. Loopback only.
    if (action === 'api' || action === 'metrics' || action === 'pprof') {
      return res.sendStatus(204);
    }

    /**
     * CHANNEL PATHS ARE HANDLED FIRST, AND THAT ORDERING IS SECURITY-CRITICAL.
     *
     * Two things below this point would otherwise defeat channel passwords
     * entirely:
     *
     *   1. the legacy read branch accepts the single process-wide `mediaToken`,
     *      which every client gets just for knowing the server password -- so a
     *      legacy client could listen to a password-protected voice channel;
     *   2. the open-server shortcut (`if (!config.mediaToken) return 204`) lets
     *      ANY read through on a server with no HARMONY_PASSWORD -- so a channel
     *      password would mean nothing at all there.
     *
     * Neither is a bug in those branches; they are correct for the flat username
     * namespace. They are simply the wrong answer for `vc-...`, and the only
     * thing keeping them from being asked is this early return. Do not "simplify"
     * it downwards.
     */
    const channelTarget = parseChannelPath(path);
    if (channelTarget) {
      const token = new URLSearchParams(query ?? '').get('token');
      const claim = readChannelToken(mediaSecret, token);

      if (!claim || claim.cid !== channelTarget.cid || claim.flags !== TOKEN_FLAGS.channel) {
        warnQuietly('auth', `[auth] channel ${action} REJECTED for "${path}" (bad or expired token)`);
        return res.sendStatus(401);
      }

      /*
       * Still theirs, and still allowed in. The token says who it was issued
       * to and which slot; the slot must still be held by that person -- a slot
       * goes to the next person to join once its holder leaves -- and the
       * channel must still let them in: not banned, and holding a grant if it
       * has a password. Without this a token outlived everything that should
       * have ended it by up to its ten minutes. Live presence is consulted
       * here, which a restart empties; every client rejoins after one anyway,
       * and gets new tokens when it does.
       */
      const holder = voice.slot(claim.cid, claim.mid);
      if (holder?.userId !== claim.uid || !mayEnterChannel(claim.cid, claim.uid)) {
        warnQuietly('auth', `[auth] channel ${action} REJECTED for "${path}" (no longer in the channel)`);
        return res.sendStatus(401);
      }

      if (action === 'read' || action === 'playback') {
        // Membership of the channel is the whole check: any member may watch any
        // other member.
        return res.sendStatus(204);
      }

      if (action === 'publish') {
        // Publishing additionally requires the SLOT to match, or one member
        // could publish into another member's path.
        if (claim.mid !== channelTarget.mid) {
          warnQuietly('auth', `[auth] channel publish REJECTED for "${path}" (slot mismatch)`);
          return res.sendStatus(401);
        }
        // The enforcing half of force-mute. The Phase 0 spike showed that
        // kicking the live session alone does nothing lasting -- the path is
        // immediately re-publishable -- so this refusal is what makes a mute
        // stick across the reconnect that follows.
        if (channelTarget.kind === MEDIA_KINDS.voice
            && voice.isForceMuted(channelTarget.cid, channelTarget.mid)) {
          warnQuietly('auth', `[auth] channel publish REFUSED for "${path}" (force-muted)`);
          return res.sendStatus(401);
        }
        return res.sendStatus(204);
      }

      return res.sendStatus(401);
    }

    /*
     * A private call's paths. Same token format and secret as a channel's, told
     * apart by the flag: a token minted for channel 5 must not open call 5.
     * Only the call's two people are ever issued one, and the frames inside are
     * sealed end to end anyway -- this keeps strangers off the relay, it is not
     * what keeps the call private.
     */
    const callTarget = parseCallPath(path);
    if (callTarget) {
      const token = new URLSearchParams(query ?? '').get('token');
      const claim = readChannelToken(mediaSecret, token);
      if (!claim || claim.cid !== callTarget.conversationId || claim.flags !== TOKEN_FLAGS.call) {
        warnQuietly('auth', `[auth] call ${action} REJECTED for "${path}" (bad or expired token)`);
        return res.sendStatus(401);
      }
      // The same rule as a channel's: the slot still theirs, the call still
      // going, and the account not banned since.
      const call = calls.get(claim.cid);
      const holder = calls.voice.slot(claim.cid, claim.mid);
      if (!call || !Calls.isParty(call, claim.uid) || holder?.userId !== claim.uid || !accountInGoodStanding(claim.uid)) {
        warnQuietly('auth', `[auth] call ${action} REJECTED for "${path}" (no longer in the call)`);
        return res.sendStatus(401);
      }
      if (action === 'read' || action === 'playback') return res.sendStatus(204);
      if (action === 'publish' && claim.mid === callTarget.mid) return res.sendStatus(204);
      warnQuietly('auth', `[auth] call ${action} REJECTED for "${path}" (slot mismatch)`);
      return res.sendStatus(401);
    }

    // normalizePath, NOT normalizeUsername: `bob-cam` is a system path that is
    // refused as user input but is legitimate here. Using the user-input
    // validator in the auth hook is what would make the two namespaces collide.
    const username = normalizePath(path);
    if (!username) return res.sendStatus(401);

    // On an open server, watching is open to anyone who knows the name -- that is
    // the design. With a password configured it must not be: MediaMTX listens on
    // its own port, so a reader who never touched the control server would other-
    // wise walk straight past the password. The watch URLs handed out by
    // /api/streams carry the token that proves the holder got them from us.
    if (action === 'read' || action === 'playback') {
      if (!config.mediaToken) return res.sendStatus(204);
      const token = new URLSearchParams(query ?? '').get('token');
      if (secretsMatch(token, config.mediaToken)) return res.sendStatus(204);
      warnQuietly('auth', `[auth] read REJECTED for "${username}" (missing or stale watch token)`);
      return res.sendStatus(401);
    }

    if (action === 'publish') {
      // MediaMTX forwards the raw query string from the WHIP URL.
      const token = new URLSearchParams(query ?? '').get('token');
      if (rooms.mayPublish(username, token)) {
        console.log(`[auth] publish accepted for "${username}"`);
        return res.sendStatus(204);
      }
      warnQuietly('auth', `[auth] publish REJECTED for "${username}" (bad or expired token)`);
      return res.sendStatus(401);
    }

    return res.sendStatus(401);
  });
}
