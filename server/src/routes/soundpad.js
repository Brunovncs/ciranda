// The soundpad's clips: anybody signed in may list them, staff manage them.
// Playing one is over the socket (realtime.js), to whoever is in the channel.

import { publicClip } from '../soundpad.js';
import { requireLogin, requireStaff } from '../http/guards.js';
import { idParam, refuse } from '../http/respond.js';
import { EVENTS } from '../types.js';

/** What each refusal of a new clip is about, for its words. */
const ABOUT = { invalid_name: 'clip', no_such_upload: 'audio' };

/**
 * @param {import('express').Express} app
 * @param {object} deps  see createServer
 */
export function mountSoundpad(app, { soundpad, realtime }) {
  const announce = (clips = soundpad.list().map(publicClip)) => (
    realtime.broadcast({ type: EVENTS.soundpad, clips })
  );

  app.get('/api/soundpad', requireLogin, (_req, res) => {
    res.json({ clips: soundpad.list().map(publicClip) });
  });

  app.post('/api/soundpad', requireStaff, (req, res) => {
    const result = soundpad.add({
      name: req.body?.name,
      emoji: req.body?.emoji,
      fileHash: req.body?.hash,
      userId: req.user.id,
    });
    if (!result.ok) return refuse(res, result.error, { about: ABOUT[result.error] });
    announce();
    return res.status(201).json({ clip: publicClip(result.clip) });
  });

  // Before /api/soundpad/:id/delete only by habit -- they cannot collide, since
  // that one has a second path segment. The ordering rule still applies to the
  // next person who adds /api/soundpad/:id, so it stays up here.
  app.post('/api/soundpad/reorder', requireStaff, (req, res) => {
    const result = soundpad.reorder(Array.isArray(req.body?.ids) ? req.body.ids : []);
    if (!result.ok) return refuse(res, result.error, { about: 'clip' });
    const clips = result.clips.map(publicClip);
    announce(clips);
    return res.json({ clips });
  });

  app.post('/api/soundpad/:id/rename', requireStaff, (req, res) => {
    const result = soundpad.rename(idParam(req), req.body?.name, req.body?.emoji);
    if (!result.ok) return refuse(res, result.error, { status: 400, about: 'clip' });
    announce();
    return res.json({ clip: publicClip(result.clip) });
  });

  app.post('/api/soundpad/:id/delete', requireStaff, (req, res) => {
    const result = soundpad.remove(idParam(req));
    if (!result.ok) return refuse(res, result.error);
    announce();
    return res.json({ ok: true });
  });
}
