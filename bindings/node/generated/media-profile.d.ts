/* eslint-disable */
/**
 * Generated from schemas/media-profile.schema.json by scripts/generate-schema-types.js.
 * Do not edit by hand: run npm run build:types instead.
 */

export type MediaKind = 'die-cut' | 'black-mark' | 'continuous' | 'receipt' | 'tag';
/**
 * Which resolution to render at (serde externally tagged).
 */
export type DpiChoice = DpiChoiceUsePrinter | DpiChoiceFixed;
export type DpiChoiceUsePrinter = 'use-printer';
export type LabelMode = 'tear-off' | 'peel-off' | 'cutter' | 'cutter-delayed' | 'rewind' | 'applicator' | 'kiosk';
export type MediaTracking = 'gap' | 'mark' | 'continuous';
/**
 * Which roll to print on (serde externally tagged).
 */
export type Roll = RollMain | RollIndex | RollAuto;
export type RollMain = 'main';
export type RollAuto = 'auto';
export type PrintMethod = 'direct-thermal' | 'thermal-transfer';
/**
 * How grey images become 1-bit (serde externally tagged).
 */
export type Dither = DitherThreshold | DitherOrdered | DitherFloydSteinberg | DitherAtkinson;
export type DitherOrdered = 'ordered';
export type DitherFloydSteinberg = 'floyd-steinberg';
export type DitherAtkinson = 'atkinson';
export type Scaling = 'none' | 'fit' | 'fill' | 'auto';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation = 0 | 90 | 180 | 270;

/**
 * A saved label stock with its print settings (.rymedia, JSON). Mirrored by reyin_model::media::MediaProfile; keep in sync with the serde attributes there and with the schemars export of `cargo xtask schemas`. The shared $defs duplicated across the schema files must stay identical in every file that defines them.
 */
export interface MediaProfile {
  schemaVersion: number;
  /**
   * kebab-case id or ULID
   */
  id: string;
  name: string;
  kind: MediaKind;
  size: MediaSize;
  gapOrMark?: number | null;
  labelsAcross: number;
  columnGap: number;
  /**
   * preview only
   */
  cornerRadius: number;
  margins: Margins;
  dpi: DpiChoice;
  options: PrintOptions;
  pinnedPrinter?: string | null;
  vendorCode?: string | null;
}
/**
 * Physical stock size in micrometres; a missing length means continuous.
 */
export interface MediaSize {
  /**
   * micrometres
   */
  width: number;
  length?: number | null;
}
/**
 * Safe area in micrometres; serde requires all four keys when the object is present.
 */
export interface Margins {
  top: number;
  right: number;
  bottom: number;
  left: number;
}
export interface DpiChoiceFixed {
  fixed: Dpi;
}
/**
 * Resolution in dots per inch; x and y differ on some printers. The minimum is validation-only; serde accepts any u16.
 */
export interface Dpi {
  x: number;
  y: number;
}
/**
 * Partial print options; every field is optional and layers merge (printer defaults < media profile < template < job).
 */
export interface PrintOptions {
  labelMode?: LabelMode | null;
  tearOffset?: number | null;
  mediaTracking?: MediaTracking | null;
  mediaTopOffset?: number | null;
  mediaLeftOffset?: number | null;
  darknessPct?: number | null;
  resolution?: Dpi | null;
  roll?: Roll | null;
  speedIpsX10?: number | null;
  mediaSize?: MediaSize | null;
  printMethod?: PrintMethod | null;
  copies?: number | null;
  cutEvery?: number | null;
  dither?: Dither | null;
  scaling?: Scaling | null;
  orientation?: Rotation | null;
}
export interface RollIndex {
  index: number;
}
export interface DitherThreshold {
  threshold: DitherThresholdParams;
}
export interface DitherThresholdParams {
  level: number;
}
