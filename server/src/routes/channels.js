// Channels and the groups they sit in: the sidebar, and what staff do to it.

import { ROLE } from '../accounts.js';
import { channelPath, publicChannel, publicGroup } from '../channels.js';
import { requireLogin, requireStaff } from '../http/guards.js';
import { idParam, refuse } from '../http/respond.js';
import { EVENTS } from '../types.js';

/**
 * @param {import('express').Express} app
 * @param {object} deps  see createServer
 */
export function mountChannels(app, { channels, voice, monitor, realtime }) {
  app.get('/api/channels', requireLogin, (req, res) => {
    // One query for every grant this person holds, not one per channel.
    const granted = channels.grantedTo(req.user.id);
    res.json({
      channels: channels.list().map((c) => ({
        ...publicChannel(c),
        // So the client can show "you will not be asked again" rather than a
        // padlock on a channel this person already unlocked.
        unlocked: !c.password_hash || granted.has(c.id),
      })),
      groups: channels.groups().map(publicGroup),
      occupancy: voice.occupancy(),
      // Derived from open sockets, never stored: with no sockets nobody is online.
      online: realtime.onlineUserIds(),
      // Same payload the WebSocket hello carries, so the read-only fallback
      // path the client uses when the socket is down shows the same sidebar.
      rosters: voice.allRosters(),
    });
  });

  app.post('/api/channels', requireStaff, async (req, res) => {
    const result = await channels.create({
      kind: req.body?.kind,
      name: req.body?.name,
      password: req.body?.password,
    });
    if (!result.ok) return refuse(res, result.error, { about: 'channel' });
    realtime.broadcastChannels();
    return res.status(201).json({ channel: publicChannel(result.channel) });
  });

  // Registered BEFORE /api/channels/:id on purpose. Express matches routes in
  // registration order, so with these the other way round a POST to
  // /api/channels/reorder is matched by /:id with id="reorder", parsed as NaN,
  // and answered "no such channel" -- a 400 that looks like a validation bug and
  // is really a routing one.
  app.post('/api/channels/groups', requireStaff, (req, res) => {
    const result = channels.createGroup(req.body?.name);
    if (!result.ok) return refuse(res, result.error, { about: 'group' });
    realtime.broadcastChannels();
    return res.status(201).json({ group: publicGroup(result.group) });
  });

  app.post('/api/channels/groups/:id', requireStaff, (req, res) => {
    const result = channels.renameGroup(idParam(req), req.body?.name);
    if (!result.ok) return refuse(res, result.error, { about: 'group' });
    realtime.broadcastChannels();
    return res.json({ group: publicGroup(result.group) });
  });

  /**
   * Delete a group. Its channels survive, ungrouped.
   *
   * The schema's ON DELETE SET NULL does that, and it is deliberate: a group
   * is a folder for the sidebar, not something that owns what is inside it.
   * Deleting it must not take a year of chat with it.
   */
  app.post('/api/channels/groups/:id/delete', requireStaff, (req, res) => {
    const result = channels.removeGroup(idParam(req));
    if (!result.ok) return refuse(res, result.error);
    realtime.broadcastChannels();
    return res.json({ ok: true });
  });

  /** The whole sidebar after a drag: see Channels.arrange. */
  app.post('/api/channels/arrange', requireStaff, (req, res) => {
    const result = channels.arrange({
      groups: req.body?.groups,
      channels: req.body?.channels,
    });
    // Either is something that went while this was being dragged: a 400, so
    // the client refreshes and tries again.
    if (!result.ok) return refuse(res, result.error, { status: 400 });
    realtime.broadcastChannels();
    return res.json({
      channels: result.channels.map(publicChannel),
      groups: result.groups.map(publicGroup),
    });
  });

  app.post('/api/channels/reorder', requireStaff, (req, res) => {
    const result = channels.reorder(Array.isArray(req.body?.ids) ? req.body.ids : []);
    if (!result.ok) return refuse(res, result.error, { about: 'channel' });
    realtime.broadcastChannels();
    return res.json({ channels: result.channels.map(publicChannel) });
  });

  app.post('/api/channels/:id', requireStaff, async (req, res) => {
    const id = idParam(req);
    const micLocked = req.body?.micLocked;
    // The rest of the channel is any admin's to edit; the lock is the owner's,
    // since it is the owner it leaves speaking.
    if (micLocked !== undefined && req.user.role !== ROLE.owner) {
      return refuse(res, 'owner_only', { message: 'Only the owner can lock the microphones in a channel.' });
    }
    const result = await channels.update(id, {
      ...(req.body?.name !== undefined ? { name: req.body.name } : {}),
      ...(req.body?.password !== undefined ? { password: req.body.password } : {}),
      ...(micLocked !== undefined ? { micLocked: Boolean(micLocked) } : {}),
    });
    if (!result.ok) return refuse(res, result.error, { status: 400, about: 'channel' });
    /*
     * A new password changes who may come in, not who is already in the room:
     * the people in it, and the admin who set it, keep their places. Without
     * their grants back the auth hook -- which asks for a grant on every new
     * session -- would leave them sitting in the channel unable to hear
     * anybody who starts a camera from here on.
     */
    if (typeof req.body?.password === 'string' && req.body.password) {
      for (const userId of new Set([req.user.id, ...voice.roster(id).map((m) => m.userId)])) {
        channels.grant(id, userId);
      }
    }
    realtime.broadcastChannels();
    if (micLocked !== undefined) {
      // Same order as a force-mute, for the same reason: the roster tells the
      // people being silenced before the kick drops their session, or they
      // would read it as a network error. The auth hook is what keeps them
      // silent after that -- the kick only ends what is already in flight.
      realtime.broadcastRoster(id);
      if (micLocked) {
        await Promise.all(voice.roster(id)
          .filter((m) => m.micLocked)
          .map((m) => monitor.kickPath(channelPath(id, m.mid, 'voice'))));
      }
    }
    return res.json({ channel: publicChannel(result.channel) });
  });

  app.post('/api/channels/:id/delete', requireStaff, (req, res) => {
    const id = idParam(req);
    const result = channels.remove(id);
    if (!result.ok) return refuse(res, result.error);
    // Anyone sitting in it has nowhere to be any more. Left in the room, they'd
    // keep getting media tokens for it, and a new channel can be given the same
    // id: they'd be in that one, password or not.
    const evicted = voice.closeRoom(id);
    realtime.toUsers(evicted.map((m) => m.userId), {
      type: EVENTS.voiceMoved, channelId: null, by: req.user.nickname,
    });
    for (const { mid } of evicted) monitor.kickPath(channelPath(id, mid, 'voice')).catch(() => {});
    // An empty roster, so nobody is still shown in a channel that's gone.
    realtime.broadcastRoster(id);
    realtime.broadcastChannels();
    return res.json({ ok: true });
  });
}
