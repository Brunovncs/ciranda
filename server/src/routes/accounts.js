// Accounts: signing up and in, your own profile, roles, removing somebody,
// and the year in review.

import { ROLE, claimOwner, normalizeNickname, publicUser, sessionHash } from '../accounts.js';
import { imageUploadProblem } from '../file-store.js';
import { requireLogin, requireRole } from '../http/guards.js';
import { formatWait, idParam, refuse, tooMany } from '../http/respond.js';
import { yearInReview } from '../retro.js';
import { Throttle } from '../throttle.js';

/**
 * The whole of deleting an account, answered on `res`. Shared by the owner's
 * route below and the host's in ops.js.
 *
 * @returns {(res: import('express').Response, id: number, by: string) => void}
 */
export function accountRemover({ accounts, calls, voice, realtime }) {
  return (res, id, by) => {
    const target = accounts.byId(id);
    if (!target) return refuse(res, 'no_such_user');

    const result = accounts.remove(id);
    if (!result.ok) return refuse(res, result.error);

    // Their sessions went with the row, so every later request fails -- but a
    // socket authenticates once and would go on receiving everything. A call
    // they were in ends too; its conversation went with them, so it leaves no line.
    calls.leaveUser(id);
    voice.forgetUser(id);
    realtime.kickUser(id);
    // Everything that named them is now wrong: the member list, every message
    // they wrote, every roster they were in.
    realtime.broadcastAccounts();
    realtime.broadcastPresence();
    console.warn(`[accounts] ${target.nickname} removed by ${by}, `
      + `${result.messages} messages deleted`);
    return res.json({ ok: true, messages: result.messages });
  };
}

/**
 * @param {import('express').Express} app
 * @param {object} deps  see createServer
 */
