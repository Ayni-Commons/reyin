import { afterEach, describe, expect, it } from 'vitest';

import { closeManagers, example, reyin } from './helpers.js';

afterEach(closeManagers);

function pngSize(buffer) {
  // PNG IHDR: width and height are 4-byte big-endian integers at offsets 16/20.
  return { width: buffer.readUInt32BE(16), height: buffer.readUInt32BE(20) };
}

const label = example('hello-label.json');
const media = example('hello-media.json');

describe('renderPreview', () => {
  it('renders the print raster as a PNG Buffer', async () => {
    const png = await reyin.renderPreview(label, media);
    expect(Buffer.isBuffer(png)).toBe(true);
    expect(png.subarray(0, 8).toString('hex')).toBe('89504e470d0a1a0a');
    const size = pngSize(png);
    // 50 mm at 203 dpi = 400 dots; 30 mm = 240 dots.
    expect(size).toEqual({ width: 400, height: 240 });
  });

  it('honours scale, guides and unprintable shading', async () => {
    const plain = await reyin.renderPreview(label, media);
    const scaled = await reyin.renderPreview(label, media, { scale: 2 });
    const scaledSize = pngSize(scaled);
    expect(scaledSize).toEqual({ width: 800, height: 480 });

    const guided = await reyin.renderPreview(label, media, {
      guides: true,
      showUnprintable: true,
    });
    expect(Buffer.compare(plain, guided)).not.toBe(0);
  });

  it('uses the media profile resolution and head width', async () => {
    const fixed = {
      ...media,
      dpi: { fixed: { x: 300, y: 300 } },
    };
    const png = await reyin.renderPreview(label, fixed);
    const size = pngSize(png);
    expect(size.width).toBe(Math.round((50000 * 300) / 25400));
    expect(size.height).toBe(Math.round((30000 * 300) / 25400));
  });

  it('renders continuous media with auto length', async () => {
    const continuous = {
      ...media,
      kind: 'continuous',
      size: { width: 62000 },
      gapOrMark: null,
      options: { ...media.options, mediaTracking: 'continuous' },
    };
    const autoLength = {
      ...label,
      lengthMode: { mode: 'auto', endMargin: 5000, min: 20000, max: 100000 },
    };
    const png = await reyin.renderPreview(autoLength, continuous);
    expect(Buffer.isBuffer(png)).toBe(true);
  });

  it('accepts document printDefaults inside the documented preview envelope', async () => {
    const envelopeLabel = {
      ...label,
      printDefaults: {
        labelMode: 'cutter',
        printMethod: 'thermal-transfer',
        mediaTracking: 'mark',
        darknessPct: 60,
        speedIpsX10: 40,
        scaling: 'auto',
      },
    };
    const png = await reyin.renderPreview(envelopeLabel, media);
    expect(Buffer.isBuffer(png)).toBe(true);

    // Continuous tracking is part of the synthetic envelope even for finite
    // label stock; the real device's sensor is what could reject it.
    const continuousTracking = {
      ...envelopeLabel,
      printDefaults: {
        ...envelopeLabel.printDefaults,
        mediaTracking: 'continuous',
      },
    };
    const continuousPng = await reyin.renderPreview(continuousTracking, media);
    expect(Buffer.isBuffer(continuousPng)).toBe(true);
  });

  it('rejects printDefaults outside the preview envelope', async () => {
    for (const printDefaults of [
      { darknessPct: 150 },
      { speedIpsX10: 5 },
      { roll: { index: 1 } },
    ]) {
      await expect(
        reyin.renderPreview({ ...label, printDefaults }, media),
      ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_OPTION' });
    }
  });

  it('rejects asset-backed elements instead of silently dropping them', async () => {
    const withImage = {
      ...label,
      elements: [
        {
          type: 'image',
          id: 'logo',
          frame: { x: 0, y: 0, w: 10000, h: 10000 },
          source:
            'sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08',
          fit: 'contain',
        },
      ],
    };
    await expect(reyin.renderPreview(withImage, media)).rejects.toMatchObject({
      code: 'E_INVALID_DOCUMENT',
    });
  });

  it('maps null arguments to E_INVALID_DOCUMENT', async () => {
    await expect(reyin.renderPreview(null, media)).rejects.toMatchObject({
      code: 'E_INVALID_DOCUMENT',
    });
    await expect(reyin.renderPreview(label, null)).rejects.toMatchObject({
      code: 'E_INVALID_DOCUMENT',
    });
  });

  it('rejects invalid documents, media and options', async () => {
    await expect(reyin.renderPreview({}, media)).rejects.toMatchObject({
      code: 'E_INVALID_DOCUMENT',
    });
    await expect(
      reyin.renderPreview(label, { ...media, labelsAcross: 0 }),
    ).rejects.toMatchObject({ code: 'E_INVALID_DOCUMENT' });
    await expect(
      reyin.renderPreview(label, media, { unknownOption: true }),
    ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_OPTION' });
    await expect(
      reyin.renderPreview(label, media, { scale: 0 }),
    ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_OPTION' });
    await expect(
      reyin.renderPreview(label, media, { now: 'not-a-date' }),
    ).rejects.toMatchObject({ code: 'E_UNSUPPORTED_OPTION' });
  });
});

describe('qr', () => {
  const url = { format: 'url', url: 'https://example.com/labels' };

  it('fits a short URL payload and exports SVG', () => {
    const fit = reyin.qr.fit(url, {
      area: { widthDots: 300, heightDots: 300 },
      dpi: 203,
    });
    expect(fit.fits).toBe(true);
    expect(fit.reason).toBeNull();
    expect(fit.version).toBeGreaterThanOrEqual(1);
    expect(fit.ecc).toBe('m');
    expect(fit.moduleDots).toBeGreaterThanOrEqual(3);
    expect(fit.moduleUm).toBeGreaterThan(0);
    expect(fit.sizeUm).toBeGreaterThan(0);
    expect(fit.bytesOver).toBeNull();
    expect(fit.suggestions).toEqual([]);
    expect(fit.symbol).not.toBeNull();
    const symbol = fit.symbol;
    expect(symbol.size).toBe(17 + 4 * symbol.version);
    expect(symbol.modules).toHaveLength(symbol.size * symbol.size);
    expect(symbol.modules.every((module) => typeof module === 'boolean')).toBe(
      true,
    );
    const svg = reyin.qr.toSvg(symbol);
    expect(svg.startsWith('<svg xmlns=')).toBe(true);
    expect(svg.endsWith('</svg>')).toBe(true);
    const custom = reyin.qr.toSvg(symbol, { modulePx: 8, quiet: 2 });
    expect(custom).not.toBe(svg);
  });

  // A payload that fits only at level L is a fit at L, not a refusal: the old
  // `fits-only-at-l` reason is no longer returned. 203 dots with the 4-dot minimum module and the
  // quiet zone allow version 6: 120 bytes fit there at L (134 bytes) but not at M (106 bytes).
  it('falls back to level L when M does not fit', () => {
    const fit = reyin.qr.fit(
      { format: 'text', text: 'a'.repeat(120) },
      { area: { widthDots: 203, heightDots: 203 }, dpi: 203 },
    );
    expect(fit.fits).toBe(true);
    expect(fit.reason).toBeNull();
    expect(fit.ecc).toBe('l');
    expect(fit.symbol).not.toBeNull();
  });

  it('reports too-large payloads with suggestions', () => {
    const fit = reyin.qr.fit(
      { format: 'text', text: 'a'.repeat(2000) },
      { area: { widthDots: 100, heightDots: 100 }, dpi: 203 },
    );
    expect(fit.fits).toBe(false);
    expect(fit.reason).toBe('too-large');
    expect(fit.bytesOver).toBeGreaterThanOrEqual(0);
    expect(fit.suggestions.length).toBeGreaterThan(0);
  });

  it('rejects invalid payloads, ecc level L and malformed requests', () => {
    expect(() => reyin.qr.fit({ format: 'unknown' }, {
      area: { widthDots: 300, heightDots: 300 },
      dpi: 203,
    })).toThrowError(expect.objectContaining({ code: 'E_INVALID_DOCUMENT' }));
    expect(() => reyin.qr.fit(url, {
      area: { widthDots: 300, heightDots: 300 },
      dpi: 203,
      eccMin: 'x',
    })).toThrowError(expect.objectContaining({ code: 'E_UNSUPPORTED_OPTION' }));
    expect(reyin.qr.fit(url, {
      area: { widthDots: 300, heightDots: 300 },
      dpi: 203,
      eccMin: 'l',
    }).ecc).toBe('l');
    expect(() => reyin.qr.fit(url, { area: { widthDots: 300 } })).toThrowError(
      expect.objectContaining({ code: 'E_UNSUPPORTED_OPTION' }),
    );
    expect(() => reyin.qr.toSvg({}, {})).toThrowError(
      expect.objectContaining({ code: 'E_UNSUPPORTED_OPTION' }),
    );
    expect(() => reyin.qr.fit(null, {
      area: { widthDots: 300, heightDots: 300 },
      dpi: 203,
    })).toThrowError(expect.objectContaining({ code: 'E_INVALID_DOCUMENT' }));
  });

  it('validates toSvg module size and quiet zone options', () => {
    const fit = reyin.qr.fit(url, {
      area: { widthDots: 300, heightDots: 300 },
      dpi: 203,
    });
    for (const modulePx of [0, -4, Number.NaN, Number.POSITIVE_INFINITY, '4']) {
      expect(() => reyin.qr.toSvg(fit.symbol, { modulePx })).toThrowError(
        expect.objectContaining({ code: 'E_UNSUPPORTED_OPTION' }),
      );
    }
    for (const quiet of [999, -1, 1.5, '4']) {
      expect(() => reyin.qr.toSvg(fit.symbol, { quiet })).toThrowError(
        expect.objectContaining({ code: 'E_UNSUPPORTED_OPTION' }),
      );
    }
    expect(typeof reyin.qr.toSvg(fit.symbol, { quiet: 0 })).toBe('string');
  });
});
