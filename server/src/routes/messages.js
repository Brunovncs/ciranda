// A channel's messages: history, posting, pins, edits, files, deleting,
// reactions and search.

import { mentionedNames, mentionsIn, publicMessage, publicReply } from '../chat.js';
import { channelGuards, ownMessage, ownOrStaff, requireLogin } from '../http/guards.js';
import { refuse, tooMany } from '../http/respond.js';
import { Throttle } from '../throttle.js';
import { EVENTS } from '../types.js';

/**
 * @param {import('express').Express} app
 * @param {object} deps  see createServer
 */
export function mountMessages(app, { accounts, channels, chat, realtime }) {
  const { readableChannel, channelMessage } = channelGuards({ channels, chat });

  /*
   * Searches per person. A search is a full-text query, or a LIKE over every
   * message in the channel when the words will not make one, and each answer
   * is a page of messages with their reactions looked up; a script asking in
   * a loop would have the Pi doing nothing else. The client asks a quarter of
   * a second after typing stops, so somebody typing never meets this.
   */
  const searchThrottle = new Throttle({ burst: 20, perSecond: 2 });

  /**
   * publicMessage over a list, with its reactions, its mentions and what it
   * answers attached.
   *
   * Here rather than inside publicMessage because all three need something it
   * has not got, and each is one query for the whole page: the reactions, the
   * messages the page's replies answer, and the ids of the nicknames the page
   * calls -- only those, so a message that names nobody reads nothing.
   *
   * EVERY route that hands a client a message goes through this. A field
   * missing from one of them and present in another is the worst case: the
   * client draws it from the pushed copy and then loses it on the next
   * refresh, which looks like the feature working intermittently.
   */
  function forClient(messages) {
    const list = [].concat(messages).filter(Boolean);
    const reactions = chat.reactionsFor(list.map((m) => m.id));
    const answered = chat.byIds(list.map((m) => m.reply_to).filter((id) => id != null));
    const ids = accounts.idsByNickname(list.flatMap((m) => mentionedNames(m.body)));
    const idOf = (nickname) => ids.get(nickname) ?? null;
    return list.map((m) => {
      const mentions = mentionsIn(m.body, idOf);
      // What a reply answers, as much as a reader needs to recognise it without
      // having that page loaded. Answering somebody tells them, as a mention would.
      const original = m.reply_to ? answered.get(m.reply_to) ?? null : null;
      if (original && original.user_id !== m.user_id && !mentions.userIds.includes(original.user_id)) {
        mentions.userIds.push(original.user_id);
      }
      const reply = m.reply_to ? publicReply(m.reply_to, original) : null;
      return publicMessage(m, reactions.get(m.id) ?? [], mentions, reply);
    });
  }

  const oneForClient = (message) => forClient([message])[0] ?? null;

  /**
   * Push something about a message to everyone who may read where it lives.
   *
   * An open channel is everybody, which is the plain broadcast. A password
   * channel is only the people holding a grant -- otherwise every message in
   * it reaches every connected client and is merely not drawn, which is not
   * the same thing as not being sent. It matters more now than it did: a
   * client that receives a message it cannot read would ring a mention bell
   * for a conversation it is not in.
   *
   * `channel` is the row the route already has; the grants are read once for
   * the push, not once per socket.
   */
  function toChannelReaders(channel, payload) {
    const readers = channels.readers(channel);
    if (!readers) return realtime.broadcast(payload);
    return realtime.broadcastWhere(payload, (user) => readers.has(user.id));
  }

  /**
   * A mention, to the background sockets of whoever it calls: the channel's
   * messages are broadcast only to the server on screen, so a phone kept in a
   * pocket would never hear of one. The channel's name comes along, as such a
   * socket has no list of channels to look it up in. The same readers as the
   * message itself: @everyone in a password channel calls only those inside.
   */
  function toMentioned(channel, message) {
    if (!message || (!message.mentionsEveryone && message.mentions.length === 0)) return;
    const readers = channels.readers(channel);
    const called = (user) => message.mentionsEveryone || message.mentions.includes(user.id);
    realtime.toBackground(
      { type: EVENTS.mention, message, channel: { id: channel.id, name: channel.name } },
      (user) => user.id !== message.userId && called(user) && (!readers || readers.has(user.id)),
    );
  }

  app.get('/api/channels/:id/messages', requireLogin, readableChannel, (req, res) => {
    const before = Number.parseInt(req.query.before ?? '', 10);
    res.json({
      messages: forClient(
        chat.history(req.channel.id, { before: Number.isFinite(before) ? before : undefined }),
      ),
      pinned: forClient(chat.pinned(req.channel.id)),
    });
  });

  app.post('/api/channels/:id/messages', requireLogin, readableChannel, (req, res) => {
    const result = chat.post({
      channelId: req.channel.id,
      user: req.user,
      body: req.body?.body,
      attachmentHash: req.body?.attachmentHash ?? null,
      attachmentName: req.body?.attachmentName ?? null,
      replyTo: req.body?.replyTo ?? null,
    });
    if (!result.ok) return refuse(res, result.error, { status: 400 });

    const message = oneForClient(result.message);
    toChannelReaders(req.channel, { type: EVENTS.message, message });
    toMentioned(req.channel, message);
    return res.status(201).json({ message });
  });

  // Pinning hands back the whole message: only for those who may read it.
  app.post('/api/messages/:id/pin', requireLogin, channelMessage, (req, res) => {
    const result = chat.setPinned(req.message.id, req.body?.pinned !== false);
    if (!result.ok) return refuse(res, result.error);
    const message = oneForClient(result.message);
    toChannelReaders(req.channel, { type: EVENTS.messageUpdated, message });
    return res.json({ message });
  });

  /**
   * Change what a message says.
   *
   * YOUR OWN ONLY, and an admin is not an exception -- which is the one
   * place this app's admin rules are narrower than for deleting. Deleting
   * somebody's message removes it and everyone can see that it is gone;
   * editing it would put words in their mouth under their name, and nothing
   * in the UI could tell the difference.
   */
  app.post(
    '/api/messages/:id/edit',
    requireLogin, channelMessage, ownMessage('You can only edit your own messages.'),
    (req, res) => {
      const result = chat.edit(req.message.id, req.body?.body);
      if (!result.ok) return refuse(res, result.error, { status: 400 });
      const message = oneForClient(result.message);
      toChannelReaders(req.channel, { type: EVENTS.messageUpdated, message });
      return res.json({ message });
    },
  );

  /** What a message said before each edit, for anybody who may read it. */
  app.get('/api/messages/:id/edits', requireLogin, channelMessage, (req, res) => {
    res.json({ versions: chat.versions(req.message.id) });
  });

  /**
   * Change the file on a message, or take it off.
   *
   * Your own only, the same rule editing follows and for the same reason:
   * swapping somebody's picture under their name is putting something in
   * their mouth, while deleting the message is visible to everyone.
   */
  app.post(
    '/api/messages/:id/attachment',
    requireLogin, channelMessage, ownMessage('You can only change your own messages.'),
    (req, res) => {
      const result = chat.setAttachment(req.message.id, {
        hash: req.body?.hash ?? null,
        name: req.body?.name ?? null,
      });
      if (!result.ok) {
        return refuse(res, result.error, result.error === 'empty_message' ? { about: 'attachment' } : {});
      }
      const message = oneForClient(result.message);
      toChannelReaders(req.channel, { type: EVENTS.messageUpdated, message });
      return res.json({ message });
    },
  );

  /*
   * Your own, or anybody's if you are staff. Checked BEFORE deleting,
   * obviously -- the first draft of this removed the row and then decided
   * whether it was allowed to. And only in a channel you can read, like
   * everything else here: this one used to skip that.
   */
  app.post(
    '/api/messages/:id/delete',
    requireLogin, channelMessage, ownOrStaff('Not your message.'),
    (req, res) => {
      const { id, channel_id: channelId } = req.message;
      const result = chat.remove(id);
      if (!result.ok) return refuse(res, result.error);
      toChannelReaders(req.channel, { type: EVENTS.messageDeleted, id, channelId });
      return res.json({ ok: true });
    },
  );

  /**
   * React, or take it back. One route, because it is one gesture.
   *
   * No permission check beyond being signed in and able to read the channel:
   * a reaction is the cheapest thing anybody can say, and the only person it
   * can be removed by is the one who left it.
   */
  app.post('/api/messages/:id/react', requireLogin, channelMessage, (req, res) => {
    const { id, channel_id: channelId } = req.message;
    const result = chat.react({
      messageId: id,
      userId: req.user.id,
      emoji: req.body?.emoji,
      on: req.body?.on !== false,
    });
    if (!result.ok) return refuse(res, result.error);

    toChannelReaders(req.channel, {
      type: EVENTS.messageReactions, id, channelId, reactions: result.reactions,
    });
    return res.json({ reactions: result.reactions });
  });

  app.get('/api/channels/:id/search', requireLogin, readableChannel, (req, res) => {
    const gate = searchThrottle.take(req.user.id);
    if (!gate.allowed) {
      return tooMany(res, gate, 'slow_down', 'Too many searches at once. Wait a moment and try again.');
    }
    const { mode, results } = chat.search(req.channel.id, req.query.q);
    return res.json({ mode, results: forClient(results) });
  });
}
