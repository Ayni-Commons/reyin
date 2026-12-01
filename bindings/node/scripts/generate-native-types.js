#!/usr/bin/env node
'use strict';

// Regenerate generated/native.d.ts from the #[napi] declarations in src/lib.rs.
// This requires @napi-rs/cli and a cargo build, and is a development tool only:
// the committed snapshot lets tsc/tsd run without rebuilding the addon.

const path = require('node:path');

const { run } = require('./npm-cli.js');

const nodeRoot = path.resolve(__dirname, '..');
run(
  'npx',
  ['napi', 'build', 'native', '--dts', '../generated/native.d.ts'],
  { cwd: nodeRoot, stdio: 'inherit' },
);
console.log('regenerated generated/native.d.ts');
