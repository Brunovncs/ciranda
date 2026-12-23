// How the HTTP API says no.
//
// Every refusal is `{error, message, ...}` with a status, and the same code
// used to be answered a slightly different way from every route that knew it:
// eleven hand-built 429s, a dozen `const messages = {...}` maps, three helpers
// of their own. One catalogue here instead, so a code means one thing and says
// it one way unless a route has a reason to say it differently -- and then it
// says so where it calls refuse().
//
// THE CODES ARE THE PROTOCOL. The desktop and Android clients match on
// `error` and draw their own text, in the reader's language, for every code
// they know; `message` is what they show for one they do not. So a message
// may be reworded freely, and a code never may.

import { MAX_AGENTS } from '../agents.js';
import { MAX_EMOJI_BYTES, MAX_EMOJIS } from '../emojis.js';
import { MAX_AVATAR_BYTES, MAX_FILE_LIMIT, allowedTypes } from '../file-store.js';
import { MAX_CLIP_BYTES } from '../soundpad.js';

/** Spelled once: five places refuse with it, each in its own words. */
export const LOGIN_REQUIRED = 'login_required';

/** A wait in words: seconds while it is short, minutes after. */
export function formatWait(seconds) {
  if (seconds < 90) return `${seconds} seconds`;
  return `${Math.ceil(seconds / 60)} minutes`;
}

export function formatBytes(bytes) {
  if (bytes >= 1024 ** 3) return `${+(bytes / 1024 ** 3).toFixed(1)} GB`;
  return `${Math.round(bytes / 1024 ** 2)} MB`;
}

const kb = (bytes) => Math.round(bytes / 1024);

/** What a nameable thing has to be called, by what it is. */
const NAME_RULES = {
  channel: 'Give it a name of 1-32 characters.',
  group: 'Give the group a name.',
  clip: 'Give the clip a name.',
  agent: 'Give the agent a name.',
  emoji: 'Names are 2-32 characters of a-z, 0-9 and _ -- it becomes the :trigger:.',
};

/**
 * Every code, as `[status, message]` -- or as a function of the refusal
 * giving one, for the codes whose words depend on what was refused. Such a
 * function gets `about` (what the route says it was about: 'picture',
 * 'session', 'music'...) and the reply's own fields (retryAfterSec...).
 */