export function mountAccounts(app, {
  db, accounts, metaStore, files, loginLimiter, realtime, removeAccount,
}) {
  /**
   * Signing up and signing in, per address: each costs a scrypt, about 120 ms
   * of a Pi's CPU, whoever's name it is for. The lockout only counts
   * failures against one name; this is what stops one address spending the
   * server's CPU on a stream of new names, or of new accounts. A household
   * signing everybody in at once fits in the burst.
   */
  const accountThrottle = new Throttle({ burst: 30, perSecond: 1 / 6 });
  // The year in review counts every message of the year: cheap on a friends' server, not for free.
  const retroThrottle = new Throttle({ burst: 6, perSecond: 1 / 10 });

  /** The throttle's answer as a 429, or null to go on. */
  function accountGate(req, res) {
    const gate = accountThrottle.take(req.ip ?? 'unknown');
    if (gate.allowed) return null;
    return tooMany(res, gate, 'slow_down', `Too many attempts from here. Try again in ${formatWait(gate.retryAfterSec)}.`);
  }

  app.post('/api/accounts/register', async (req, res) => {
    if (accountGate(req, res)) return undefined;
    const result = await accounts.register(req.body?.nickname, req.body?.password);
    if (!result.ok) return refuse(res, result.error);

    // The owner key is offered at registration so claiming ownership is one step
    // rather than "register, then find the other box".
    const becameOwner = req.body?.ownerKey
      ? claimOwner(accounts, metaStore, result.user.id, req.body.ownerKey)
      : false;

    const user = accounts.find(result.user.nickname);
    const token = accounts.startSession(user.id);
    /*
     * Everybody else learns there is somebody new.
     *
     * The member list is drawn from the accounts each client already holds,
     * crossed with who is online -- so a new account appeared in nobody's
     * list until they restarted, even once its owner was online. user:updated
     * is what every client already handles by adding to that map; a new
     * account is just one nobody had yet.
     */
    return res.status(201).json({
      user: realtime.announceUser(user),
      token,
      ownerClaimed: becameOwner,
      // Tell them the key was wrong rather than silently making them a member.
      ownerKeyRejected: Boolean(req.body?.ownerKey) && !becameOwner,
    });
  });

  app.post('/api/accounts/login', async (req, res) => {
    // The account's own name is the key, as `verify` finds it: keyed on the text
    // as typed, "b ob" and "bo b" would each get fresh tries at bob. Names that
    // can't be an account share one key, so they can't grow the limiter either.
    const nickname = normalizeNickname(req.body?.nickname) ?? '';
    const ip = req.ip ?? 'unknown';
    const gate = loginLimiter.check(nickname, ip);
    if (!gate.allowed) return tooMany(res, gate, 'locked_out', undefined, { about: nickname });
    if (accountGate(req, res)) return undefined;

    const user = await accounts.verify(nickname, req.body?.password);
    if (!user) {
      const result = loginLimiter.fail(nickname, ip);
      if (result.locked) return tooMany(res, result, 'locked_out');
      // One message for "no such account" and "wrong password" -- the pair would
      // otherwise tell an attacker which nicknames exist.
      return refuse(res, 'bad_credentials', { attemptsLeft: result.attemptsLeft });
    }
    loginLimiter.succeed(nickname, ip);
    // Only after the right password, so this cannot be used to find out who
    // is banned.
    if (user.banned_at != null) return refuse(res, 'banned');

    const becameOwner = req.body?.ownerKey
      ? claimOwner(accounts, metaStore, user.id, req.body.ownerKey)
      : false;

    const token = accounts.startSession(user.id);
    return res.json({
      user: publicUser(accounts.find(user.nickname)),
      token,
      ownerClaimed: becameOwner,
      ownerKeyRejected: Boolean(req.body?.ownerKey) && !becameOwner,
    });
  });

  app.post('/api/accounts/logout', (req, res) => {
    if (req.sessionToken) {
      accounts.endSession(req.sessionToken);
      // Its sockets too: they authenticated once, at hello, and would go on
      // receiving private messages for a token that no longer exists.
      realtime.closeSession(sessionHash(req.sessionToken));
    }
    res.json({ ok: true });
  });

  app.get('/api/accounts/me', requireLogin, (req, res) => {
    res.json({ user: publicUser(req.user) });
  });

  /*
   * The current password is checked under the sign-in lockout, on the same
   * count: a session is not the password, and a stolen one must not become an
   * unmetered way of guessing it.
   */
  app.post('/api/accounts/password', requireLogin, async (req, res) => {
    const ip = req.ip ?? 'unknown';
    const gate = loginLimiter.check(req.user.nickname, ip);
    if (!gate.allowed) return tooMany(res, gate, 'locked_out');
    const ok = await accounts.verify(req.user.nickname, req.body?.current);
    if (!ok) {
      const result = loginLimiter.fail(req.user.nickname, ip);
      if (result.locked) return tooMany(res, result, 'locked_out');
      return refuse(res, 'bad_credentials', {
        message: 'Current password is wrong.', attemptsLeft: result.attemptsLeft,
      });
    }
    loginLimiter.succeed(req.user.nickname, ip);
    const result = await accounts.changePassword(req.user.id, req.body?.password);
    if (!result.ok) return refuse(res, result.error);
    // changePassword drops every session for this account, including this one.
    // Every socket goes with them -- a stolen session's above all -- except the
    // ones this session opened, which carry on under the session issued here.
    const token = accounts.startSession(req.user.id);
    realtime.closeOtherSessions(req.user.id, {
      keep: sessionHash(req.sessionToken), renamed: sessionHash(token),
    });
    return res.json({ ok: true, token });
  });

  /**
   * Set or clear your profile picture.
   *
   * Two steps on purpose: the picture is uploaded through /api/uploads like any
   * other file, and this only points the account at it. That means avatars
   * inherit the content-type allowlist, the disk quota and the content-addressed
   * storage for free, and two people who pick the same picture cost one copy.
   *
   * The reference juggling is the part that matters. An avatar nobody references
   * is an orphan the moment the next upload needs room, so the new file is
   * retained BEFORE the old one is released -- re-setting the same picture must
   * not momentarily drop it to zero. And the old one is ALWAYS released, the
   * same picture included: that took a second reference a moment ago, so the
   * count comes out at one, where skipping it gained one per re-set and the file
   * could never be evicted.
   */
  app.post('/api/accounts/avatar', requireLogin, (req, res) => {
    const hash = req.body?.hash == null ? null : String(req.body.hash);

    if (hash !== null) {
      const problem = imageUploadProblem(files, hash, { tooLarge: 'avatar_too_large', what: 'A profile picture' });
      if (problem) return refuse(res, problem.error, { about: problem.about });
      files.retain(hash);
    }

    const result = accounts.setAvatar(req.user.id, hash);
    if (!result.ok) {
      if (hash !== null) files.release(hash);
      return refuse(res, result.error);
    }
    if (result.previous) files.release(result.previous);

    // Everyone draws everyone else's picture, so everyone needs to know.
    return res.json({ user: realtime.announceUser(result.user) });
  });

  /**
   * Change your own display name.
   *
   * Your OWN: there is no id in the path. Renaming other people is not a
   * thing an admin needs to do, and leaving it out means there is no
   * permission check here to get wrong.
   */
  app.post('/api/accounts/display-name', requireLogin, (req, res) => {
    const result = accounts.setDisplayName(req.user.id, req.body?.displayName);
    if (!result.ok) return refuse(res, result.error, { status: 400 });
    return res.json({ user: realtime.announceUser(result.user) });
  });

  /**
   * The year in review (retro.js): the server's year and the asker's own. `tz` is the asker's
   * offset from UTC in minutes (what their clock is ahead), so days and hours are theirs.
   */
  app.get('/api/retro/:year', requireLogin, (req, res) => {
    const year = Number(req.params.year);
    const tzMinutes = Number(req.query.tz ?? 0);
    if (!Number.isInteger(year) || year < 2000 || year > 3000) return refuse(res, 'bad_year');
    if (!Number.isFinite(tzMinutes) || Math.abs(tzMinutes) > 14 * 60) return refuse(res, 'bad_tz');
    const gate = retroThrottle.take(String(req.user.id));
    if (!gate.allowed) return tooMany(res, gate);
    return res.json(yearInReview(db, { year, tzMinutes: Math.round(tzMinutes), userId: req.user.id }));
  });

  /** Your own name's effect: one of NAME_FX, or null for a plain name. */
  app.post('/api/accounts/name-fx', requireLogin, (req, res) => {
    const result = accounts.setNameFx(req.user.id, req.body?.nameFx ?? null);
    if (!result.ok) return refuse(res, result.error, { status: 400 });
    return res.json({ user: realtime.announceUser(result.user) });
  });

  /** Anyone logged in may see the roster; it is a friends' server, not a forum. */
  app.get('/api/accounts', requireLogin, (_req, res) => {
    res.json({ users: accounts.list().map((u) => publicUser(u)) });
  });

  /**
   * Change somebody's role.
   *
   * An admin may hand out admin, and that is all. Only the owner may take it
   * away, and only the owner may make another owner.
   *
   * The asymmetry is deliberate and is the usual shape for this: trusting
   * someone enough to let them in is a smaller decision than being able to
   * throw out the person who trusted you. With symmetric powers any two
   * admins can demote each other, and the first one to click wins -- which
   * turns a falling-out between friends into an irreversible race.
   *
   * Enforced here rather than by hiding the control, because the control
   * being hidden is a statement about one client's UI and this is a statement
   * about the server.
   */
  app.post('/api/accounts/:id/role', requireRole(ROLE.owner, ROLE.admin), (req, res) => {
    const id = idParam(req);
    const role = String(req.body?.role ?? '');

    if (req.user.role !== ROLE.owner) {
      const target = accounts.byId(id);
      if (!target) return refuse(res, 'no_such_user', { status: 400 });
      // Promotion only, to admin only, and only from member -- which also
      // stops an admin demoting themselves into a server with no admins.
      if (role !== ROLE.admin || target.role !== ROLE.member) {
        return refuse(res, 'owner_only', {
          message: 'Only the owner can remove an admin or appoint another owner.',
        });
      }
    }

    const result = accounts.setRole(id, role);
    if (!result.ok) return refuse(res, result.error, { status: 400 });
    return res.json({ user: realtime.announceUser(result.user) });
  });

  /**
   * Delete an account, and everything written under it.
   *
   * OWNER ONLY, and not even an admin. Granting admin is reversible and
   * force-muting somebody lasts until they are unmuted; this takes a person's
   * whole history off the server and there is no undo anywhere in the app.
   * The same reasoning already makes removing an admin owner-only.
   *
   * The owner cannot be deleted at all, including by themselves: a server
   * with no owner has no way back short of editing the database by hand.
   */
  app.post('/api/accounts/:id/delete', requireRole(ROLE.owner), (req, res) => (
    removeAccount(res, idParam(req), req.user.nickname)
  ));
}
