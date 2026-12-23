// The server, put together: every service, the HTTP routes and the socket,
// built from a config and not yet listening. index.js listens and handles
// signals; everything else is here or in what this mounts.
//
// Two jobs, nothing more, at heart:
//   * /api/*          -- the client asks "is this username free?" and gets back
//                        either a publish token or a watch URL (and, since,
//                        everything accounts, channels and chat need).
//   * /mediamtx/auth  -- MediaMTX asks "may this connection publish/read?".
//
// No media touches this process.

import { createServer as createHttpServer } from 'node:http';
import { join } from 'node:path';
import express from 'express';

import { signalingBase, whepUrl } from './config.js';
import { AccountLockout, LoginLimiter, newMediaToken } from './auth.js';
import { Throttle } from './throttle.js';
import { MediaMtxMonitor } from './mediamtx-api.js';
import { Rooms } from './rooms.js';
import { ensureDataDir, openDatabase, meta } from './db.js';
import { Journal } from './journal.js';
import { ServerSettings } from './server-settings.js';
import { Accounts, ROLE, ensureOwnerToken } from './accounts.js';
import {
  Channels, VoiceRooms, callPath, channelPath, channelSecret, mintChannelToken, TOKEN_FLAGS,
} from './channels.js';
import { Realtime } from './realtime.js';
import { DirectMessages, publicConversation, publicDmMessage } from './dms.js';
import { mountDirectMessages } from './dm-routes.js';
import { mountOps } from './ops.js';
import { Calls } from './calls.js';
import { Chat } from './chat.js';
import { DEFAULT_FILE_BYTES, FileStore, MAX_FILE_LIMIT } from './file-store.js';
import { Soundpad } from './soundpad.js';
import { Emojis } from './emojis.js';
import { UploadSessions } from './upload-sessions.js';
import { YtDlp } from './music/ytdlp.js';
import { MusicLibrary } from './music/library.js';
import { Music } from './music/service.js';
import { Spotify } from './music/spotify.js';
import { EVENTS } from './types.js';
import { Agents } from './agents.js';
import { mountAgentGate, mountAgents } from './routes/agents.js';
import { mountDoor } from './routes/door.js';
import { accountRemover, mountAccounts } from './routes/accounts.js';
import { mountServer } from './routes/server.js';
import { mountChannels } from './routes/channels.js';
import { mountMessages } from './routes/messages.js';
import { mountUploads, uploadSender } from './routes/uploads.js';
import { mountEmoji } from './routes/emoji.js';
import { mountSoundpad } from './routes/soundpad.js';
import { mountMusic } from './routes/music.js';
import { mountMediaMtxHook } from './routes/mediamtx-hook.js';

/** How often idle sessions are swept. */
const SESSION_SWEEP_MS = 60 * 60 * 1000;

/**
 * Build the whole server from `config` (config.js's, or a test's).
 *
 * The HTTP server and the socket layer exist before any route does, so every
 * route is handed the one Realtime there is rather than asking "is it up
 * yet?" -- which is what a socket layer made after app.listen() used to
 * make them do.
 *
 * @param {typeof import('./config.js').config} config
 */
