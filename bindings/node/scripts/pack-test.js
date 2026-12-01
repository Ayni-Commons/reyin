#!/usr/bin/env node
'use strict';

// Local npm pack/install test: build the two host tarballs, install them into a
// clean project, and prove both the full API and the bundled CLI print on the
// simulator. The install exercises npm's optionalDependencies resolution: the
// host platform tarball satisfies its entry and the other (unpublished) target
// packages are optional, so npm may report them as skipped. Nothing is
// published.

const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const nodeRoot = path.resolve(__dirname, '..');
const { run: runNpm } = require('./npm-cli.js');

function run(command, args, options) {
  return execFileSync(command, args, {
    encoding: 'utf8',
    ...options,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
}

function main() {
  run(
    process.execPath,
    [path.join(nodeRoot, 'scripts', 'pack.js')].concat(
      process.argv.slice(2),
    ),
    { cwd: nodeRoot },
  );
  const manifest = JSON.parse(
    fs.readFileSync(path.join(nodeRoot, 'dist', 'pack-manifest.json'), 'utf8'),
  );
  const project = fs.mkdtempSync(path.join(os.tmpdir(), 'reyin-pack-test-'));
  try {
    fs.writeFileSync(
      path.join(project, 'package.json'),
      JSON.stringify(
        { name: 'reyin-pack-test', version: '0.0.0', private: true },
        null,
        2,
      ) + '\n',
    );
    console.log('installing ' + path.basename(manifest.main) + ' into ' + project);
    runNpm(
      'npm',
      [
        'install',
        '--no-audit',
        '--no-fund',
        '--no-save',
        '--fetch-retries=0',
        '--fetch-timeout=15000',
        manifest.platformPackage,
        manifest.main,
      ],
      {
        cwd: project,
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'pipe'],
      },
    );
    fs.copyFileSync(
      path.join(nodeRoot, 'scripts', 'installed-check.cjs'),
      path.join(project, 'verify.cjs'),
    );
    fs.copyFileSync(
      path.join(nodeRoot, 'scripts', 'installed-esm-check.mjs'),
      path.join(project, 'installed-esm-check.mjs'),
    );
    const output = run(process.execPath, [path.join(project, 'verify.cjs')], {
      cwd: project,
    });
    console.log(output.trim());
    console.log('pack/install test passed (' + manifest.platform + ')');
  } finally {
    fs.rmSync(project, { recursive: true, force: true });
  }
}

try {
  main();
} catch (error) {
  console.error('pack/install test failed:');
  console.error(error.stdout || '');
  console.error(error.stderr || error.message);
  process.exit(1);
}
