// Who may do what, as Express middleware.
//
// The session middleware never refuses on its own: plenty of routes are
// usable logged out, so a route says what it needs by putting one of these in
// front of itself. That keeps "who may do this" on the line that registers
// the thing being done.

import { STAFF, isStaff } from '../accounts.js';
import { LOGIN_REQUIRED, idParam, refuse } from './respond.js';

export function requireLogin(req, res, next) {
  if (!req.user) return refuse(res, LOGIN_REQUIRED);
  return next();
}

export const requireRole = (...roles) => (req, res, next) => {
  if (!req.user) return refuse(res, LOGIN_REQUIRED);
  // An agent has no role: it got here because AGENT_ROUTES lets it, scope and all.
  if (req.agent) return next();
  if (!roles.includes(req.user.role)) return refuse(res, 'forbidden');
  return next();
};

/** Owner or admin: the channel list, the soundpad, the storage figures. */
export const requireStaff = requireRole(...STAFF);

/**
 * The guards that need the channels and the messages in them.
 *
 * Readability is the one rule all of these share, and it used to be asked a
 * little differently by every route that needed it: some answered a message
 * in a channel you cannot read with no_such_channel and some with
 * no_such_message, and deleting one did not ask at all -- so somebody with
 * no grant could delete in a password channel they cannot even see, by id.
 *
 * @param {{channels: import('../channels.js').Channels, chat: import('../chat.js').Chat}} deps
 */
export function channelGuards({ channels, chat }) {
  /** The channel in `:id`, if the caller may read it, as req.channel. */
  const readableChannel = (req, res, next) => {
    const channel = channels.get(idParam(req));
    if (!channel || !channels.mayRead(channel, req.user.id)) return refuse(res, 'no_such_channel');
    req.channel = channel;
    return next();
  };

  /**
   * The message in `:id`, as req.message, and the channel it is in, as
   * req.channel -- if the caller may read that channel. A message there is
   * the same 404 as one that does not exist: anything else would say that
   * the id is a message somewhere you are not let in.
   */
  const channelMessage = (req, res, next) => {
    const message = chat.get(idParam(req));
    const channel = message && channels.get(message.channel_id);
    if (!channel || !channels.mayRead(channel, req.user.id)) return refuse(res, 'no_such_message');
    req.message = message;
    req.channel = channel;
    return next();
  };

  return { readableChannel, channelMessage };
}

/** After channelMessage: only the person who wrote it. `message` says what they cannot do. */
export const ownMessage = (message) => (req, res, next) => (
  req.message.user_id === req.user.id ? next() : refuse(res, 'forbidden', { message })
);

/** After channelMessage: the person who wrote it, or staff. */
export const ownOrStaff = (message) => (req, res, next) => (
  req.message.user_id === req.user.id || isStaff(req.user) ? next() : refuse(res, 'forbidden', { message })
);
