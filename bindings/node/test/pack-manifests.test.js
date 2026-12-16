import { createRequire } from 'node:module';
import { describe, expect, it } from 'vitest';

const require = createRequire(import.meta.url);
const { parseArgs, buildNativeArgs, mainManifest, platformManifest } = require('../scripts/pack-manifests.js');
const pkg = require('../package.json');

const platform = {
  key: 'darwin-arm64',
  meta: { os: ['darwin'], cpu: ['arm64'] },
  files: ['reyin_node.node'],
};

describe('packed manifests', () => {
  it('stay private by default', () => {
    expect(mainManifest(pkg, { npmRelease: false }).private).toBe(true);
    expect(platformManifest(pkg, { ...platform, npmRelease: false }).private).toBe(true);
  });

  it('drop the private flag only for an npm release pack', () => {
    const main = mainManifest(pkg, { npmRelease: true });
    const native = platformManifest(pkg, { ...platform, npmRelease: true });
    expect(main).not.toHaveProperty('private');
    expect(native).not.toHaveProperty('private');
    expect(main.name).toBe(pkg.name);
    expect(native.name).toBe('@reyin/darwin-arm64');
  });

  it('follow the parsed --npm-release flag', () => {
    const options = parseArgs(['--npm-release']);
    expect(mainManifest(pkg, options)).not.toHaveProperty('private');
    expect(platformManifest(pkg, { ...platform, ...options })).not.toHaveProperty('private');
    const plain = parseArgs([]);
    expect(mainManifest(pkg, plain).private).toBe(true);
    expect(platformManifest(pkg, { ...platform, ...plain }).private).toBe(true);
  });
});

describe('platform packages', () => {
  it('are listed only in the packed main manifest, so the source lock installs cleanly', () => {
    expect(pkg).not.toHaveProperty('optionalDependencies');
    const listed = mainManifest(pkg, { npmRelease: false }).optionalDependencies;
    expect(Object.keys(listed).sort()).toEqual([
      '@reyin/darwin-arm64',
      '@reyin/linux-arm64-gnu',
      '@reyin/linux-x64-gnu',
      '@reyin/win32-arm64-msvc',
      '@reyin/win32-x64-msvc',
    ]);
    expect(new Set(Object.values(listed))).toEqual(new Set([pkg.version]));
  });
});

describe('pack options', () => {
  it('read --debug and --npm-release independently', () => {
    expect(parseArgs([])).toEqual({ release: true, npmRelease: false });
    expect(parseArgs(['--debug'])).toEqual({ release: false, npmRelease: false });
    expect(() => parseArgs(['--debug', '--npm-release'])).toThrow(/cannot be combined/);
  });

  it('pass --release to the native build unless --debug is given', () => {
    // build-native.js builds the dev profile without it, which made 70 MB addons.
    expect(buildNativeArgs(parseArgs([]))).toEqual(['--release']);
    expect(buildNativeArgs(parseArgs(['--npm-release']))).toEqual(['--release']);
    expect(buildNativeArgs(parseArgs(['--debug']))).toEqual([]);
  });

  it('refuse unknown flags and list the valid ones', () => {
    expect(() => parseArgs(['--npm-relase'])).toThrow(
      'unknown option --npm-relase; valid options: --debug, --npm-release',
    );
  });
});