const ERRORS = {
  // ----------------------------------------------------------- the door, signing in
  password_required: [401, 'This server needs a password.'],
  bad_password: ({ attemptsLeft }) => [
    401, `Wrong password. ${attemptsLeft} ${attemptsLeft === 1 ? 'try' : 'tries'} left before a lockout.`,
  ],
  // `about` is the nickname the lockout is on, when it is one name's.
  locked_out: ({ retryAfterSec, about }) => [
    429, `Too many wrong passwords${about ? ` for "${about}"` : ''}. Try again in ${formatWait(retryAfterSec)}.`,
  ],
  slow_down: [429, 'Too much at once. Wait a moment and try again.'],
  bad_media_key: [401, 'That media link has expired.'],
  [LOGIN_REQUIRED]: [401, 'Log in first.'],
  forbidden: [403, 'You do not have permission.'],
  owner_only: [403, 'Only the owner can do that.'],
  banned: [403, 'This account is banned from this server.'],
  bad_credentials: [401, 'Wrong nickname or password.'],

  // ----------------------------------------------------------- accounts
  invalid_nickname: [400,
    '2-20 characters: letters, digits, hyphen or underscore, starting with a letter or '
    + 'digit. Cannot start with "vc-" or end with "-cam".'],
  weak_password: [400, 'Use at least 6 characters.'],
  nickname_taken: [400, 'That nickname is already registered.'],
  no_such_user: [404, 'No such user.'],
  // A display name's, and a song's: one code, two things too long for here.
  too_long: ({ about }) => (about === 'music'
    ? [422, 'That is too long to play here.']
    : [400, 'That name is too long. 32 characters at most.']),
  bad_characters: [400, 'That name contains characters that cannot be displayed.'],
  bad_name_fx: [400, 'No such name effect.'],
  invalid_role: [400, 'Role must be owner, admin or member.'],
  last_owner: [400, 'There has to be at least one owner.'],
  agent_account: [400, 'That is an agent, not a person. It has a token and what the token is for, nothing else.'],
  cannot_remove_owner: [403, 'The owner cannot be removed. Hand ownership over first.'],
  bad_year: [400, 'That is not a year to look back on.'],
  bad_tz: [400, 'That is not a time zone.'],

  // ----------------------------------------------------------- agents
  bad_agent_token: [401, 'That agent token is not valid here, or was revoked.'],
  not_for_agents: [403, 'Agents cannot do that.'],
  missing_scope: [403, 'This agent was not given permission for that.'],
  bad_scopes: [400, 'Say what the agent may do: sounds, messages:read, messages:write.'],
  too_many_agents: [400, `This server is at its limit of ${MAX_AGENTS} agents.`],
  no_such_agent: [404, 'No such agent.'],

  // ----------------------------------------------------------- pictures and files
  bad_hash: [400, 'That is not an uploaded file.'],
  // `about` is what had to be uploaded ('picture', 'audio'), or 'session'
  // for an upload in pieces that is no longer there.
  no_such_upload: ({ about }) => (about === 'session'
    ? [404, 'That upload has expired. Start it again.']
    : [400, `Upload the ${about ?? 'file'} first.`]),
  // `about` is what it was for, as a sentence starts: 'A profile picture'.
  not_an_image: ({ about }) => [400, `${about ?? 'A picture'} has to be an image.`],
  avatar_too_large: [400, `Profile pictures are limited to ${kb(MAX_AVATAR_BYTES)} KB.`],
  picture_too_large: [400, `Pictures are limited to ${kb(MAX_AVATAR_BYTES)} KB.`],
  no_such_file: [404, 'No such file.'],
  no_logo: [404, 'This server has no picture.'],
  bad_limit: [400, `The largest file has to be between 1 MB and ${MAX_FILE_LIMIT / 1024 ** 3} GB.`],

  // ----------------------------------------------------------- uploads
  empty_file: ({ about }) => [400, about === 'session'
    ? 'That file is empty.'
    : `Send the file as a raw body with one of: ${allowedTypes().join(', ')}`],
  type_not_allowed: () => [400, `Allowed types: ${allowedTypes().join(', ')}`],
  // `about` is the limit, in bytes.
  file_too_large: ({ about }) => [413, `Files on this server are limited to ${formatBytes(about)}.`],
  server_full: [507, 'The server has run out of space for uploads.'],
  disk_full: [507, "The server's disk is nearly full, so it is not taking files."],
  too_many_uploads: [429, 'Finish or cancel your other uploads first.'],
  bad_offset: [409, 'The upload lost its place.'],
  chunk_too_large: [413, 'That piece of the file is too big.'],
  incomplete: [409, 'The file has not all arrived yet.'],
  aborted: [400, 'The upload was interrupted.'],
  unsupported_encoding: [415, 'Send the file uncompressed.'],

  // ----------------------------------------------------------- the stream namespace
  invalid_username: [400,
    '2-24 characters: letters, digits, hyphen or underscore, starting with a letter or digit.'],
  media_server_down: [503, 'The media server is not responding. Try again in a moment.'],

  // ----------------------------------------------------------- channels
  invalid_kind: [400, 'A channel is either voice or text.'],
  // `about` is what was being named: 'channel', 'group', 'clip' or 'emoji'.
  invalid_name: ({ about }) => [400, NAME_RULES[about] ?? 'Give it a name.'],
  invalid_password: [400, 'A password has to be text.'],
  not_voice: [400, 'Only a voice channel can be locked.'],
  no_such_channel: [404, 'No such channel.'],
  no_such_group: [400, 'No such group.'],
  // `about` is what was being put in order: 'channel' or 'clip'.
  bad_order: ({ about }) => [400, `Send every ${about ?? 'channel'} id exactly once, in the order you want.`],

  // ----------------------------------------------------------- messages
  no_such_message: [404, 'No such message.'],
  // `about` is 'attachment' when it was taking the file off that would leave nothing.
  empty_message: ({ about }) => [400, about === 'attachment'
    ? 'Removing the file would leave nothing. Write something first.'
    : 'A message has to say something, unless it carries a file.'],
  bad_emoji: [400, 'React with an emoji or a :name:, not a paragraph.'],

  // ----------------------------------------------------------- emoji and the soundpad
  name_taken: [400, 'Something else is already called that.'],
  too_many_emojis: [400, `This server is at its limit of ${MAX_EMOJIS} custom emoji.`],
  emoji_too_large: [400,
    `Custom emoji are limited to ${kb(MAX_EMOJI_BYTES)} KB -- every client downloads every one of them.`],
  no_such_emoji: [404, 'No such emoji.'],
  not_audio: [400, 'Soundpad clips have to be audio.'],
  clip_too_large: [400,
    `Soundpad clips are limited to ${Math.round(MAX_CLIP_BYTES / 1024 / 1024)} MB -- every client downloads every clip.`],
  no_such_clip: [404, 'No such clip.'],

  // ----------------------------------------------------------- Cirandinha
  music_off: [409, 'Cirandinha is not turned on for this server.'],
  empty: [400, 'Type a link or some words.'],
  bad_link: [400, 'Only YouTube and Spotify links work here.'],
  unsupported: [400, 'Only YouTube and Spotify links work here.'],
  timeout: [504, 'YouTube took too long to answer.'],
  unavailable: [503, 'This server cannot reach yt-dlp.'],
  no_audio: [422, 'There is no audio to play for that.'],
  spotify_changed: [502, 'Could not read that Spotify link: Spotify may have changed the page this reads.'],
  failed: [502, 'Could not look that up.'],
  bad_input: [502, 'Could not look that up.'],

  // ----------------------------------------------------------- private conversations
  no_such_conversation: [404, 'No such conversation.'],
  not_yourself: [400, 'That is you.'],
  stale_key: [409, 'A key changed. Seal it again with the current keys.'],
  no_key: [409, 'Set up your private messages first.'],
  peer_has_no_key: [409, 'They have not set up private messages yet.'],
  blocked: [403, 'You cannot send messages in this conversation.'],
  bad_message: [400, 'That is not a sealed message.'],
  bad_key: [400, 'That is not a key.'],
};

