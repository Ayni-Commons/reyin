'use strict';

// Native addon and bundled-CLI loader.
//
// The published package resolves the prebuilt binary from an optional
// @reyin/<platform> package. A source checkout or an unpacked tarball falls back
// to native/ (populated by scripts/build-native.js).
//
// Intel macOS is intentionally not a target.

const fs = require('node:fs');
const path = require('node:path');

const PLATFORM_PACKAGES = {
  'darwin-arm64': '@reyin/darwin-arm64',
  'linux-x64-gnu': '@reyin/linux-x64-gnu',
  'linux-arm64-gnu': '@reyin/linux-arm64-gnu',
  'win32-x64-msvc': '@reyin/win32-x64-msvc',
  'win32-arm64-msvc': '@reyin/win32-arm64-msvc',
};

function glibcPresent() {
  if (typeof process.report !== 'object' || typeof process.report.getReport !== 'function') {
    // Node without report support: assume glibc, the common Linux case.
    return true;
  }
  const report = process.report.getReport();
  return Boolean(report && report.header && report.header.glibcVersionRuntime);
}

function platformKey(
  platform = process.platform,
  arch = process.arch,
  glibc = glibcPresent(),
) {
  if (platform === 'darwin') {
    return arch === 'arm64' ? 'darwin-arm64' : null; // no Intel macOS (R12)
  }
  if (platform === 'linux') {
    if (!glibc) {
      return null; // no musl target yet
    }
    if (arch === 'x64') return 'linux-x64-gnu';
    if (arch === 'arm64') return 'linux-arm64-gnu';
    return null;
  }
  if (platform === 'win32') {
    if (arch === 'x64') return 'win32-x64-msvc';
    if (arch === 'arm64') return 'win32-arm64-msvc';
  }
  return null;
}

function executableName(platform = process.platform) {
  return platform === 'win32' ? 'reyin.exe' : 'reyin';
}

function isMissingPackage(error, packageName) {
  return (
    error &&
    error.code === 'MODULE_NOT_FOUND' &&
    typeof error.message === 'string' &&
    error.message.includes(packageName)
  );
}

let cached = null;

function load() {
  if (cached) {
    return cached;
  }
  const packageRoot = path.join(__dirname, '..');
  const key = platformKey();
  const platformPackage = key ? PLATFORM_PACKAGES[key] : null;
  if (platformPackage) {
    try {
      const packageJson = require.resolve(platformPackage + '/package.json', {
        paths: [packageRoot],
      });
      const directory = path.dirname(packageJson);
      const cli = path.join(directory, executableName());
      cached = {
        binding: require(path.join(directory, 'reyin_node.node')),
        cli: fs.existsSync(cli) ? cli : null,
        platformPackage,
      };
      return cached;
    } catch (error) {
      if (!isMissingPackage(error, platformPackage)) {
        throw error;
      }
    }
  }
  const directory = path.join(packageRoot, 'native');
  const bindingPath = path.join(directory, 'reyin_node.node');
  if (!fs.existsSync(bindingPath)) {
    const hint = platformPackage
      ? 'run npm run build, or install ' + platformPackage
      : 'this platform/architecture has no prebuilt addon';
    throw new Error(
      'reyin native addon is not available for ' +
        process.platform +
        '/' +
        process.arch +
        ': ' +
        hint,
    );
  }
  const cli = path.join(directory, executableName());
  cached = {
    binding: require(bindingPath),
    cli: fs.existsSync(cli) ? cli : null,
    platformPackage: null,
  };
  return cached;
}

function native() {
  return load().binding;
}

function cliPath() {
  return load().cli;
}

module.exports = {
  PLATFORM_PACKAGES,
  cliPath,
  executableName,
  load,
  native,
  platformKey,
};
