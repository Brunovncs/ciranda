// The database, and the only place that knows SQL schema.
//
// Harmony stored nothing on disk until this file existed. That was enforced,
// not incidental -- `read_only: true` in compose, `ProtectSystem=strict` in
// systemd -- so introducing a writable directory is a deployment change as much
// as a code change. The boot check below exists because the expected first
// experience of an un-upgraded deployment is EROFS, and an unexplained EROFS at
// 2am is an hour of someone's evening.
//
// `node:sqlite` rather than better-sqlite3: zero npm dependencies and zero
// native compilation. The Docker `deps` stage runs on $BUILDPLATFORM with no
// build toolchain, so a native SQLite module would silently produce binaries
// for the wrong architecture on every cross-build for a Pi.

import { DatabaseSync } from 'node:sqlite';
import { mkdirSync, unlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

/**
 * Schema migrations, applied in order. The array index is the version the
 * migration produces: migrations[0] takes an empty database to user_version 1.
 *
 * Never edit a migration that has shipped -- add a new one. A deployed server
 * has already run the old text, and SQLite has no way to notice it changed.
 */
export const MIGRATIONS = [
  // v1 -- identity.
  (db) => {
    db.exec(`
      CREATE TABLE users (
        id            INTEGER PRIMARY KEY,
        nickname      TEXT    NOT NULL UNIQUE,
        password_hash TEXT    NOT NULL,
        role          TEXT    NOT NULL DEFAULT 'member',
        avatar_hash   TEXT,
        created_at    INTEGER NOT NULL
      );

      CREATE TABLE sessions (
        token_hash TEXT    PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        created_at INTEGER NOT NULL,
        last_seen  INTEGER NOT NULL
      );
      CREATE INDEX sessions_user ON sessions(user_id);

      CREATE TABLE server_meta (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
      );
    `);
  },

  // v2 -- channels.
  (db) => {
    db.exec(`
      CREATE TABLE channels (
        id            INTEGER PRIMARY KEY,
        kind          TEXT    NOT NULL,
        name          TEXT    NOT NULL,
        position      INTEGER NOT NULL,
        password_hash TEXT,
        created_at    INTEGER NOT NULL
      );
      CREATE INDEX channels_order ON channels(position, id);

      -- Entering a channel password grants lasting access, so it is asked once
      -- rather than on every join. Revoking is deleting the row.
      CREATE TABLE channel_grants (
        channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
        user_id    INTEGER NOT NULL REFERENCES users(id)    ON DELETE CASCADE,
        granted_at INTEGER NOT NULL,
        PRIMARY KEY (channel_id, user_id)
      );
    `);

    // A server with no channels has nowhere to go, and an owner who has to
    // create one before anything works is a worse first run than a lobby that
    // already exists. Both are deletable.
    const now = Date.now();
    const insert = db.prepare(
      'INSERT INTO channels (kind, name, position, created_at) VALUES (?, ?, ?, ?)',
    );
    insert.run('text', 'general', 0, now);
    insert.run('voice', 'voice', 1, now);
  },

  // v3 -- chat, uploads and search.
  (db) => {
    db.exec(`
      CREATE TABLE uploads (
        hash         TEXT    PRIMARY KEY,
        content_type TEXT    NOT NULL,
        bytes        INTEGER NOT NULL,
        created_at   INTEGER NOT NULL,
        refs         INTEGER NOT NULL DEFAULT 0
      );

      CREATE TABLE messages (
        id              INTEGER PRIMARY KEY,
        channel_id      INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
        user_id         INTEGER NOT NULL REFERENCES users(id),
        body            TEXT    NOT NULL DEFAULT '',
        attachment_hash TEXT    REFERENCES uploads(hash),
        media_type      TEXT,
        pinned          INTEGER NOT NULL DEFAULT 0,
        created_at      INTEGER NOT NULL
      );
      CREATE INDEX messages_channel ON messages(channel_id, id DESC);
      CREATE INDEX messages_pinned  ON messages(channel_id) WHERE pinned = 1;
    `);

    /*
     * Search.
     *
     * `trigram` rather than the default tokenizer because "fuzzy" in the
     * request means substring: typing "creen" should find "screenshot", which
     * a word tokenizer will never do. Verified behaviour, both parts of which
     * the query layer has to handle and neither of which is an error:
     *
     *   - a query shorter than 3 characters matches NOTHING, silently. Hence
     *     the mandatory LIKE fallback in chat.js.
     *   - raw user input passed to MATCH throws (a"b(c -> "unterminated
     *     string"), so every query is wrapped as one escaped phrase.
     *
     * columnsize=0 drops per-column length data we never rank on. A trigram
     * index costs roughly 2-3x the indexed text, which for a friends' server
     * is kilobytes.
     *
     * nickname is denormalised in so that "everything by bob" needs no join.
     * Kept in sync by chat.js's single write path rather than by triggers --
     * one place to look, nothing hidden.
     */
    db.exec(`
      CREATE VIRTUAL TABLE messages_fts USING fts5(
        body, nickname, media_type,
        tokenize = 'trigram',
        columnsize = 0
      );
    `);
  },

  // v4 -- the soundpad.
  (db) => {
    db.exec(`
      CREATE TABLE soundpad_clips (
        id          INTEGER PRIMARY KEY,
        name        TEXT    NOT NULL,
        file_hash   TEXT    NOT NULL REFERENCES uploads(hash),
        uploaded_by INTEGER REFERENCES users(id),
        position    INTEGER NOT NULL DEFAULT 0,
        created_at  INTEGER NOT NULL
      );
      CREATE INDEX soundpad_order ON soundpad_clips(position, id);
    `);
  },

  /*
   * v5 -- a display name.
   *
   * SEPARATE from the nickname, not a relaxing of it. The nickname is an
   * identity: it is folded, it is unique, it is what you log in with, it is
   * what a MediaMTX path is built from and what the auth hook parses. A
   * display name is a label, so it may be anything -- capitals, spaces,
   * accents, emoji -- and two people may pick the same one.
   *
   * NULL means "no preference", which renders as the nickname. Storing the
   * nickname into it instead would mean a later change of nickname quietly
   * failing to show up.
   */
  (db) => {
    db.exec('ALTER TABLE users ADD COLUMN display_name TEXT');
  },

  /*
   * v6 -- an emoji on a soundpad clip.
   *
   * A grid of twenty identically-shaped buttons is read by shape before it
   * is read by text, and a name alone gives it nothing to be read by. One
   * character in front of the name is the cheapest thing that makes a clip
   * findable at a glance.
   *
   * NULL means none, and a clip without one is still perfectly usable --
   * which is why this is a nullable column rather than a required field on
   * every existing clip.
   */
  (db) => {
    db.exec('ALTER TABLE soundpad_clips ADD COLUMN emoji TEXT');
  },

  /*
   * v7 -- channel groups.
   *
   * ON DELETE SET NULL, not CASCADE. Deleting a group must not take its
   * channels -- and every message, pin and attachment in them -- with it.
   * A group is a folder for the sidebar, not a container that owns
   * anything, and an admin tidying the list would otherwise destroy a
   * year of chat with one click and no warning that said so.
   *
   * group_id NULL means ungrouped, which is where every channel starts and
   * is why this migration needs no data step.
   *
   * Positions stay on the channels themselves and are read WITHIN a group
   * rather than globally -- see Channels.arrange for why the whole tree is
   * written at once instead of in moves.
   */
  (db) => {
    db.exec(`
      CREATE TABLE channel_groups (
        id         INTEGER PRIMARY KEY,
        name       TEXT    NOT NULL,
        position   INTEGER NOT NULL,
        created_at INTEGER NOT NULL
      );
      ALTER TABLE channels
        ADD COLUMN group_id INTEGER REFERENCES channel_groups(id) ON DELETE SET NULL;
    `);
  },

  /*
   * v8 -- custom emoji, and reactions.
   *
   * PRIMARY KEY (message_id, user_id, emoji) is the whole of "they add up".
   * A second identical reaction from the same person is a key conflict
   * rather than a second row, so a count is a COUNT and cannot drift --
   * there is no tally to keep in step with anything. Reacting again
   * deletes the row, which is why the route is a toggle rather than two.
   *
   * ON DELETE CASCADE on both sides, unlike the groups above. A reaction
   * has no life of its own: it is a fact about a message by a person, and
   * once either is gone there is nothing left for it to mean.
   *
   * emoji is TEXT holding a unicode emoji or ":name:", NOT a foreign key
   * into emojis. A reaction has to outlive the custom emoji behind it --
   * an admin tidying the picker must not silently delete other people's
   * reactions. The count stays and the picture falls back to the text.
   *
   * emojis.name is UNIQUE because it is the trigger: ":shrug:" has to mean
   * exactly one picture, everywhere, or the same message reads differently
   * for two people.
   */
  (db) => {
    db.exec(`
      CREATE TABLE emojis (
        id          INTEGER PRIMARY KEY,
        name        TEXT    NOT NULL UNIQUE,
        file_hash   TEXT    NOT NULL REFERENCES uploads(hash),
        uploaded_by INTEGER REFERENCES users(id),
        created_at  INTEGER NOT NULL
      );
      CREATE TABLE message_reactions (
        message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
        user_id    INTEGER NOT NULL REFERENCES users(id)    ON DELETE CASCADE,
        emoji      TEXT    NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (message_id, user_id, emoji)
      );
      CREATE INDEX message_reactions_message ON message_reactions(message_id);
    `);
  },

  /*
   * v9 -- what the attachment was called.
   *
   * Uploads are content-addressed, so the only name a file had on disk was
   * its own hash. That was fine while the only thing anybody did with an
   * attachment was look at it; the moment you can save one, every download
   * is called 9f86d081...  and a folder of them is unreadable.
   *
   * On the MESSAGE, not on the upload: the same bytes posted twice
   * deduplicate to one row in uploads, and the two people who posted them
   * may well have called the file different things. The name belongs to
   * the act of posting, not to the content.
   *
   * Nullable, and every message already here keeps a null -- those fall
   * back to a name derived from the content type, which is the best that
   * can honestly be said about them.
   */
  (db) => {
    db.exec('ALTER TABLE messages ADD COLUMN attachment_name TEXT');
  },

  /*
   * v10 -- when a message was changed.
   *
   * A timestamp rather than a flag, because "edited" and "edited when" are
   * the same column and only one of them can be added later without a
   * second migration.
   *
   * NOT a revision history. Keeping the old text would mean a client could
   * show somebody words they deliberately took back, which is the opposite
   * of what editing is for -- and on a friends' server nobody is auditing
   * anybody. The marker exists so that a message which changed after you
   * read it does not look like the one you read.
   */
  (db) => {
    db.exec('ALTER TABLE messages ADD COLUMN edited_at INTEGER');
  },

  /*
   * v11 -- a voice channel where only the owner speaks.
   *
   * On the channel and durable, unlike force-mute, which is on a member's
   * slot and lives only as long as they are in the room. A lock is a
   * property of the ROOM -- "this is where the owner talks and everyone
   * listens" -- and has to hold for whoever walks in tomorrow, including
   * people who were not there when it was set.
   */
  (db) => {
    db.exec('ALTER TABLE channels ADD COLUMN mic_locked INTEGER NOT NULL DEFAULT 0');
  },

  /*
   * v12 -- private conversations between two people, end-to-end encrypted.
   *
   * The server holds ciphertext and the metadata it cannot avoid knowing
   * (who, when, how big). It never holds a key that opens anything: the
   * private half of every identity key is generated on the client, and what
   * is stored here (`wrapped`) is that key sealed under a recovery key the
   * server never sees. Nothing below is readable by whoever runs the server,
   * the owner included, and that is the feature rather than a side effect.
   *
   * user_keys keeps HISTORY, not just the current key. A message is sealed
   * to the pair of keys that existed when it was sent, and somebody who loses
   * their recovery key and starts over must not make every message the other
   * person ever received from them unreadable to that other person as well.
   * The current key is the newest row.
   *
   * dm_messages.sender_key / recipient_key are plain integers, not foreign
   * keys: a message names the keys it was sealed to, and an account removal
   * that takes the keys with it must not be blocked by -- or cascade through
   * -- the other person's half of the history, which goes with the
   * conversation anyway.
   *
   * user_a < user_b makes "the conversation between these two" exactly one
   * row, so two people opening it at the same moment cannot make two.
   *
   * dm_reads is a high-water mark per person, which is all an unread count
   * needs and is the same on every device that person uses. It is never sent
   * to the other side: "seen" is something to opt into, not a default.
   *
   * kind = 'call' rows are written by the server itself -- "missed call",
   * "call, 5 minutes" -- from facts it already has; `meta` holds them as
   * plain JSON and `sealed` is null.
   */
  (db) => {
    db.exec(`
      CREATE TABLE user_keys (
        id         INTEGER PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        public_key TEXT    NOT NULL,
        wrapped    TEXT    NOT NULL,
        created_at INTEGER NOT NULL
      );
      CREATE INDEX user_keys_user ON user_keys(user_id, id DESC);

      CREATE TABLE dm_conversations (
        id         INTEGER PRIMARY KEY,
        user_a     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        user_b     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        created_at INTEGER NOT NULL,
        last_at    INTEGER NOT NULL,
        CHECK (user_a < user_b),
        UNIQUE (user_a, user_b)
      );
      CREATE INDEX dm_conversations_b ON dm_conversations(user_b);

      CREATE TABLE dm_messages (
        id              INTEGER PRIMARY KEY,
        conversation_id INTEGER NOT NULL REFERENCES dm_conversations(id) ON DELETE CASCADE,
        user_id         INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        kind            TEXT    NOT NULL DEFAULT 'text',
        sender_key      INTEGER,
        recipient_key   INTEGER,
        sealed          TEXT,
        meta            TEXT,
        attachment_hash TEXT    REFERENCES uploads(hash),
        created_at      INTEGER NOT NULL,
        edited_at       INTEGER
      );
      CREATE INDEX dm_messages_conversation ON dm_messages(conversation_id, id DESC);

      CREATE TABLE dm_reactions (
        message_id    INTEGER NOT NULL REFERENCES dm_messages(id) ON DELETE CASCADE,
        user_id       INTEGER NOT NULL REFERENCES users(id)       ON DELETE CASCADE,
        sender_key    INTEGER NOT NULL,
        recipient_key INTEGER NOT NULL,
        sealed        TEXT    NOT NULL,
        updated_at    INTEGER NOT NULL,
        PRIMARY KEY (message_id, user_id)
      );

      CREATE TABLE dm_reads (
        conversation_id INTEGER NOT NULL REFERENCES dm_conversations(id) ON DELETE CASCADE,
        user_id         INTEGER NOT NULL REFERENCES users(id)            ON DELETE CASCADE,
        last_read_id    INTEGER NOT NULL,
        PRIMARY KEY (conversation_id, user_id)
      );

      CREATE TABLE dm_blocks (
        blocker_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        blocked_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (blocker_id, blocked_id)
      );
    `);
  },

  /*
   * v13 -- replies, and what a message said before it was edited.
   *
   * reply_to is a plain integer, not a foreign key: the message answered
   * may be deleted later, and the reply has to survive that and say so,
   * not vanish with it or block the delete. A private conversation's reply
   * travels sealed inside the message, so dm_messages has no such column.
   *
   * The edit history reverses v10's call, on request: people asked to see
   * what a message said before, the way most chats now show it. The bargain
   * v10 was protecting still has a way out -- deleting a message takes every
   * version of it along (ON DELETE CASCADE), so words somebody really wants
   * gone can still go. Each row is a version that was REPLACED, with the
   * moment it was written; the current text stays where it always was.
   * A private conversation's versions are as sealed as the message.
   */
  (db) => {
    // A database from Harmony 3.5 already has it: see harmonyReplies below.
    if (!hasColumn(db, 'messages', 'reply_to')) {
      db.exec('ALTER TABLE messages ADD COLUMN reply_to INTEGER');
    }
    db.exec(`
      CREATE TABLE message_edits (
        id         INTEGER PRIMARY KEY,
        message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
        body       TEXT    NOT NULL,
        written_at INTEGER NOT NULL
      );
      CREATE INDEX message_edits_message ON message_edits(message_id, id);

      CREATE TABLE dm_message_edits (
        id            INTEGER PRIMARY KEY,
        message_id    INTEGER NOT NULL REFERENCES dm_messages(id) ON DELETE CASCADE,
        sender_key    INTEGER NOT NULL,
        recipient_key INTEGER NOT NULL,
        sealed        TEXT    NOT NULL,
        written_at    INTEGER NOT NULL
      );
      CREATE INDEX dm_message_edits_message ON dm_message_edits(message_id, id);
    `);
  },

  /*
   * v14 -- deleting a private conversation for yourself.
   *
   * A mark per person, beside the read mark it travels with: everything up
   * to cleared_id is gone for that person and still there for the other.
   * Something new brings the conversation back, starting from there. Once
   * both have cleared past a message nobody can see it any more, and it is
   * deleted for real.
   */
  (db) => {
    db.exec(`
      ALTER TABLE dm_reads ADD COLUMN cleared_id INTEGER NOT NULL DEFAULT 0;
    `);
  },

  /*
   * v15 -- search rows left behind by deleted channels.
   *
   * Deleting a channel cascaded to its messages but not to their rows in
   * messages_fts, which has no foreign key. Message ids are reused from the
   * top, so the next message after deleting the channel with the newest ones
   * collided with a leftover row, and no message could be posted anywhere.
   */
  (db) => {
    db.exec('DELETE FROM messages_fts WHERE rowid NOT IN (SELECT id FROM messages)');
  },

  /*
   * v16 -- banning an account.
   *
   * A mark on the row rather than deleting it, because the row is what keeps
   * the nickname taken: delete it and the same person registers again a
   * minute later under the same name. Everything they wrote stays, as it
   * would for somebody who simply stopped coming. NULL is not banned, which
   * is every account that already exists.
   */
  (db) => {
    db.exec('ALTER TABLE users ADD COLUMN banned_at INTEGER');
  },

  /*
   * v17 -- indexes under the deletes.
   *
   * Evicting a file makes SQLite check that no message still names it, and
   * removing an account finds, releases and deletes every message they
   * wrote -- and with no index on the column, each of those was a scan of
   * every message the server ever kept. Partial on the hashes: most
   * messages carry no file, and a lookup by hash never wants a NULL.
   */
  (db) => {
    db.exec(`
      CREATE INDEX messages_user ON messages(user_id);
      CREATE INDEX messages_attachment ON messages(attachment_hash) WHERE attachment_hash IS NOT NULL;
      CREATE INDEX dm_messages_attachment ON dm_messages(attachment_hash) WHERE attachment_hash IS NOT NULL;
    `);
  },

  /*
   * v18 -- Cirandinha's cache of tracks.
   *
   * A track fetched once (by yt-dlp, see music/library.js) is kept as an
   * ordinary upload, and this says which one: the source it came from
   * ("yt:<video id>") to the file's hash, so a song asked for again is not
   * downloaded again. The file is the cache and this is only its index -- a
   * row whose file has been swept to make room is ignored and made again.
   * The title and artist are kept for what was learned while downloading.
   * Upstream's loudness columns are left out: the client measures that itself.
   */
  (db) => {
    db.exec(`
      CREATE TABLE music_tracks (
        source_key  TEXT PRIMARY KEY,
        file_hash   TEXT NOT NULL,
        title       TEXT NOT NULL DEFAULT '',
        artist      TEXT NOT NULL DEFAULT '',
        duration_ms INTEGER,
        thumb_hash  TEXT,
        fetched_at  INTEGER NOT NULL
      );
    `);
  },

  /*
   * v19 -- the journal, for the year in review (journal.js, retro.js).
   *
   * Sessions in voice and in a game, and what Cirandinha played. Never read
   * by the live server. No foreign keys to users on purpose: a removed
   * account's hours still count in the server's own totals, and their rows
   * are dropped with the account (accounts.js) only where they would name them.
   *
   * And the name effect a person picks for their name (animated names).
   */
  (db) => {
    db.exec(`
      CREATE TABLE voice_sessions (
        id         INTEGER PRIMARY KEY,
        user_id    INTEGER NOT NULL,
        channel_id INTEGER NOT NULL,
        started_at INTEGER NOT NULL,
        ended_at   INTEGER NOT NULL
      );
      CREATE INDEX voice_sessions_started ON voice_sessions(started_at);
      CREATE TABLE activity_sessions (
        id         INTEGER PRIMARY KEY,
        user_id    INTEGER NOT NULL,
        name       TEXT NOT NULL,
        started_at INTEGER NOT NULL,
        ended_at   INTEGER NOT NULL
      );
      CREATE INDEX activity_sessions_started ON activity_sessions(started_at);
      CREATE TABLE music_plays (
        id         INTEGER PRIMARY KEY,
        channel_id INTEGER NOT NULL,
        source_key TEXT NOT NULL,
        title      TEXT NOT NULL DEFAULT '',
        artist     TEXT NOT NULL DEFAULT '',
        added_by   TEXT,
        played_at  INTEGER NOT NULL
      );
      CREATE INDEX music_plays_at ON music_plays(played_at);
      ALTER TABLE users ADD COLUMN name_fx TEXT;
    `);
  },

  /*
   * v20 -- indexes under the year in review.
   *
   * retro.js counts a year of messages and reactions by when they were
   * written, and neither table had an index on that: every count was a scan
   * of everything the server ever kept, years it was not asked about
   * included. The journal's tables got theirs in v19.
   */
  (db) => {
    db.exec(`
      CREATE INDEX messages_created ON messages(created_at);
      CREATE INDEX message_reactions_created ON message_reactions(created_at);
    `);
  },

  /*
   * v21 -- agents: tokens the owner gives to programs. See agents.js.
   *
   * The account behind an agent is an ordinary row in users, so that its
   * messages have an author, marked so that nothing takes it for a person.
   * Both tables go with that row.
   */
  (db) => {
    db.exec(`
      ALTER TABLE users ADD COLUMN is_agent INTEGER NOT NULL DEFAULT 0;
      CREATE TABLE agents (
        user_id      INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        token_hash   TEXT    NOT NULL UNIQUE,
        scopes       TEXT    NOT NULL,
        created_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
        created_at   INTEGER NOT NULL,
        last_used_at INTEGER
      );
      CREATE TABLE agent_actions (
        id      INTEGER PRIMARY KEY,
        user_id INTEGER NOT NULL REFERENCES agents(user_id) ON DELETE CASCADE,
        action  TEXT    NOT NULL,
        about   TEXT    NOT NULL,
        at      INTEGER NOT NULL
      );
      CREATE INDEX agent_actions_user ON agent_actions(user_id, id DESC);
    `);
  },
];

export const SCHEMA_VERSION = MIGRATIONS.length;

/**
 * Create the data directory, or explain exactly what to do and stop.
 *
 * Exiting is deliberate. A server that silently runs without persistence would
 * accept registrations, look healthy, and lose every account on restart -- a
 * far worse failure than refusing to start.
 */
export function ensureDataDir(dataDir) {
  try {
    mkdirSync(dataDir, { recursive: true, mode: 0o750 });
    // mkdirSync succeeds on a directory that already exists without telling us
    // anything about whether it can be written to, and a read-only bind mount
    // is exactly that case. So actually write something.
    const probe = join(dataDir, '.writable');
    writeFileSync(probe, '');
    unlinkSync(probe);
    return dataDir;
  } catch (err) {
    const why = err.code === 'EROFS'
      ? 'that path is on a read-only filesystem'
      : err.code === 'EACCES'
        ? `this process (uid ${typeof process.getuid === 'function' ? process.getuid() : '?'}) cannot write there`
        : err.message;

    console.error(`
[harmony] FATAL: cannot use the data directory ${dataDir}
[harmony]        ${why}

Harmony now stores accounts and channels in SQLite, so it needs one writable
directory. Nothing else about the hardening has to change.

  docker compose:  add a volume and keep read_only: true

      services:
        harmony:
          volumes:
            - harmony-data:/var/lib/harmony
      volumes:
        harmony-data:

  docker run:      add  -v harmony-data:/var/lib/harmony   (keep --read-only)

  bare metal:      the systemd unit sets StateDirectory=harmony-server, which
                   creates and owns /var/lib/harmony-server for you

A BIND mount keeps the host's ownership rather than the image's, so a bind-
mounted directory must be chown'd to uid 1000 yourself. A NAMED volume inherits
the image's ownership and needs nothing.

Set HARMONY_DATA_DIR to put it somewhere else.
`);
    process.exit(1);
  }
}

/**
 * Open the database and bring it up to the current schema version.
 *
 * @param {{dataDir: string, file?: string}} opts
 * @returns {DatabaseSync}
 */
export function openDatabase({ dataDir, file = 'harmony.db' }) {
  // A backup taken through a second connection holds a lock for a moment; wait it out
  // rather than fail the write with SQLITE_BUSY.
  const db = new DatabaseSync(join(dataDir, file), { timeout: 5000 });

  // WAL lets the MediaMTX auth hook read while a registration is writing.
  // Without it every write blocks every read, and the auth hook is on the path
  // of every publish and every read in the system.
  db.exec('PRAGMA journal_mode = WAL');

  // NORMAL rather than FULL: a crash can lose the last transaction, which for a
  // chat message on a friends' server is the right trade against an fsync per
  // write on an SD card.
  db.exec('PRAGMA synchronous = NORMAL');

  // Already the default in node:sqlite, unlike stock SQLite. Set anyway, so the
  // schema's ON DELETE CASCADE cannot quietly stop working if that changes.
  db.exec('PRAGMA foreign_keys = ON');

  migrate(db);
  return db;
}

function hasColumn(db, table, column) {
  return db.prepare(`PRAGMA table_info(${table})`).all().some((c) => c.name === column);
}

/*
 * Harmony, the line this server forked from, numbered its own v11: replies
 * (messages.reply_to), where ours is the microphone lock. Taken at its word,
 * a database from Harmony 3.5 or later would skip our v11 and then fail v13
 * on a column it already has. It is put back at v10 instead, so v11 adds the
 * lock and v13 leaves reply_to as it found it.
 */
function harmonyReplies(db, version) {
  return version === 11 && !hasColumn(db, 'channels', 'mic_locked') && hasColumn(db, 'messages', 'reply_to');
}

/**
 * Run `fn` inside one transaction: committed if it returns, rolled back and
 * rethrown if it throws. Whatever `fn` returns is returned, early returns
 * included, so a write that decides half way it has nothing to do still
 * commits the nothing it did.
 *
 * Synchronous only. node:sqlite is synchronous, and an `await` inside would
 * leave the transaction open for every other request to write into.
 */
export function transaction(db, fn) {
  db.exec('BEGIN');
  try {
    const out = fn();
    db.exec('COMMIT');
    return out;
  } catch (err) {
    db.exec('ROLLBACK');
    throw err;
  }
}

/** Run any migrations this database has not seen yet. */
export function migrate(db) {
  let [{ user_version: current }] = db.prepare('PRAGMA user_version').all();
  if (harmonyReplies(db, current)) {
    console.log('[db] a Harmony 3.5 database: taking its v11 as v10 plus replies');
    current = 10;
  }

  if (current > MIGRATIONS.length) {
    throw new Error(
      `database is at schema v${current} but this server only knows v${MIGRATIONS.length}. `
      + 'Downgrading is not supported -- restore a backup or run the newer server.',
    );
  }

  for (let v = current; v < MIGRATIONS.length; v += 1) {
    // Each migration is its own transaction: a failure half way leaves the
    // version untouched, so the next boot retries cleanly rather than starting
    // from a half-applied schema.
    try {
      transaction(db, () => {
        MIGRATIONS[v](db);
        // Not a bound parameter: PRAGMA does not accept one. v is a loop index
        // over a literal array, so there is nothing user-controlled here.
        db.exec(`PRAGMA user_version = ${v + 1}`);
      });
    } catch (err) {
      throw new Error(`migration to v${v + 1} failed: ${err.message}`);
    }
    console.log(`[db] migrated to schema v${v + 1}`);
  }
}

/** Small key/value store for things with exactly one row. */
export function meta(db) {
  const get = db.prepare('SELECT value FROM server_meta WHERE key = ?');
  const set = db.prepare(
    'INSERT INTO server_meta (key, value) VALUES (?, ?) '
    + 'ON CONFLICT(key) DO UPDATE SET value = excluded.value',
  );
  const del = db.prepare('DELETE FROM server_meta WHERE key = ?');
  return {
    get: (key) => get.get(key)?.value ?? null,
    set: (key, value) => { set.run(key, String(value)); },
    delete: (key) => { del.run(key); },
  };
}
