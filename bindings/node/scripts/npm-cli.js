'use strict';

// Run npm/npx without execFile('npm.cmd') on Windows: Node cannot launch
// .cmd/.bat shims that way (libuv only searches .com/.exe). Prefer the npm CLI
// JavaScript entry through the current Node binary, which works on every
// platform without shell quoting; on Windows fall back to cmd.exe when no
// npm-cli.js can be located. Windows execution is implemented but not exercised
// yet (macOS arm64 is the only platform checked locally).

const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

function candidateCli(name) {
  const npmCli =
    process.env.npm_execpath && process.env.npm_execpath.endsWith('.js')
      ? process.env.npm_execpath
      : null;
  if (npmCli && name === 'npm') {
    return npmCli;
  }
  if (npmCli) {
    const sibling = path.join(path.dirname(npmCli), name + '-cli.js');
    if (fs.existsSync(sibling)) {
      return sibling;
    }
  }
  const bundled = path.join(
    path.dirname(process.execPath),
    'node_modules',
    'npm',
    'bin',
    name + '-cli.js',
  );
  return fs.existsSync(bundled) ? bundled : null;
}

function invocation(name, args) {
  const cli = candidateCli(name);
  if (cli) {
    return { command: process.execPath, args: [cli, ...args] };
  }
  if (process.platform === 'win32') {
    const comspec = process.env.ComSpec || 'cmd.exe';
    const quote = (value) => '"' + String(value).replace(/"/g, '""') + '"';
    const line = [name + '.cmd', ...args].map(quote).join(' ');
    return { command: comspec, args: ['/d', '/s', '/c', line] };
  }
  return { command: name, args };
}

function run(name, args, options = {}) {
  const resolved = invocation(name, args);
  return execFileSync(resolved.command, resolved.args, options);
}

module.exports = { candidateCli, invocation, run };
