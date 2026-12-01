#!/usr/bin/env node
'use strict';

// Launcher for the bundled Reyin CLI. The platform package ships the binary next
// to the addon; the npm bin links here.

const { spawn } = require('node:child_process');
const { cliPath } = require('../lib/native.js');

let executable;
try {
  executable = cliPath();
} catch (error) {
  console.error('reyin: ' + (error && error.message ? error.message : error));
  process.exit(1);
}
if (!executable) {
  console.error('reyin: the bundled CLI is missing; reinstall the reyin package');
  process.exit(1);
}

const child = spawn(executable, process.argv.slice(2), { stdio: 'inherit' });
child.on('error', (error) => {
  console.error('reyin: ' + error.message);
  process.exit(1);
});
child.on('exit', (code, signal) => {
  if (signal) {
    process.kill(process.pid, signal);
    return;
  }
  process.exit(code === null ? 1 : code);
});
