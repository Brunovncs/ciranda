// The shapes that cross module boundaries and the wire, written down once.
//
// Nothing here runs except EVENTS. The rest is JSDoc for editors and for the
// next person reading a handler that takes a `user` and has to know which of
// the three users it is: the row with the password hash in it, the row a
// session resolves to without it, or what a client is shown.
//
// THE FIELD NAMES ARE THE PROTOCOL. The desktop and Android clients read
// every payload below by these names, `by` included, whose meaning differs
// from one event to the next for historical reasons; it is documented here
// rather than renamed, because renaming it is breaking two clients.

/**
 * A row of `users`, as Accounts.byId and Accounts.find return it: every
 * column, the password hash included. Never sent anywhere as it is.
 *
 * @typedef {object} UserRow
 * @property {number} id
 * @property {string} nickname       folded, unique, permanent: what mentions and media paths use
 * @property {string} password_hash
 * @property {'owner'|'admin'|'member'} role
 * @property {string|null} display_name
 * @property {string|null} avatar_hash
 * @property {string|null} name_fx
 * @property {number} created_at
 * @property {number|null} banned_at
 */

/**
 * The user a session token resolves to (Accounts.resolveSession): req.user
 * for a request and client.user for a socket's whole life. Named columns,
 * NOT the password hash, plus the session's own. Its role is as of the
 * request -- or, for a socket, as of its hello, which is why realtime.js asks
 * byId() again before letting anybody use staff powers.
 *
 * @typedef {object} SessionUser
 * @property {number} id
 * @property {string} nickname
 * @property {'owner'|'admin'|'member'} role
 * @property {string|null} display_name
 * @property {string|null} avatar_hash
 * @property {string|null} name_fx
 * @property {number} created_at
 * @property {number|null} banned_at
 * @property {string} token_hash     which session this is, for ending its sockets with it
 * @property {number} session_seen
 */

/**
 * A user as a client sees one: publicUser() of either of the above.
 *
 * @typedef {object} PublicUser
 * @property {number} id
 * @property {string} nickname
 * @property {string} displayName    the display name, or the nickname when there is none
 * @property {boolean} customName
 * @property {'owner'|'admin'|'member'} role
 * @property {string|null} avatarHash
 * @property {string|null} nameFx
 * @property {boolean} agent         a program with a token, see agents.js
 * @property {number} createdAt
 */

/**
 * Who is in a voice channel or a call, one entry per slot (VoiceRooms.roster).
 *
 * @typedef {object} RosterMember
 * @property {number} userId
 * @property {string} nickname
 * @property {number} mid            the slot: part of every media path the member publishes
 * @property {boolean} muted
 * @property {boolean} deafened
 * @property {boolean} forceMuted     silenced by an admin until they lift it
 * @property {boolean} micLocked      silenced by the channel's lock, which only the owner escapes
 * @property {string[]} publishing    which of 'v', 'c', 's' (voice, camera, screen) are live
 */

/**
 * Every event the server pushes unasked, by the `type` it goes out with.
 * Replies to a request (voice:joined, call:ok, voice:error...) are not here:
 * they answer an `rid` and are named next to the handler that sends them.
 */
export const EVENTS = Object.freeze({
  // -- the server and its lists, to everybody with it open
  server: 'server',
  channels: 'channels',
  streams: 'streams',
  emojis: 'emojis',
  soundpad: 'soundpad',
  accounts: 'accounts',
  userUpdated: 'user:updated',
  presence: 'presence',
  activity: 'activity',
  /** To a socket being hung up on because its account went. */
  kicked: 'kicked',
  typing: 'typing',

  // -- a channel's messages, to whoever may read the channel
  message: 'message',
  messageUpdated: 'message:updated',
  messageDeleted: 'message:deleted',
  messageReactions: 'message:reactions',
  /** To the background sockets of whoever a message calls. */
  mention: 'mention',

  // -- voice
  voiceRoster: 'voice:roster',
  voiceMoved: 'voice:moved',
  soundpadPlay: 'soundpad:play',
  ink: 'ink',

  // -- Cirandinha, to the people in the channel
  musicState: 'music:state',
  musicError: 'music:error',
  musicTick: 'music:tick',

  // -- private conversations and calls, to the two people in them
  dmMessage: 'dm:message',
  dmUpdated: 'dm:updated',
  dmDeleted: 'dm:deleted',
  dmReactions: 'dm:reactions',
  dmRead: 'dm:read',
  dmCleared: 'dm:cleared',
  dmBlocks: 'dm:blocks',
  keysChanged: 'keys:changed',
  callState: 'call:state',
  callRoster: 'call:roster',
});

/**
 * Payloads whose fields are easy to misread.
 *
 * @typedef {object} UserUpdatedEvent  someone's name, picture, role or effect changed, or they are new
 * @property {'user:updated'} type
 * @property {PublicUser} user
 *
 * @typedef {object} VoiceMovedEvent   go to this voice channel, or out of voice with null
 * @property {'voice:moved'} type
 * @property {number|null} channelId
 * @property {string} by               the NICKNAME of the admin who moved you
 *
 * @typedef {object} SoundpadPlayEvent play this clip from your own cached copy
 * @property {'soundpad:play'} type
 * @property {number} channelId
 * @property {number} clipId
 * @property {string} hash             the clip's upload
 * @property {string} name
 * @property {string} by               the NICKNAME of whoever pressed it
 *
 * @typedef {object} InkEvent          a piece of a stroke drawn on somebody's screen share
 * @property {'ink'} type
 * @property {number} [channelId]      a channel's, or
 * @property {number} [conversationId] a call's
 * @property {number} mid              the SHARER's slot, whose picture it is drawn on
 * @property {number} by               the USER ID of who is drawing -- not a nickname, unlike above
 * @property {number} id               the stroke, as the drawer numbers them
 * @property {string} color            #rrggbb
 * @property {number[]} points         x, y pairs in ten-thousandths of the picture
 * @property {boolean} end
 * @property {boolean} clear
 *
 * @typedef {object} TypingEvent
 * @property {'typing'} type
 * @property {number} [channelId]
 * @property {number} [conversationId]
 * @property {number} userId
 *
 * @typedef {object} MessageEvent      message and message:updated carry the whole message, as forClient shapes it
 * @property {'message'|'message:updated'} type
 * @property {object} message
 *
 * @typedef {object} MentionEvent
 * @property {'mention'} type
 * @property {object} message
 * @property {{id: number, name: string}} channel  the name too: a background socket has no channel list
 */
