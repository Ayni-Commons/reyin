'use strict';

// The two package.json files `pack.js` writes into the tarballs. Both are
// private unless `npmRelease` is set: a local pack must never be publishable
// by accident, so only the explicit `--npm-release` switch drops the flag.

// The five prebuilt targets. The source `package.json` does not list them as
// optionalDependencies, because they are not on the registry until release day and
// a lock file naming them makes `npm ci` fail; the packed main manifest adds them.
const PLATFORM_META = {
  'darwin-arm64': { os: ['darwin'], cpu: ['arm64'] },
  'linux-x64-gnu': { os: ['linux'], cpu: ['x64'], libc: ['glibc'] },
  'linux-arm64-gnu': { os: ['linux'], cpu: ['arm64'], libc: ['glibc'] },
  'win32-x64-msvc': { os: ['win32'], cpu: ['x64'] },
  'win32-arm64-msvc': { os: ['win32'], cpu: ['arm64'] },
};

const FLAGS = ['--debug', '--npm-release'];

// Read the command line: `--debug` builds the debug addon, `--npm-release` makes
// the packed manifests publishable. Anything else is a mistake, so refuse it.
function parseArgs(argv) {
  const unknown = argv.filter((arg) => !FLAGS.includes(arg));
  if (unknown.length > 0) {
    throw new Error(
      'unknown option ' + unknown.join(', ') + '; valid options: ' + FLAGS.join(', '),
    );
  }
  if (argv.includes('--debug') && argv.includes('--npm-release')) {
    throw new Error('--debug cannot be combined with --npm-release: a release pack must be a release build');
  }
  return {
    release: !argv.includes('--debug'),
    npmRelease: argv.includes('--npm-release'),
  };
}

// build-native.js builds the dev profile unless it gets `--release`; it does not know `--debug`.
function buildNativeArgs({ release }) {
  return release ? ['--release'] : [];
}

function mainManifest(pkg, { npmRelease }) {
  return {
    name: pkg.name,
    version: pkg.version,
    ...(npmRelease ? {} : { private: true }),
    description: pkg.description,
    main: pkg.main,
    types: pkg.types,
    exports: pkg.exports,
    bin: pkg.bin,
    files: pkg.files,
    engines: pkg.engines,
    license: pkg.license,
    repository: pkg.repository,
    napi: pkg.napi,
    optionalDependencies: Object.fromEntries(
      Object.keys(PLATFORM_META).map((key) => ['@reyin/' + key, pkg.version]),
    ),
  };
}

function platformManifest(pkg, { key, meta, files, npmRelease }) {
  return {
    name: '@reyin/' + key,
    version: pkg.version,
    description: 'Reyin native addon and CLI for ' + key + '.',
    main: 'reyin_node.node',
    files,
    os: meta.os,
    cpu: meta.cpu,
    libc: meta.libc,
    license: pkg.license,
    repository: pkg.repository,
    ...(npmRelease ? {} : { private: true }),
  };
}

module.exports = { PLATFORM_META, parseArgs, buildNativeArgs, mainManifest, platformManifest };
