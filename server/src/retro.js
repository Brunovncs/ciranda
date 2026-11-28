// The year in review: what a server's people did together in a year, worked out from what is
// already kept (messages, reactions) and from the journal (journal.js: hours in voice, games,
// songs), for whoever asks -- the server's numbers and their own.
//
// Everything is counted in the asker's local time (`tzMinutes`, what their clock is ahead of UTC),
// so "the night owl" is whoever writes between midnight and five where the asker lives. On a
// friends' server that is everybody's clock, near enough.
//
// The journal began on the day this shipped, so the hours are "since" its first row; the reply
// says when that was, and the client says so rather than pretending to a whole year.

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
/** How many of each list are sent. */
const TOP = 5;
/** Midnight to five in the morning: the night owl's hours. */
const NIGHT = [0, 5];

/**
 * @param {import('node:sqlite').DatabaseSync} db
 * @param {{year: number, tzMinutes: number, userId: number, now?: number}} opts
 */
export function yearInReview(db, { year, tzMinutes, userId, now = Date.now() }) {
  const off = tzMinutes * 60_000;
  // The year's bounds in the asker's time, as UTC milliseconds.
  const from = Date.UTC(year, 0, 1) - off;
  const to = Math.min(Date.UTC(year + 1, 0, 1) - off, now);
  const all = (sql, ...args) => db.prepare(sql).all(...args);
  const one = (sql, ...args) => db.prepare(sql).get(...args);

  // Only people still here, and not banned: a removed account's id may belong to somebody else.
  const people = new Set(all('SELECT id FROM users WHERE banned_at IS NULL').map((r) => r.id));
  const known = (id) => people.has(id);

  // --------------------------------------------------------------- messages
  /*
   * Counted by SQLite, not here. This used to read every message of the year,
   * bodies and all, to count them in a Map: a year of a busy server held in
   * memory for one request. Each count is a GROUP BY now, over the
   * created_at index, and the one body anybody sees -- your first message --
   * is the only one read. Ties come out in the order the messages were
   * written (MIN(id)), as the Map's first-seen order had them.
   */
  const params = { from, to, off, me: userId };
  const bind = (sql) => Object.fromEntries(Object.entries(params).filter(([k]) => sql.includes(`:${k}`)));
  const inYear = 'FROM messages m JOIN users u ON u.id = m.user_id '
    + 'WHERE u.banned_at IS NULL AND m.created_at >= :from AND m.created_at < :to';
  const hourSql = `((m.created_at + :off) % ${DAY} + ${DAY}) % ${DAY} / ${HOUR}`;
  /** COUNT(*) by `key`, biggest first, as a Map (whose order ranked() keeps for ties). */
  const counted = (key, where = '') => {
    const sql = `SELECT ${key} AS k, COUNT(*) AS n ${inYear} ${where} GROUP BY k ORDER BY n DESC, MIN(m.id)`;
    return new Map(db.prepare(sql).all(bind(sql)).map((r) => [r.k, r.n]));
  };

  const byUser = counted('m.user_id');
  const byChannel = counted('m.channel_id');
  const byDay = counted(`date((m.created_at + :off) / 1000, 'unixepoch')`);
  const nightByUser = counted('m.user_id', `AND ${hourSql} >= ${NIGHT[0]} AND ${hourSql} < ${NIGHT[1]}`);
  const byHour = new Array(24).fill(0);
  for (const [hour, n] of counted(hourSql)) byHour[hour] = n;
  const messageCount = [...byUser.values()].reduce((x, y) => x + y, 0);

  const channelNames = new Map(all('SELECT id, name FROM channels').map((c) => [c.id, c.name]));
  const chatters = ranked(byUser);
  const busiestChannel = ranked(byChannel).find(([id]) => channelNames.has(id));
  const busiestDay = ranked(byDay)[0];

  // --------------------------------------------------------------- reactions
  const reactionsIn = 'FROM message_reactions r JOIN users u ON u.id = r.user_id '
    + 'WHERE u.banned_at IS NULL AND r.created_at >= :from AND r.created_at < :to';
  const reactionCounts = (where = '') => {
    const sql = `SELECT r.emoji AS k, COUNT(*) AS n ${reactionsIn} ${where} GROUP BY k ORDER BY n DESC, MIN(r.rowid)`;
    return new Map(db.prepare(sql).all(bind(sql)).map((r) => [r.k, r.n]));
  };
  const byEmoji = reactionCounts();
  const reactionCount = [...byEmoji.values()].reduce((x, y) => x + y, 0);
  const topReactions = ranked(byEmoji).slice(0, TOP).map(([emoji, n]) => ({ emoji, n }));

  // --------------------------------------------------------------- voice
  const sessions = all(
    'SELECT user_id AS userId, channel_id AS channelId, started_at AS a, ended_at AS b FROM voice_sessions '
    + 'WHERE ended_at > ? AND started_at < ?',
    from, to,
  )
    .filter((s) => known(s.userId))
    .map((s) => ({ ...s, a: Math.max(s.a, from), b: Math.min(s.b, to) }))
    .filter((s) => s.b > s.a);
  const voiceByUser = sum(sessions, (s) => s.userId, (s) => s.b - s.a);
  const voiceMs = [...voiceByUser.values()].reduce((x, y) => x + y, 0);
  const pairs = overlaps(sessions);
  const hangout = longestHangout(sessions);

  // --------------------------------------------------------------- games
  const plays = all(
    'SELECT user_id AS userId, name, started_at AS a, ended_at AS b FROM activity_sessions WHERE ended_at > ? AND started_at < ?',
    from, to,
  )
    .filter((s) => known(s.userId))
    .map((s) => ({ ...s, a: Math.max(s.a, from), b: Math.min(s.b, to) }))
    .filter((s) => s.b > s.a);
  const gameMs = sum(plays, (s) => s.name, (s) => s.b - s.a);
  const gamePlayers = new Map();
  for (const s of plays) {
    if (!gamePlayers.has(s.name)) gamePlayers.set(s.name, new Set());
    gamePlayers.get(s.name).add(s.userId);
  }
  const gamerMs = sum(plays, (s) => s.userId, (s) => s.b - s.a);

  // --------------------------------------------------------------- Cirandinha
  const songs = all(
    'SELECT title, artist, added_by AS addedBy FROM music_plays WHERE played_at >= ? AND played_at < ?',
    from, to,
  );
  const songCounts = new Map();
  for (const s of songs) {
    const key = `${s.title}\u0000${s.artist}`;
    const was = songCounts.get(key) ?? { title: s.title, artist: s.artist, n: 0 };
    was.n += 1;
    songCounts.set(key, was);
  }
  const djs = ranked(count(songs.filter((s) => s.addedBy), (s) => s.addedBy));

  // --------------------------------------------------------------- since when the journal knows
  const firstOf = (table, column) => one(`SELECT MIN(${column}) AS at FROM ${table}`)?.at ?? null;
  const since = {
    voice: firstOf('voice_sessions', 'started_at'),
    games: firstOf('activity_sessions', 'started_at'),
    music: firstOf('music_plays', 'played_at'),
  };

  // --------------------------------------------------------------- yours
  const myRank = chatters.findIndex(([id]) => id === userId);
  const myChannel = ranked(counted('m.channel_id', 'AND m.user_id = :me')).find(([id]) => channelNames.has(id));
  const firstSql = `SELECT m.created_at AS at, m.channel_id AS channelId, m.body ${inYear} AND m.user_id = :me `
    + 'ORDER BY m.created_at, m.id LIMIT 1';
  const first = db.prepare(firstSql).get(bind(firstSql));
  const myReaction = ranked(reactionCounts('AND r.user_id = :me'))[0];
  const myGames = ranked(sum(plays.filter((s) => s.userId === userId), (s) => s.name, (s) => s.b - s.a));
  const myPartner = pairs
    .filter((p) => p.a === userId || p.b === userId)
    .map((p) => ({ userId: p.a === userId ? p.b : p.a, ms: p.ms }))[0] ?? null;

  return {
    year,
    since,
    server: {
      messages: messageCount,
      writers: byUser.size,
      topChatters: chatters.slice(0, TOP).map(([id, n]) => ({ userId: id, n })),
      busiestChannel: busiestChannel ? { channelId: busiestChannel[0], name: channelNames.get(busiestChannel[0]), n: busiestChannel[1] } : null,
      busiestDay: busiestDay ? { date: busiestDay[0], n: busiestDay[1] } : null,
      byHour,
      nightOwl: ranked(nightByUser)[0] ? { userId: ranked(nightByUser)[0][0], n: ranked(nightByUser)[0][1] } : null,
      topReactions,
      reactions: reactionCount,
      voiceMs,
      topTalkers: ranked(voiceByUser).slice(0, TOP).map(([id, ms]) => ({ userId: id, ms })),
      topPair: pairs[0] ?? null,
      longestHangout: hangout ? { ...hangout, name: channelNames.get(hangout.channelId) ?? null } : null,
      games: ranked(gameMs).slice(0, TOP).map(([name, ms]) => ({ name, ms, players: gamePlayers.get(name)?.size ?? 0 })),
      topGamer: ranked(gamerMs)[0] ? { userId: ranked(gamerMs)[0][0], ms: ranked(gamerMs)[0][1] } : null,
      songsPlayed: songs.length,
      topSongs: [...songCounts.values()].sort((x, y) => y.n - x.n).slice(0, TOP),
      topDj: djs[0] ? { nickname: djs[0][0], n: djs[0][1] } : null,
    },
    me: {
      messages: byUser.get(userId) ?? 0,
      rank: myRank >= 0 ? myRank + 1 : null,
      topChannel: myChannel ? { channelId: myChannel[0], name: channelNames.get(myChannel[0]), n: myChannel[1] } : null,
      firstMessage: first ? { at: first.at, channelId: first.channelId, body: excerpt(first.body) } : null,
      nightMessages: nightByUser.get(userId) ?? 0,
      topReaction: myReaction ? { emoji: myReaction[0], n: myReaction[1] } : null,
      voiceMs: voiceByUser.get(userId) ?? 0,
      topGame: myGames[0] ? { name: myGames[0][0], ms: myGames[0][1] } : null,
      gameMs: myGames.reduce((x, [, ms]) => x + ms, 0),
      partner: myPartner,
    },
  };
}

