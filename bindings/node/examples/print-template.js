#!/usr/bin/env node
'use strict';

// Print a template with data-merge records on the in-process simulator: one label per record.
// Run from this package: node examples/print-template.js

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const reyin = require('..');

(async () => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'reyin-node-example-'));
  const manager = await reyin.Manager.create({ dataDir, simulator: true });
  try {
    const printers = await manager.discover({ timeoutMs: 2000 });
    if (printers.length === 0) {
      throw new Error('the simulator exposed no printer');
    }
    const printer = await manager.printer(printers[0].id);
    const template = JSON.parse(
      fs.readFileSync(path.join(__dirname, 'hello-template.json'), 'utf8'),
    );
    const job = await printer.submit({
      label: template,
      data: [{ name: 'Ada' }, { name: 'Grace' }],
    });
    const info = await job.wait();
    console.log('template-print: ' + info.labelsConfirmed + ' labels ' + info.state);
    if (info.state !== 'completed' || info.labelsConfirmed !== 2) {
      process.exitCode = 1;
    }
  } finally {
    await manager.close();
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
})().catch((error) => {
  console.error('reyin example failed:', error);
  process.exit(1);
});
