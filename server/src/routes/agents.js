// Agents: the gate every agent's request goes through, and the owner's list of them.

import { AGENT_ROUTES, aboutLine, agentMay, isAgentToken, publicAgent } from '../agents.js';
import { ROLE } from '../accounts.js';
import { requireRole } from '../http/guards.js';
import { idParam, refuse, tooMany } from '../http/respond.js';
import { Throttle } from '../throttle.js';

/**
 * Who an agent's request is from, and whether it is one of the few an agent
 * may make. Mounted ahead of the door: the owner handed the token out, so it
 * stands in for the door password -- which is why everything not named in
 * AGENT_ROUTES is refused here, and not left to the routes. Behind the door
 * there are some that ask for no login at all, registering among them.
 */
export function mountAgentGate(app, { agents, soundpad, channels }) {
  /** Requests per agent: a loop gone wrong should not be the Pi's whole day, nor everyone's chat. */
  const requests = new Throttle({ burst: 60, perSecond: 5 });
  const changes = new Throttle({ burst: 20, perSecond: 1 / 2 });

  app.use('/api', (req, res, next) => {
    const header = req.get('authorization') ?? '';
    const token = header.startsWith('Bearer ') ? header.slice(7) : '';
    if (!isAgentToken(token)) return next();

    // A body left unread would hold the connection: see routes/uploads.js.
    const no = (code) => {
      if (!req.complete) res.set('Connection', 'close');
      return refuse(res, code);
    };
    const agent = agents.resolve(token);
    if (!agent) return no('bad_agent_token');

    const path = req.baseUrl + req.path;
    const route = AGENT_ROUTES.find((r) => r.method === req.method && r.path.test(path));
    if (!route) return no('not_for_agents');
    if (!agentMay(agent, route)) return no('missing_scope');

    const gates = route.action ? [requests, changes] : [requests];
    for (const throttle of gates) {
      const gate = throttle.take(agent.user_id);
      if (!gate.allowed) {
        if (!req.complete) res.set('Connection', 'close');
        return tooMany(res, gate);
      }
    }

    if (route.action) {
      const id = Number(route.path.exec(path)[1]);
      const about = aboutLine(route.about(id, req.body, { soundpad, channels }));
      // 'close' and not 'finish', which never comes for a caller that hung up once the thing was done.
      res.on('close', () => {
        if (res.statusCode >= 400) return;
        // After the answer: a throw here has nobody to go to, and would end the process.
        try {
          agents.note(agent.user_id, route.action, about);
          console.log(`[agents] ${agent.nickname}: ${route.action} ${about}`);
        } catch (err) {
          console.warn(`[agents] could not keep ${route.action} by ${agent.nickname}: ${err.message}`);
        }
      });
    }

    req.agent = agent;
    req.user = { id: agent.user_id, nickname: agent.nickname, display_name: agent.display_name, role: ROLE.member };
    return next();
  });
}

/**
 * @param {import('express').Express} app
 * @param {object} deps  see createServer
 */
export function mountAgents(app, { agents, realtime, serverSettings }) {
  /** An agent asking who it is. The gate lets nobody else through to it with req.agent set. */
  app.get('/api/agent', (req, res) => {
    if (!req.agent) return refuse(res, 'bad_agent_token');
    const { nickname, name, scopes } = publicAgent(req.agent);
    return res.json({ agent: { nickname, name, scopes }, server: { name: serverSettings.name } });
  });

  // The owner's alone: a token outlives the role of whoever made it, so an
  // admin making one would keep a way in after being demoted.
  const owner = requireRole(ROLE.owner);

  app.get('/api/agents', owner, (_req, res) => {
    res.json({ agents: agents.list().map(publicAgent) });
  });

  app.post('/api/agents', owner, (req, res) => {
    const result = agents.create({ name: req.body?.name, scopes: req.body?.scopes, createdBy: req.user.id });
    if (!result.ok) return refuse(res, result.error, { about: 'agent' });
    realtime.announceUser(result.user);
    console.log(`[agents] ${result.agent.nickname} added by ${req.user.nickname}: ${result.agent.scopes}`);
    return res.status(201).json({ agent: publicAgent(result.agent), token: result.token });
  });

  app.post('/api/agents/:id/revoke', owner, (req, res) => {
    const result = agents.revoke(idParam(req));
    if (!result.ok) return refuse(res, result.error);
    realtime.broadcastAccounts();
    console.log(`[agents] ${result.agent.nickname} revoked by ${req.user.nickname}`);
    return res.json({ ok: true });
  });
}