/** Whether the catalogue knows a code: a route with its own fallback for the ones it does not. */
export const knownError = (code) => Object.hasOwn(ERRORS, code);

/**
 * Answer a refusal: `{error: code, message, ...fields}` with the code's status.
 *
 * @param {import('express').Response} res
 * @param {string} code
 * @param {object} [extra]
 * @param {number} [extra.status]  this route's status, where it differs from the catalogue's
 * @param {string} [extra.message] this route's words, where it says it its own way
 * @param {*}      [extra.about]   what it was about, for a code whose words depend on it
 *   Anything else goes into the reply as it is: retryAfterSec, attemptsLeft, keys, received.
 */
export function refuse(res, code, { status, message, about, ...fields } = {}) {
  const entry = Object.hasOwn(ERRORS, code) ? ERRORS[code] : [400, undefined];
  const [ownStatus, ownMessage] = typeof entry === 'function' ? entry({ about, ...fields }) : entry;
  const words = message ?? ownMessage;
  return res.status(status ?? ownStatus).json({
    error: code,
    ...(words !== undefined ? { message: words } : {}),
    ...fields,
  });
}

/**
 * A throttle or a lockout said not yet: a 429 with Retry-After, and the wait
 * in the body too, for a client that reads JSON and not headers.
 *
 * @param {{retryAfterSec: number}} gate  a Throttle's or a limiter's answer
 */
export function tooMany(res, gate, error = 'slow_down', message = undefined, extra = {}) {
  res.set('Retry-After', String(gate.retryAfterSec));
  return refuse(res, error, { status: 429, message, retryAfterSec: gate.retryAfterSec, ...extra });
}

/*
 * res.sendFile's options for a stored file. The path is built from a checked
 * hash, never from the request, so a dot anywhere in it is the data
 * directory's -- ~/.ciranda, say. Express 5 refuses ("ignore": a 404) a path
 * with a dot-folder anywhere in it unless told otherwise.
 */
const STORED_FILE = { dotfiles: 'allow' };

/**
 * Send a stored file whose headers are already set, or refuse with
 * `notFound` when it is not on disk after all.
 *
 * The file is not looked for first: sendFile stats it anyway, and a row
 * whose file was swept is rare enough to learn about by trying. What the
 * caller set for the file comes off again before the refusal, or a 404 in
 * JSON would go out as image/png, cached for a year.
 */
export function sendStored(res, next, path, notFound = 'no_such_file') {
  res.sendFile(path, STORED_FILE, (err) => {
    if (!err) return;
    // The reader went away, part way or before a byte: nobody to answer.
    // Express's own callback-less sendFile drops these the same way.
    if (res.headersSent || err.code === 'ECONNABORTED' || err.syscall === 'write') return;
    if (err.status === 404 || err.code === 'ENOENT') {
      for (const header of ['Content-Type', 'Cache-Control', 'X-Harmony-Hash']) res.removeHeader(header);
      refuse(res, notFound);
      return;
    }
    next(err);
  });
}

/** The `:id` in a route's path, as a number: NaN for anything that is not one, which finds nothing. */
export const idParam = (req) => Number.parseInt(req.params.id, 10);
