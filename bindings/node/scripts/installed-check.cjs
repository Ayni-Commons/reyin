'use strict';

// Runs inside a clean npm project after installing the locally packed tarballs.
// Copied there by scripts/pack-test.js and executed with that project as cwd.

const assert = require('node:assert');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const reyin = require('reyin');

const project = __dirname;

// A 2x1 in vector PDF; exercises the packaged PDF backend.
const PDF_FIXTURE = Buffer.from(
  'JVBERi0xLjQKJeLjz9MKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCAxNDQgNzJdIC9Db250ZW50cyA0IDAgUiAvUmVzb3VyY2VzIDw8IC9Gb250IDw8IC9GMSA1IDAgUiA+PiA+PiA+PgplbmRvYmoKNCAwIG9iago8PCAvTGVuZ3RoIDYzID4+CnN0cmVhbQpxIDQgdyA2IDYgMTMyIDYwIHJlIFMgUSBCVCAvRjEgMTQgVGYgMTQgMzAgVGQgKFJFWUlOIFBERikgVGogRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDE1IDAwMDAwIG4gCjAwMDAwMDAwNjQgMDAwMDAgbiAKMDAwMDAwMDEyMSAwMDAwMCBuIAowMDAwMDAwMjQ2IDAwMDAwIG4gCjAwMDAwMDAzNTkgMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MjkKJSVFT0YK',
  'base64',
);

function readExample(name) {
  const packageRoot = path.dirname(require.resolve('reyin/package.json'));
  return JSON.parse(
    fs.readFileSync(path.join(packageRoot, 'examples', name), 'utf8'),
  );
}

(async () => {
  assert.strictEqual(typeof reyin.version(), 'string');
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'reyin-installed-'));
  const manager = await reyin.Manager.create({ dataDir, simulator: true });
  const events = manager.events();
  const printers = await manager.discover({ timeoutMs: 2000 });
  assert.strictEqual(printers.length, 1);
  const printer = await manager.printer(printers[0].id);
  assert.ok(printer.capabilities().resolutions.length > 0);

  const label = readExample('hello-label.json');
  const media = readExample('hello-media.json');
  const png = await reyin.renderPreview(label, media, { dpi: 203, scale: 2 });
  assert.ok(Buffer.isBuffer(png));
  assert.strictEqual(png.subarray(0, 4).toString('hex'), '89504e47');

  const job = await printer.submit(
    { bytes: png, format: 'png' },
    { mediaSize: media.size },
  );
  const info = await job.wait();
  assert.strictEqual(info.state, 'completed');
  assert.strictEqual(info.labelsConfirmed, 1);

  const pdfJob = await printer.submit(
    { bytes: PDF_FIXTURE, format: 'pdf' },
    { mediaSize: { width: 50800, length: 25400 } },
  );
  const pdfInfo = await pdfJob.wait();
  assert.strictEqual(pdfInfo.state, 'completed');
  assert.strictEqual(pdfInfo.labelsConfirmed, 1);

  const fit = reyin.qr.fit(
    { format: 'url', url: 'https://example.com' },
    { area: { widthDots: 300, heightDots: 300 }, dpi: 203 },
  );
  assert.strictEqual(fit.fits, true);
  assert.ok(reyin.qr.toSvg(fit.symbol).startsWith('<svg'));

  const iterator = events[Symbol.asyncIterator]();
  const first = await iterator.next();
  assert.strictEqual(first.done, false);
  await iterator.return();
  await manager.close();

  const packageRoot = path.dirname(require.resolve('reyin/package.json'));

  // License and bundled-asset notices ship in the main package and in every
  // installed platform package (the addon embeds OFL fonts).
  const packageJson = JSON.parse(
    fs.readFileSync(path.join(packageRoot, 'package.json'), 'utf8'),
  );
  assert.strictEqual(
    packageJson.private,
    true,
    'the packed main manifest must stay private until the maintainer-run release',
  );
  for (const notice of ['LICENSE-APACHE', 'LICENSE-MIT', 'THIRD_PARTY_NOTICES']) {
    assert.ok(
      fs.existsSync(path.join(packageRoot, notice)),
      'main package is missing ' + notice,
    );
  }
  let installedPlatform = false;
  for (const dependency of Object.keys(packageJson.optionalDependencies)) {
    let platformRoot;
    try {
      platformRoot = path.dirname(
        require.resolve(dependency + '/package.json'),
      );
    } catch (error) {
      if (error.code === 'MODULE_NOT_FOUND') {
        continue;
      }
      throw error;
    }
    installedPlatform = true;
    const platformPackageJson = JSON.parse(
      fs.readFileSync(path.join(platformRoot, 'package.json'), 'utf8'),
    );
    assert.strictEqual(
      platformPackageJson.private,
      true,
      dependency + ' manifest must stay private until the maintainer-run release',
    );
    for (const notice of ['LICENSE-APACHE', 'LICENSE-MIT', 'THIRD_PARTY_NOTICES']) {
      assert.ok(
        fs.existsSync(path.join(platformRoot, notice)),
        dependency + ' is missing ' + notice,
      );
    }
  }
  assert.strictEqual(
    installedPlatform,
    true,
    'npm did not install the host platform package through optionalDependencies',
  );

  // Native ESM import through the package "exports" map.
  const esm = spawnSync(
    process.execPath,
    [path.join(project, 'installed-esm-check.mjs')],
    { cwd: project, encoding: 'utf8' },
  );
  assert.strictEqual(esm.status, 0, esm.stderr);
  assert.match(esm.stdout, /esm import ok/);

  // The CLI ships in the platform package and is linked through npm bin.
  const cli = path.join(packageRoot, 'bin', 'reyin.js');
  const bin = path.join(
    project,
    'node_modules',
    '.bin',
    process.platform === 'win32' ? 'reyin.cmd' : 'reyin',
  );
  assert.ok(fs.existsSync(bin), 'npm bin link is missing');

  const version = spawnSync(process.execPath, [cli, '--version'], {
    encoding: 'utf8',
  });
  assert.strictEqual(version.status, 0, version.stderr);
  assert.match(version.stdout.trim(), /^reyin \d+\.\d+\.\d+/);

  const printDir = fs.mkdtempSync(
    path.join(os.tmpdir(), 'reyin-installed-cli-'),
  );
  const file = path.join(printDir, 'label.png');
  fs.writeFileSync(file, png);
  const printed = spawnSync(
    process.execPath,
    [
      cli,
      '--sim',
      '--data-dir',
      printDir,
      '--json',
      'print',
      '--media',
      '2x1',
      '--wait',
      file,
    ],
    { encoding: 'utf8' },
  );
  assert.strictEqual(printed.status, 0, printed.stderr);
  const result = JSON.parse(printed.stdout);
  assert.strictEqual(result.length, 1);
  assert.strictEqual(result[0].state, 'completed');

  // The README example shipped in the tarball runs as-is.
  const example = spawnSync(
    process.execPath,
    [path.join(packageRoot, 'examples', 'print-to-simulator.js')],
    { encoding: 'utf8' },
  );
  assert.strictEqual(example.status, 0, example.stderr);
  assert.match(example.stdout, /printed .*: completed/);

  console.log(
    'installed package ok: api=' +
      info.state +
      ', cli=' +
      result[0].state +
      ', version=' +
      reyin.version(),
  );
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
