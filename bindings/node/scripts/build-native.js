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

// A release build runs cargo through the shared path-remap wrapper, so the
// addon and the CLI hold no home folder, cargo registry or checkout path. It
// needs bash (Git Bash on Windows).
const remap = path.join(repoRoot, 'scripts', 'release-remap.sh');

// `bash` on a Windows PATH may be WSL's, which cannot run the remap script on this checkout.
// Git Bash reports MINGW or MSYS.
function requireGitBash() {
  if (process.platform !== 'win32') {
    return;
  }
  let kernel = '';
  try {
    kernel = execFileSync('bash', ['-c', 'uname -s'], { encoding: 'utf8' }).trim();
  } catch (error) {
    // Handled below, with the same message as a wrong bash.
  }
  if (!/^(MINGW|MSYS)/.test(kernel)) {
    throw new Error(
      'a release build needs Git Bash first on PATH (found: ' + (kernel || 'no bash') + '); WSL bash is not supported',
    );
  }
}
if (release) {
  requireGitBash();
}

// Drop the linker's debug records (macOS release only): they name every object file by its
// build path. The bundle script for the macOS app does the same.
function stripDebugRecords(file) {
  if (release && process.platform === 'darwin') {
    execFileSync('strip', ['-S', file], { stdio: 'inherit' });
    console.log('stripped ' + path.relative(nodeRoot, file));
  }
}

function run(args) {
  const [command, commandArgs] = release
    ? ['bash', [remap, repoRoot, cargo, ...args]]
    : [cargo, args];
  console.log('> ' + [command, ...commandArgs].join(' '));
  execFileSync(command, commandArgs, { cwd: repoRoot, stdio: 'inherit' });
}

const nativeDir = path.join(nodeRoot, 'native');
fs.mkdirSync(nativeDir, { recursive: true });

const addonArgs = ['build', '-p', 'reyin-node'];
if (release) {
  addonArgs.push('--release');
}
run(addonArgs);

const ADDON_FILE = {
  darwin: 'libreyin_node.dylib',
  win32: 'reyin_node.dll',
}[process.platform] || 'libreyin_node.so';
const addonSource = path.join(targetDir, ADDON_FILE);
if (!fs.existsSync(addonSource)) {
  throw new Error('built native library not found: ' + addonSource);
}
const addonDest = path.join(nativeDir, 'reyin_node.node');
fs.copyFileSync(addonSource, addonDest);
stripDebugRecords(addonDest);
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
stripDebugRecords(cliDest);
console.log('staged ' + path.relative(nodeRoot, cliDest));
