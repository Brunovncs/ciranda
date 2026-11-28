// Custom emoji.
//
// Any member may add one; the uploader or an admin may remove it. See the
// Emojis class for why this is looser than the soundpad.

import { isStaff } from '../accounts.js';
import { publicEmoji } from '../emojis.js';
import { requireLogin } from '../http/guards.js';
import { idParam, refuse } from '../http/respond.js';
import { EVENTS } from '../types.js';

/** What each refusal of a new emoji is about, for its words. */
const ABOUT = { invalid_name: 'emoji', no_such_upload: 'picture', not_an_image: 'A custom emoji' };

/**
 * @param {import('express').Express} app
 * @param {object} deps  see createServer
 */
export function mountEmoji(app, { emojis, realtime }) {
  const announce = () => realtime.broadcast({ type: EVENTS.emojis, emojis: emojis.list().map(publicEmoji) });

  app.get('/api/emojis', requireLogin, (_req, res) => {
    res.json({ emojis: emojis.list().map(publicEmoji) });
  });

  app.post('/api/emojis', requireLogin, (req, res) => {
    const result = emojis.add({
      name: req.body?.name,
      fileHash: req.body?.hash,
      userId: req.user.id,
    });
    if (!result.ok) return refuse(res, result.error, { about: ABOUT[result.error] });
    announce();
    return res.status(201).json({ emoji: publicEmoji(result.emoji) });
  });

  app.post('/api/emojis/:id/delete', requireLogin, (req, res) => {
    const id = idParam(req);

    // Checked before removing, for the same reason deleting a message is.
    const existing = emojis.get(id);
    if (!existing) return refuse(res, 'no_such_emoji');
    if (existing.uploaded_by !== req.user.id && !isStaff(req.user)) {
      return refuse(res, 'forbidden', { message: 'Not yours to remove.' });
    }

    const result = emojis.remove(id);
    if (!result.ok) return refuse(res, result.error);
    announce();
    return res.json({ ok: true });
  });
}