// ------------------------------------------------------------------ helpers

function count(rows, key) {
  const out = new Map();
  for (const r of rows) out.set(key(r), (out.get(key(r)) ?? 0) + 1);
  return out;
}

function sum(rows, key, value) {
  const out = new Map();
  for (const r of rows) out.set(key(r), (out.get(key(r)) ?? 0) + value(r));
  return out;
}

/** A map's entries, biggest first; ties keep their first-seen order. */
function ranked(map) {
  return [...map].sort((x, y) => y[1] - x[1]);
}

function excerpt(body) {
  const text = String(body ?? '').replace(/\s+/g, ' ').trim();
  return [...text].length > 140 ? `${[...text].slice(0, 139).join('')}…` : text;
}

/**
 * Time each two people spent in the same voice channel at once, most first.
 * @returns {{a: number, b: number, ms: number}[]}
 */
export function overlaps(sessions) {
  const byChannel = new Map();
  for (const s of sessions) {
    if (!byChannel.has(s.channelId)) byChannel.set(s.channelId, []);
    byChannel.get(s.channelId).push(s);
  }
  const total = new Map();
  for (const list of byChannel.values()) {
    for (let i = 0; i < list.length; i += 1) {
      for (let j = i + 1; j < list.length; j += 1) {
        const [x, y] = [list[i], list[j]];
        if (x.userId === y.userId) continue;
        const ms = Math.min(x.b, y.b) - Math.max(x.a, y.a);
        if (ms <= 0) continue;
        const [a, b] = x.userId < y.userId ? [x.userId, y.userId] : [y.userId, x.userId];
        const key = `${a}:${b}`;
        total.set(key, { a, b, ms: (total.get(key)?.ms ?? 0) + ms });
      }
    }
  }
  return [...total.values()].sort((x, y) => y.ms - x.ms);
}

