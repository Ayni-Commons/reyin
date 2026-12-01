#!/usr/bin/env node
'use strict';

// Build the napi addon and the CLI bundle, then stage both in native/.
// Usage: node scripts/build-native.js [--release]
//
// cargo must be on PATH. This is the source-build path used by the tests and by
// the packaging script; published packages ship prebuilt binaries instead.

const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

const { executableName } = require('../lib/native.js');

const release = process.argv.includes('--release');
const nodeRoot = path.resolve(__dirname, '..');
const repoRoot = path.resolve(nodeRoot, '..', '..');
const cargo = process.env.CARGO || 'cargo';
const targetRoot =
  process.env.CARGO_TARGET_DIR || path.join(repoRoot, 'target');
const targetDir = path.join(targetRoot, release ? 'release' : 'debug');

function run(args) {
  console.log('> ' + [cargo, ...args].join(' '));
  execFileSync(cargo, args, { cwd: repoRoot, stdio: 'inherit' });
}

const nativeDir = path.join(nodeRoot, 'native');
fs.mkdirSync(nativeDir, { recursive: true });

const addonArgs = ['build', '-p', 'reyin-node'];
if (release) {
  addonArgs.push('--release');
}
run(addonArgs);

const addonCandidates = [
  'libreyin_node.dylib',
  'libreyin_node.so',
  'reyin_node.dll',
].map((name) => path.join(targetDir, name));
const addonSource = addonCandidates.find((candidate) => fs.existsSync(candidate));
if (!addonSource) {
  throw new Error(
    'built native library not found; looked in:\n  ' + addonCandidates.join('\n  '),
  );
}
const addonDest = path.join(nativeDir, 'reyin_node.node');
fs.copyFileSync(addonSource, addonDest);
console.log('staged ' + path.relative(nodeRoot, addonDest));

const cliArgs = ['build', '-p', 'reyin-cli'];
if (release) {
  cliArgs.push('--release');
}
run(cliArgs);

const cliSource = path.join(targetDir, executableName());
if (!fs.existsSync(cliSource)) {
  throw new Error('built CLI not found: ' + cliSource);
}
const cliDest = path.join(nativeDir, executableName());
fs.copyFileSync(cliSource, cliDest);
fs.chmodSync(cliDest, 0o755);
console.log('staged ' + path.relative(nodeRoot, cliDest));
