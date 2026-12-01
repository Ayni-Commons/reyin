#!/usr/bin/env node
'use strict';

// Print the bundled hello label on the in-process simulator.
// Run from this package: node examples/print-to-simulator.js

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
    const label = JSON.parse(
      fs.readFileSync(path.join(__dirname, 'hello-label.json'), 'utf8'),
    );
    const media = JSON.parse(
      fs.readFileSync(path.join(__dirname, 'hello-media.json'), 'utf8'),
    );
    const png = await reyin.renderPreview(label, media, { dpi: 203, scale: 2 });
    const job = await printer.submit(
      { bytes: png, format: 'png' },
      { mediaSize: media.size, copies: 1 },
    );
    const info = await job.wait();
    console.log('printed ' + job.id + ': ' + info.state);
    if (info.state !== 'completed') {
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
