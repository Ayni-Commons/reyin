import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { describe, expect, it } from 'vitest';

import { root } from './helpers.js';

/** Run one example as a user would: `node examples/<name>` from the package root. */
function runExample(name) {
  return spawnSync(process.execPath, [path.join('examples', name)], {
    cwd: root,
    encoding: 'utf8',
  });
}

describe('examples end on the simulator', () => {
  it('prints the bundled label', () => {
    const run = runExample('print-to-simulator.js');
    expect(run.stderr).toBe('');
    expect(run.status).toBe(0);
    expect(run.stdout).toMatch(/printed .+: completed/);
  });

  it('prints a template with two records', () => {
    const run = runExample('print-template.js');
    expect(run.stderr).toBe('');
    expect(run.status).toBe(0);
    expect(run.stdout).toContain('template-print: 2 labels completed');
  });
});
