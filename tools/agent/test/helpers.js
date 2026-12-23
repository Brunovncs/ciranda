// A real server with an owner on it, and agents to act as.

import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

import { startServer } from '../../../server/test/helpers/harness.js';

const DOOR = 'open-sesame';
export const ALL = ['sounds', 'messages:read', 'messages:write'];
export const tool = (name) => resolve(import.meta.dirname, '..', name);

export async function setUp() {
  const harmony = await startServer({ prefix: 'harmony-tool-', env: { HARMONY_PASSWORD: DOOR } });
  const dir = mkdtempSync(join(tmpdir(), 'ciranda-agent-'));
  const { token } = (await harmony.api('/api/accounts/register', {
    password: DOOR, body: { nickname: 'boss', password: 'hunter22', ownerKey: harmony.ownerKey },
  })).body;
  const owner = (path, options = {}) => harmony.api(path, { token, password: DOOR, ...options });
  return {
    harmony,
    owner,
    dir,
    config: join(dir, 'config', 'servers.json'),
    makeAgent: async (name, scopes) => (await owner('/api/agents', { body: { name, scopes } })).body,
    /** A file that passes for audio: nothing on the way decodes it. */
    file: (name, contents = name) => {
      const path = join(dir, name);
      writeFileSync(path, `OggS fake audio ${contents}`);
      return path;
    },
    async tearDown() {
      await harmony.stop();
      rmSync(dir, { recursive: true, force: true });
    },
  };
}