export function createServer(config) {
  const app = express();
  app.disable('x-powered-by');

  /**
   * Trust only a proxy on this machine -- Caddy, or a Cloudflare Tunnel connector.
   *
   * `true` would trust the whole X-Forwarded-For chain, and every entry in that
   * header except the one our own proxy appends is written by the client. With a
   * password to guess that is not academic: the rate limiter is keyed on the
   * address, so a spoofable address is a rate limiter that can be stepped around
   * by changing one header. 'loopback' makes Express walk back only through
   * proxies it actually trusts, landing on the address Caddy observed.
   */
  app.set('trust proxy', 'loopback');

  /*
   * Request bodies are small JSON everywhere except a private conversation's
   * routes, where a message arrives sealed: a 4000-character body that is all
   * emoji is 16 KB of UTF-8 before it is encrypted and base64'd. Those get a
   * bigger allowance -- still a ceiling, enforced again per field in dms.js --
   * and everything else keeps the tight one.
   */
  const smallJson = express.json({ limit: '16kb' });
  const sealedJson = express.json({ limit: '96kb' });
  app.use((req, res, next) => (req.path.startsWith('/api/dm') ? sealedJson : smallJson)(req, res, next));

  const server = createHttpServer(app);

  // ------------------------------------------------------------------ state

  const db = openDatabase({ dataDir: ensureDataDir(config.dataDir) });
  const metaStore = meta(db);
  const accounts = new Accounts(db);
  ensureOwnerToken(accounts, metaStore);

  const agents = new Agents(db, accounts);
  const channels = new Channels(db);
  // Hours in voice, games played and songs, for the year in review.
  const journal = new Journal(db);
  /*
   * A locked channel silences everyone but the owner. Admins included: the
   * lock is the owner's stage, and an admin who needs to speak can ask for it
   * to be lifted -- an exemption by role would quietly turn "only the owner"
   * into "only staff".
   */
  const voice = new VoiceRooms({
    micLocked: (channelId, userId) => Boolean(channels.get(channelId)?.mic_locked)
      && accounts.byId(userId)?.role !== ROLE.owner,
    onJoin: (channelId, userId) => journal.voiceJoined(channelId, userId),
    onLeave: (channelId, userId) => journal.voiceLeft(channelId, userId),
  });
  const mediaSecret = channelSecret(metaStore);
  const files = new FileStore(db, {
    dataDir: config.dataDir, maxDiskBytes: config.maxDiskBytes, diskReserveBytes: config.diskReserveBytes,
  });
  const chat = new Chat(db, files);
  const uploads = new UploadSessions(files);
  const soundpad = new Soundpad(db, files);
  const emojis = new Emojis(db, files);
  const dms = new DirectMessages(db);
  /*
   * Calls in private conversations. `record` writes the call's line into the
   * conversation -- "missed call", "call, 5 minutes" -- and tells both people,
   * exactly as a message they sent would. Neither is called before a socket
   * exists to carry it, so `realtime` below is there by then.
   */
  const calls = new Calls({
    graceMs: config.callGraceMs,
    notify: (userIds, payload) => realtime.toUsers(userIds, payload),
    record: (conversationId, callerId, meta) => {
      const conversation = dms.get(conversationId);
      if (!conversation) return;
      const message = publicDmMessage(dms.record(conversationId, callerId, meta));
      realtime.toUsers(DirectMessages.members(conversation), {
        type: EVENTS.dmMessage, message, conversation: publicConversation(dms.get(conversationId)),
      });
    },
  });
  /*
   * The name and the door key.
   *
   * The environment is still the default; this only looks at server_meta once
   * the owner has set something there. config.password is read exactly once
   * more, to seed it, and nothing else should consult it again.
   */
  const serverSettings = new ServerSettings(metaStore, {
    envPassword: config.password,
    relayGuarded: () => Boolean(config.mediaToken),
  });
  files.maxFileBytes = serverSettings.maxFileBytes ?? DEFAULT_FILE_BYTES;

  /*
   * Cirandinha: yt-dlp to find and fetch the audio, the library to keep it as
   * ordinary uploads, and the service that runs each voice channel's queue.
   * Nothing is fetched until somebody in a voice channel asks for a song, and
   * whether yt-dlp is there at all is asked once, in the background.
   */
  const ytdlp = new YtDlp({
    bin: config.ytdlpBin,
    cookies: config.ytdlpCookies,
    maxSeconds: config.musicMaxSeconds,
    tmpDir: join(config.dataDir, 'music-tmp'),
  });
  const musicLibrary = new MusicLibrary({ db, files, ytdlp, thumbnails: process.env.HARMONY_MUSIC_NO_THUMBNAILS !== '1' });
  // Spotify links are only read for their list of songs; each is then looked for
  // on YouTube (music/spotify.js). HARMONY_SPOTIFY_BASE is for the tests.
  const spotify = new Spotify({ ytdlp, base: process.env.HARMONY_SPOTIFY_BASE });
  const music = new Music({
    library: musicLibrary,
    spotify,
    push: (channelId, payload) => realtime.toChannel(channelId, payload),
    onPlay: (channelId, track) => journal.played(channelId, track),
    maxQueue: config.musicQueueMax,
  });
  ytdlp.version().then((version) => {
    if (version) console.log(`[harmony] yt-dlp ${version}: Cirandinha ${serverSettings.musicEnabled ? 'is on' : 'is available (off)'}`);
    else console.log(`[harmony] Cirandinha is not available: yt-dlp could not be run (${ytdlp.why || 'no answer'})`);
  });

  /**
   * The legacy watch token follows the door, wherever the door was changed.
   *
   * It was minted at boot from the environment alone, and kept in step only
   * when the host changed the door (ops.js). A door the owner put on from the
   * client left `config.mediaToken` empty, and with it the auth hook's
   * open-server shortcut: anybody who knew a name could watch the flat
   * namespace straight from MediaMTX, door or no door, until a restart. And a
   * door the owner set before a restart was not seen at boot either.
   */
  function followDoor() {
    config.mediaToken = serverSettings.passwordRequired ? (config.mediaToken || newMediaToken()) : '';
  }
  followDoor();

  const rooms = new Rooms({ claimTtlMs: config.claimTtlMs });
  const limiter = new LoginLimiter({
    maxAttempts: config.maxLoginAttempts,
    lockoutMinutes: config.lockoutMinutes,
  });

  /**
   * A second limiter for account passwords: by nickname and address together,
   * under a higher ceiling for the nickname alone. See AccountLockout.
   *
   * The shared-password limiter is keyed by IP, which is the right control for
   * "someone is guessing the door key". It is the wrong one here: everybody
   * behind one NAT shares an address, so one person fat-fingering their password
   * would lock out the household.
   */
  const loginLimiter = new AccountLockout({
    maxAttempts: config.maxLoginAttempts,
    lockoutMinutes: config.lockoutMinutes,
  });

  /**
   * console.warn for things a stranger can cause at will -- a wrong door
   * password, a refused media token -- which on an SD card is a stranger
   * filling the disk one line at a time. A burst gets through as it is; past
   * that, one a minute per kind, saying how many were left out in between.
   */
  const logThrottle = new Throttle({ burst: 20, perSecond: 1 / 60 });
  /** @type {Map<string, number>} by kind: lines left out since the last one written */
  const unlogged = new Map();
  function warnQuietly(kind, line) {
    if (!logThrottle.take(kind).allowed) {
      unlogged.set(kind, (unlogged.get(kind) ?? 0) + 1);
      return;
    }
    const skipped = unlogged.get(kind);
    unlogged.delete(kind);
    console.warn(skipped ? `${line} (and ${skipped} more like it not logged)` : line);
  }

  const monitor = new MediaMtxMonitor({
    apiUrl: config.mediamtxApi,
    intervalMs: config.pollIntervalMs,
  });
  monitor.on('paths', (paths) => rooms.syncFromPaths(paths));
  monitor.on('down', (err) => console.warn(`[mediamtx] control API unreachable: ${err.message}`));
  monitor.on('up', () => console.log('[mediamtx] control API connected'));

  /*
   * Media keys are signed with the account's password hash folded in, so a key
   * dies with the sessions it was issued beside: a password change ends every
   * session and, through this, every media link -- and so does removing the
   * account, whose id SQLite may hand to the next person to register (users.id
   * is a plain INTEGER PRIMARY KEY, and the highest one is reused once
   * deleted). A new hash has a new salt, so an old key cannot verify against it.
   */
  const mediaKeySecret = (user) => `${mediaSecret}:${user.password_hash}`;

  // ------------------------------------------------------------ media tokens

  /**
   * The media URLs and tokens a member needs for one channel.
   *
   * One token covers reading and publishing; see channels.js for why that is
   * safe. The client builds every peer's WHEP URL from `readToken` and its own
   * WHIP URLs from the paths here. `host` is the Host header the member's
   * socket came in with, for HARMONY_SIGNALING_URL=auto.
   */
  function issueTokens(channelId, userId, mid, host) {
    return mediaTokens({ id: channelId, mid, uid: userId, host, flags: TOKEN_FLAGS.channel, pathFor: channelPath });
  }

  /** The same, for one side of a private call: its own namespace and its own flag. */
  function issueCallTokens(conversationId, userId, mid, host) {
    return mediaTokens({ id: conversationId, mid, uid: userId, host, flags: TOKEN_FLAGS.call, pathFor: callPath });
  }

  function mediaTokens({ id, mid, uid, host, flags, pathFor }) {
    const token = mintChannelToken(mediaSecret, {
      cid: id, mid, uid, flags, ttlMs: config.channelTokenTtlMs,
    });
    const base = signalingBase(host);
    const url = (kind) => `${base}/${pathFor(id, mid, kind)}`;
    return {
      token,
      publish: {
        voice: `${url('voice')}/whip?token=${encodeURIComponent(token)}`,
        cam: `${url('cam')}/whip?token=${encodeURIComponent(token)}`,
        screen: `${url('screen')}/whip?token=${encodeURIComponent(token)}`,
      },
      // A template rather than a list: the roster changes constantly and the
      // client already knows every member's slot from it.
      whepBase: base,
      /*
       * How long this token lasts, so the client can come back before it does
       * not. It is a HINT and not a contract -- the client halves it and the
       * server re-issues on request, so neither side has to agree on a clock.
       *
       * Sending this and never acting on it is precisely the bug that shipped:
       * a channel's tokens were minted once at join and never renewed, so
       * after ten minutes no new subscription, camera or screen share in that
       * channel could be authorised. Nothing in flight broke, which is what
       * made it look like "sometimes I cannot hear someone".
       */
      expiresInMs: config.channelTokenTtlMs,
    };
  }

  // ------------------------------------------------------------ the socket

  const realtime = new Realtime({
    server,
    accounts,
    channels,
    voice,
    soundpad,
    music,
    musicEnabled: () => serverSettings.musicEnabled && ytdlp.available,
    dms,
    calls,
    issueTokens,
    issueCallTokens,
    journal,
    kickMember: (channelId, mid) => monitor.kickPath(channelPath(channelId, mid, 'voice')),
  });

  /**
   * Push the live stream list instead of having every client poll for it.
   *
   * Only on CHANGE: the monitor ticks once a second and the list is usually
   * identical, so broadcasting every tick would be the same poll with extra
   * steps. The client keeps a slow reconciliation poll as a safety net.
   */
  let lastStreamsJson = '';
  monitor.on('paths', () => {
    const streams = rooms.listLive();
    const json = JSON.stringify(streams);
    if (json === lastStreamsJson) return;
    lastStreamsJson = json;
    realtime.broadcastStreams((host) => {
      const base = signalingBase(host);
      return streams.map((s) => ({ ...s, whepUrl: whepUrl(s.username, base) }));
    });
  });

  // ------------------------------------------------------------ the routes

  /*
   * What the server says about itself, with the upload limit beside the name:
   * every client checks a file against maxFileBytes before sending it, and the
   * owner's settings offer up to maxFileLimit. A client that sees maxFileBytes
   * also knows it may send files in pieces (upload-sessions.js).
   */
  const serverView = () => ({
    ...serverSettings.publicView(),
    maxFileBytes: files.maxFileBytes,
    maxFileLimit: MAX_FILE_LIMIT,
    // Only whether there is a yt-dlp to use: where it is, and any cookies, stay on the server.
    musicAvailable: ytdlp.available,
  });
  const removeAccount = accountRemover({ accounts, calls, voice, realtime });
  const sendUpload = uploadSender(files);

  /** Everything a route module may ask for; each takes what it needs. */
  const deps = {
    config, db, metaStore, accounts, agents, channels, voice, files, chat, uploads, soundpad, emojis, dms, calls,
    serverSettings, ytdlp, musicLibrary, spotify, music, monitor, rooms, limiter, loginLimiter, realtime,
    mediaSecret, mediaKeySecret, warnQuietly, followDoor, serverView, removeAccount, sendUpload,
  };

  /*
   * The host's admin panel: see ops.js. Ahead of the CORS headers below, so
   * that a web page open in a browser on this machine is not invited to call
   * it, and ahead of the door, which is for members.
   */
  mountOps(app, {
    ...deps,
    token: config.opsToken,
    build: config.build,
    dataDir: config.dataDir,
    dbPath: join(config.dataDir, 'harmony.db'),
    /*
     * The door, changed by the host: config.password follows, and so does the
     * watch token, which is minted at boot only on a passworded server. Kept
     * in step here, the legacy watch URLs follow the door at once rather than
     * after a restart, and restartRequired stays true to what it measures.
     */
    setDoorPassword: (password) => {
      serverSettings.useEnvironmentPassword(password);
      config.password = password;
      followDoor();
    },
  });

  // The desktop client is not served from a browser origin, but allowing CORS
  // keeps a plain browser usable for the read-only stream list.
  app.use((req, res, next) => {
    res.set('Access-Control-Allow-Origin', '*');
    res.set('Access-Control-Allow-Headers', 'Content-Type, X-Harmony-Password, Authorization');
    res.set('Access-Control-Allow-Methods', 'GET,POST,OPTIONS');
    if (req.method === 'OPTIONS') return res.sendStatus(204);
    return next();
  });

  // In this order. The gate comes first: an agent may use a route
  // AGENT_ROUTES names and no other, whatever the route itself would allow.
  // The door comes after the two routes that must work
  // without it, and before everything else; within /api/channels the fixed
  // paths come before /:id (see routes/channels.js).
  mountAgentGate(app, deps);
  mountDoor(app, deps);
  mountAgents(app, deps);
  mountAccounts(app, deps);
  mountServer(app, deps);
  mountChannels(app, deps);
  mountMessages(app, deps);
  mountUploads(app, deps);
  mountDirectMessages(app, deps);
  mountEmoji(app, deps);
  mountSoundpad(app, deps);
  mountMusic(app, deps);
  mountMediaMtxHook(app, deps);

  // What a handler threw or rejected with: logged, and a plain 500 rather than
  // Express's HTML page with a stack trace in it. Express 5 brings an async
  // handler's rejection here too; on 4 it was an unhandled rejection, and Node
  // ends the process on one.
  app.use((err, req, res, next) => {
    if (res.headersSent) return next(err);
    // The body parser's own refusals (too large, not JSON) keep their status.
    if (err?.status >= 400 && err.status < 500) return res.status(err.status).json({ error: err.type ?? 'bad_request' });
    console.warn(`[http] ${req.method} ${req.path} failed: ${err?.stack ?? err}`);
    return res.status(500).json({ error: 'server_error' });
  });

  monitor.start();

  // Sweep idle sessions hourly. Cheap, and it keeps a long-lived server from
  // accumulating a row per login forever. A write from a timer: a throw here --
  // a full disk -- would end the process, where it can wait an hour instead.
  const sessionSweeper = setInterval(() => {
    try {
      accounts.expireSessions(config.sessionIdleMs);
    } catch (err) {
      console.warn(`[accounts] could not sweep idle sessions: ${err.message}`);
    }
  }, SESSION_SWEEP_MS);
  sessionSweeper.unref();

  return {
    app,
    server,
    realtime,
    serverSettings,
    /**
     * Stop everything that runs on its own -- the MediaMTX poll, calls,
     * music, sockets, the journal, the sweep -- but not the HTTP server, whose
     * requests in flight the caller decides how long to wait for, nor the
     * database, which those requests may still be using. closeDatabase() last.
     */
    close() {
      monitor.stop();
      calls.close();
      music.stopAll();
      realtime.close();
      try {
        journal.closeAll();
      } catch (err) {
        console.warn(`[harmony] closing the journal: ${err.message}`);
      }
      clearInterval(sessionSweeper);
    },
    /*
     * Closing checkpoints the WAL, so the next start does not have to replay it.
     * Skipping this is survivable but leaves -wal/-shm files behind.
     */
    closeDatabase() {
      db.close();
    },
  };
}
