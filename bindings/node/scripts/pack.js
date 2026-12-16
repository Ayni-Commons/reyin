#!/usr/bin/env node
'use strict';

// Build a locally installable npm tarball for the host platform:
//
//   dist/tarballs/reyin-<version>.tgz             the main package
//   dist/tarballs/reyin-<platform>-<version>.tgz  the matching @reyin/<platform>
//
// Both manifests stay private unless `--npm-release` is given. No registry is
// touched and nothing is published. This is the local stand-in for a
// multi-platform CI build.

const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

const { executableName, platformKey } = require('../lib/native.js');
const { run: runNpm } = require('./npm-cli.js');
const { PLATFORM_META, parseArgs, buildNativeArgs, mainManifest, platformManifest } = require('./pack-manifests.js');

const nodeRoot = path.resolve(__dirname, '..');
const repoRoot = path.resolve(nodeRoot, '..', '..');
const distDir = path.join(nodeRoot, 'dist');
const mainDir = path.join(distDir, 'reyin');
const platformDir = path.join(distDir, 'platform');
const tarballDir = path.join(distDir, 'tarballs');

function copy(relative) {
  const source = path.join(nodeRoot, relative);
  const destination = path.join(mainDir, relative);
  fs.cpSync(source, destination, { recursive: true });
}

// Both licence texts (MIT OR Apache-2.0) and the bundled-asset attribution must accompany both
// publishable units (the addon embeds OFL fonts; PDFium is a runtime library on
// Linux/Windows).
const RUNTIME_NOTICES = ['LICENSE-APACHE', 'LICENSE-MIT', 'THIRD_PARTY_NOTICES'];

function copyNotices(destinationDir) {
  for (const name of RUNTIME_NOTICES) {
    const source = path.join(repoRoot, name);
    if (!fs.existsSync(source)) {
      throw new Error('required notice file is missing: ' + source);
    }
    fs.copyFileSync(source, path.join(destinationDir, name));
  }
}

function main() {
  // `release` is the cargo profile; `npmRelease` drops "private": true from the
  // packed manifests so the owner can `npm publish` them.
  const { release, npmRelease } = parseArgs(process.argv.slice(2));
  const key = platformKey();
  if (!key) {
    throw new Error(
      'this platform/architecture has no prebuilt target (' +
        process.platform +
        '/' +
        process.arch +
        '); only darwin-arm64 and glibc Linux/Windows targets are supported',
    );
  }
  const meta = PLATFORM_META[key];
  const pkg = JSON.parse(
    fs.readFileSync(path.join(nodeRoot, 'package.json'), 'utf8'),
  );

  execFileSync(
    process.execPath,
    [path.join(nodeRoot, 'scripts', 'build-native.js'), ...buildNativeArgs({ release })],
    { cwd: nodeRoot, stdio: 'inherit' },
  );

  fs.rmSync(distDir, { recursive: true, force: true });
  fs.mkdirSync(mainDir, { recursive: true });
  fs.mkdirSync(platformDir, { recursive: true });
  fs.mkdirSync(tarballDir, { recursive: true });

  // Main package: runtime files only, no dev dependencies or build scripts.
  for (const relative of [
    'index.js',
    'index.d.ts',
    'bin',
    'lib',
    'generated',
    'examples',
    'README.md',
  ]) {
    copy(relative);
  }
  copyNotices(mainDir);
  const mainPackage = mainManifest(pkg, { npmRelease });
  fs.writeFileSync(
    path.join(mainDir, 'package.json'),
    JSON.stringify(mainPackage, null, 2) + '\n',
  );

  // Platform package: the addon and the bundled CLI next to it.
  const platformPackage = platformManifest(pkg, {
    key,
    meta,
    files: ['reyin_node.node', executableName(), ...RUNTIME_NOTICES],
    npmRelease,
  });
  fs.writeFileSync(
    path.join(platformDir, 'package.json'),
    JSON.stringify(platformPackage, null, 2) + '\n',
  );
  fs.copyFileSync(
    path.join(nodeRoot, 'native', 'reyin_node.node'),
    path.join(platformDir, 'reyin_node.node'),
  );
  const cliSource = path.join(nodeRoot, 'native', executableName());
  const cliDestination = path.join(platformDir, executableName());
  fs.copyFileSync(cliSource, cliDestination);
  fs.chmodSync(cliDestination, 0o755);
  copyNotices(platformDir);

  // A release pack must hold an addon that still loads (its install name and any strip can break it).
  if (release) {
    const staged = path.join(platformDir, 'reyin_node.node');
    try {
      execFileSync(process.execPath, ['-e', 'require(process.argv[1])', staged], { stdio: 'pipe' });
    } catch (error) {
      throw new Error('the packed addon does not load: ' + staged + '\n' + (error.stderr || error.message));
    }
    console.log('load check passed: ' + staged);
  }

  for (const [directory, files] of [
    [mainDir, ['LICENSE-APACHE', 'LICENSE-MIT', 'THIRD_PARTY_NOTICES']],
    [
      platformDir,
      ['reyin_node.node', executableName(), 'LICENSE-APACHE', 'LICENSE-MIT', 'THIRD_PARTY_NOTICES'],
    ],
  ]) {
    for (const name of files) {
      if (!fs.existsSync(path.join(directory, name))) {
        throw new Error('staged package is missing ' + path.join(directory, name));
      }
    }
    runNpm('npm', ['pack', '--pack-destination', tarballDir], {
      cwd: directory,
      stdio: 'inherit',
    });
  }

  const tarballs = fs
    .readdirSync(tarballDir)
    .filter((name) => name.endsWith('.tgz'))
    .sort();
  const result = {
    platform: key,
    main: path.join(tarballDir, tarballs.find((name) => name === 'reyin-' + pkg.version + '.tgz')),
    platformPackage: path.join(
      tarballDir,
      tarballs.find((name) => name.startsWith('reyin-' + key + '-')),
    ),
  };
  for (const tarball of [result.main, result.platformPackage]) {
    if (!tarball || !fs.existsSync(tarball)) {
      throw new Error('expected tarball is missing: ' + tarball);
    }
  }
  fs.writeFileSync(
    path.join(distDir, 'pack-manifest.json'),
    JSON.stringify(result, null, 2) + '\n',
  );
  console.log('packaged ' + result.platform + ' tarballs in ' + tarballDir);
}

try {
  main();
} catch (error) {
  console.error('packaging failed:', error.message);
  process.exit(1);
}
