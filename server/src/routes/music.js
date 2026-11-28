// Cirandinha's one HTTP route: what a link or some words are, to choose from.

import { classify } from '../music/classify.js';
import { MusicError } from '../music/ytdlp.js';
import { requireLogin } from '../http/guards.js';
import { knownError, refuse, tooMany } from '../http/respond.js';
import { Throttle } from '../throttle.js';

/**
 * @param {import('express').Express} app
 * @param {object} deps  see createServer
 */
export function mountMusic(app, { serverSettings, ytdlp, spotify, musicLibrary }) {
  const musicResolveThrottle = new Throttle({ burst: 12, perSecond: 0.5 });

  /**
   * What a link or some words in Cirandinha's box are: the tracks they name, to
   * choose from. Nothing is fetched or queued here (that is music:add, over the
   * socket, by somebody in the voice channel); this only looks, so anybody
   * signed in may.
   */
  app.post('/api/music/resolve', requireLogin, async (req, res) => {
    if (!serverSettings.musicEnabled || !ytdlp.available) return refuse(res, 'music_off');
    const gate = musicResolveThrottle.take(req.user.id);
    if (!gate.allowed) return tooMany(res, gate);

    const found = classify(req.body?.input);
    try {
      let items;
      let playlist = null;
      switch (found.kind) {
        case 'refused':
          return refuse(res, found.reason);
        case 'search':
          items = await ytdlp.search(found.query, 10);
          break;
        case 'youtube-video':
          items = [await ytdlp.video(found.id)];
          // A video opened from inside a playlist: the whole list is offered too.
          playlist = found.list;
          break;
        case 'youtube-playlist':
          items = await ytdlp.playlist(found.id, 100);
          break;
        case 'spotify-track':
        case 'spotify-album':
        case 'spotify-playlist':
          // What it lists; each song is looked for on YouTube later, when it is
          // about to play. No pictures: Spotify's are Spotify's.
          items = await spotify.tracksOf(found.kind.slice('spotify-'.length), found.id);
          break;
        default:
          return refuse(res, 'unsupported', { message: 'That is not something Cirandinha can play.' });
      }
      if (found.kind.startsWith('spotify-')) return res.json({ kind: found.kind, playlist: null, items });
      return res.json({ kind: found.kind, playlist, items: await musicLibrary.withThumbnails(items) });
    } catch (err) {
      if (!(err instanceof MusicError)) throw err;
      return refuse(res, err.code, knownError(err.code)
        ? { about: 'music' }
        : { status: 502, message: 'Could not look that up.' });
    }
  });
}