/**
 * The longest unbroken stretch with two people or more in one voice channel: when it began, how
 * long it lasted and everybody who passed through it.
 */
export function longestHangout(sessions) {
  const byChannel = new Map();
  for (const s of sessions) {
    if (!byChannel.has(s.channelId)) byChannel.set(s.channelId, []);
    byChannel.get(s.channelId).push(s);
  }
  let best = null;
  for (const [channelId, list] of byChannel) {
    // Joins before leaves at the same instant, so a hand-over keeps the stretch going.
    const edges = list.flatMap((s) => [{ at: s.a, d: 1, s }, { at: s.b, d: -1, s }])
      .sort((x, y) => x.at - y.at || y.d - x.d);
    let here = 0;
    let start = null;
    let who = new Set();
    const live = new Set();
    for (const e of edges) {
      if (e.d > 0) live.add(e.s);
      else live.delete(e.s);
      here += e.d;
      if (here >= 2 && start === null) {
        start = e.at;
        who = new Set([...live].map((s) => s.userId));
      } else if (here >= 2) {
        for (const s of live) who.add(s.userId);
      } else if (here < 2 && start !== null) {
        const ms = e.at - start;
        if (!best || ms > best.ms) best = { channelId, startedAt: start, ms, people: [...who] };
        start = null;
      }
    }
  }
  return best;
}
