// Harmony control server: the process. app.js builds the server; this
// listens, says where, and shuts it down cleanly when told to.

import { config } from './config.js';
import { createServer } from './app.js';

const { server, serverSettings, close, closeDatabase } = createServer(config);

// A failure to listen (the port taken, say) arrives here rather than as a
// throw. Carrying on would leave a process that looks up and answers nothing.
server.on('error', (err) => {
  console.error(`[harmony] cannot listen on ${config.host}:${config.port}: ${err.message}`);
  process.exit(1);
});

server.listen(config.port, config.host, () => {
  // The port as bound, not as asked for: HARMONY_PORT=0 takes any free one
  // (the tests do), and this line is how whoever started us learns which.
  console.log(`[harmony] control server on http://${config.host}:${server.address().port}`);
  console.log(config.signaling.auto
    ? `[harmony] clients will be sent to the host they connect to, as ${config.signalingBase.replace('localhost', '<host>')}`
    : `[harmony] clients will be sent to ${config.signalingBase}`);
  // serverSettings, not config: the owner may have changed the door from
  // the client, and a banner that reports the environment would be lying
  // about the server it just started.
  console.log(
    serverSettings.passwordRequired
      ? `[harmony] password required — ${config.maxLoginAttempts} tries, then ${config.lockoutMinutes.join('/')} minute lockouts`
      : '[harmony] NO PASSWORD SET — anyone who can reach this server can use it',
  );
  console.log(`[harmony] this server is called ${serverSettings.name}`);
});

/**
 * How long a shutdown waits for requests in flight before closing anyway.
 * Docker sends SIGKILL ten seconds after SIGTERM, and the database has to be
 * closed before that, not by it.
 */
const SHUTDOWN_GRACE_MS = 5000;

let stopping = false;

function finishShutdown() {
  try {
    closeDatabase();
  } catch (err) {
    console.warn(`[harmony] closing the database: ${err.message}`);
  }
  process.exit(0);
}

for (const signal of ['SIGINT', 'SIGTERM']) {
  process.on(signal, () => {
    if (stopping) return;
    stopping = true;
    console.log(`\n[harmony] ${signal} -- shutting down`);
    close();
    // server.close() only stops new connections and waits for the open ones,
    // and a client keeps one alive between polls for as long as it likes, so
    // on its own this waited out Docker's patience and the SIGKILL closed the
    // database instead. Idle ones go now, busy ones when they finish or the
    // grace runs out, whichever is first.
    server.close(finishShutdown);
    server.closeIdleConnections();
    setTimeout(() => {
      console.warn('[harmony] requests still open after the grace; closing anyway');
      server.closeAllConnections();
      finishShutdown();
    }, SHUTDOWN_GRACE_MS);
  });
}
