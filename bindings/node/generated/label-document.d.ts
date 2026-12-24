/* eslint-disable */
/**
 * Generated from schemas/label-document.schema.json by scripts/generate-schema-types.js.
 * Do not edit by hand: run npm run build:types instead.
 */

export type MediaKind = 'die-cut' | 'black-mark' | 'continuous' | 'receipt' | 'tag';
/**
 * Which resolution to render at (serde externally tagged).
 */
export type DpiChoice = DpiChoiceUsePrinter | DpiChoiceFixed;
export type DpiChoiceUsePrinter = 'use-printer';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation = 0 | 90 | 180 | 270;
/**
 * Variable kinds (serde internally tagged on `type`).
 */
export type VariableKind =
  | VariableKindText
  | VariableKindMultiline
  | VariableKindNumber
  | VariableKindDate
  | VariableKindCounter
  | VariableKindChoice
  | VariableKindBoolean
  | VariableKindImage
  | VariableKindSecret
  | VariableKindQr;
/**
 * A label element (serde internally tagged on `type`); each variant merges the shared ElementCommon placement fields into one object, flattened on the wire.
 */
export type Element =
  | TextElement
  | BarcodeElement
  | QrElement
  | Matrix2DElement
  | ImageElement
  | LineElement
  | RectElement
  | EllipseElement
  | DateElement
  | CounterElement
  | TableElement
  | GroupElement
  | RawElement;
/**
 * Clockwise rotation in degrees.
 */
export type Rotation1 = 0 | 90 | 180 | 270;
export type HAlign = 'left' | 'center' | 'right' | 'justify';
export type VAlign = 'top' | 'middle' | 'bottom';
export type TextFit = 'none' | 'shrink' | 'wrap' | 'clip';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation2 = 0 | 90 | 180 | 270;
export type Symbology1D = 'code128' | 'gs1-128' | 'ean13' | 'ean8' | 'upc-a' | 'upc-e' | 'code39' | 'itf14' | 'codabar';
export type HumanReadable = 'none' | 'below' | 'above';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation3 = 0 | 90 | 180 | 270;
/**
 * QR error correction. M is the default; L gives the smallest symbol but may not scan reliably.
 */
export type Ecc = 'L' | 'M' | 'Q' | 'H';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation4 = 0 | 90 | 180 | 270;
export type Matrix2DSymbology = 'datamatrix' | 'pdf417' | 'aztec';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation5 = 0 | 90 | 180 | 270;
export type ImageFit = 'contain' | 'cover' | 'stretch';
/**
 * How grey images become 1-bit (serde externally tagged).
 */
export type Dither = DitherThreshold | DitherOrdered | DitherFloydSteinberg | DitherAtkinson;
export type DitherOrdered = 'ordered';
export type DitherFloydSteinberg = 'floyd-steinberg';
export type DitherAtkinson = 'atkinson';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation6 = 0 | 90 | 180 | 270;
/**
 * Clockwise rotation in degrees.
 */
export type Rotation7 = 0 | 90 | 180 | 270;
export type Fill = 'none' | 'black' | 'hatch';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation8 = 0 | 90 | 180 | 270;
export type Fill1 = 'none' | 'black' | 'hatch';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation9 = 0 | 90 | 180 | 270;
export type HAlign1 = 'left' | 'center' | 'right' | 'justify';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation10 = 0 | 90 | 180 | 270;
/**
 * Clockwise rotation in degrees.
 */
export type Rotation11 = 0 | 90 | 180 | 270;
export type VAlign1 = 'top' | 'middle' | 'bottom';
export type TextFit1 = 'none' | 'shrink' | 'wrap' | 'clip';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation12 = 0 | 90 | 180 | 270;
/**
 * Clockwise rotation in degrees.
 */
export type Rotation13 = 0 | 90 | 180 | 270;
/**
 * A printer command language (serde externally tagged; `other` carries a name).
 */
export type Language =
  | LanguageZpl
  | LanguageEpl
  | LanguageTspl
  | LanguageCpcl
  | LanguageEscPos
  | LanguageBrotherRaster
  | LanguageDymoLw
  | LanguageNiimbot
  | LanguageCatPrinter
  | LanguageOther;
export type LanguageZpl = 'zpl';
export type LanguageEpl = 'epl';
export type LanguageTspl = 'tspl';
export type LanguageCpcl = 'cpcl';
export type LanguageEscPos = 'esc-pos';
export type LanguageBrotherRaster = 'brother-raster';
export type LanguageDymoLw = 'dymo-lw';
export type LanguageNiimbot = 'niimbot';
export type LanguageCatPrinter = 'cat-printer';
export type LabelMode = 'tear-off' | 'peel-off' | 'cutter' | 'cutter-delayed' | 'rewind' | 'applicator' | 'kiosk';
export type MediaTracking = 'gap' | 'mark' | 'continuous';
/**
 * Which roll to print on (serde externally tagged).
 */
export type Roll = RollMain | RollIndex | RollAuto;
export type RollMain = 'main';
export type RollAuto = 'auto';
export type PrintMethod = 'direct-thermal' | 'thermal-transfer';
export type Scaling = 'none' | 'fit' | 'fill' | 'auto';
/**
 * Clockwise rotation in degrees.
 */
export type Rotation14 = 0 | 90 | 180 | 270;

/**
 * A Reyin label or template (label.json). Geometry is integer micrometres; keys are camelCase. Mirrored by reyin_model::label::LabelDocument; keep in sync with the serde attributes there and with the schemars export of `cargo xtask schemas`.
 */
export interface LabelDocument {
  schemaVersion: number;
  id: string;
  name: string;
  media: LabelMedia;
  orientation?: Rotation;
  margins?: Margins;
  variables?: VariableDecl[];
  elements?: Element[];
  printDefaults?: PrintOptions;
  /**
   * Fixed or automatic page length (serde internally tagged on `mode`).
   */
  lengthMode?: LengthModeFixed | LengthModeAuto;
  repeat?: RepeatSpec | null;
  meta: DocumentMeta;
  /**
   * Values typed in the editor, by variable key, so a saved label opens with them. Written only when at least one is kept, and only with schemaVersion 5. Readers other than the editor ignore them: they never change what prints. Never holds secret, counter, QR code or image values.
   */
  editorValues?: {
    [k: string]: string | number | boolean;
  };
}
/**
 * Media part of a document.
 */
export interface LabelMedia {
  size: MediaSize;
  kind: MediaKind;
  dpi: DpiChoice;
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
 * Safe area in micrometres; serde requires all four keys when the object is present.
 */
export interface Margins {
  top: number;
  right: number;
  bottom: number;
  left: number;
}
/**
 * A declared template variable; `kind` nests the kind-specific object (serde internally tagged on `type`), matching reyin-model's named `kind` field.
 */
export interface VariableDecl {
  /**
   * [a-z][a-z0-9_]*, at most 64 characters
   */
  key: string;
  kind: VariableKind;
  label: string;
  required?: boolean;
  /**
   * any JSON value
   */
  default?: {
    [k: string]: unknown;
  };
}
export interface VariableKindText {
  type: 'text';
  maxLen?: number | null;
}
export interface VariableKindMultiline {
  type: 'multiline';
  maxLen?: number | null;
}
export interface VariableKindNumber {
  type: 'number';
  pattern?: string | null;
}
export interface VariableKindDate {
  type: 'date';
  rule?: string | null;
}
export interface VariableKindCounter {
  type: 'counter';
  start: number;
  step: number;
  pad?: number;
}
export interface VariableKindChoice {
  type: 'choice';
  options: string[];
}
export interface VariableKindBoolean {
  type: 'boolean';
}
export interface VariableKindImage {
  type: 'image';
}
export interface VariableKindSecret {
  type: 'secret';
  multiline?: boolean;
}
export interface VariableKindQr {
  type: 'qr';
}
export interface TextElement {
  id: string;
  frame: Rect;
  rotation?: Rotation1;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'text';
  text: string;
  font?: string | null;
  sizePt?: number;
  /**
   * the bounds are validation-only; serde accepts any u16
   */
  weight?: number;
  italic?: boolean;
  /**
   * Omitted is false. True requires schemaVersion 3.
   */
  underline?: boolean;
  /**
   * Omitted is false. True requires schemaVersion 3.
   */
  strikethrough?: boolean;
  align?: HAlign;
  valign?: VAlign;
  lineSpacing?: number;
  fit?: TextFit;
  invert?: boolean;
  /**
   * Styled runs: parts of the text whose style differs from the element's own. Omitted is none. Sorted by start and not overlapping; a non-empty list requires schemaVersion 4.
   *
   * @maxItems 256
   */
  runs?: TextRun[];
}
/**
 * Rectangle in micrometres; origin top-left, reading orientation.
 */
export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}
/**
 * A styled run of a text element: `len` characters from `start`, counted in Unicode scalar values of the text (not bytes, not UTF-16 units). An omitted attribute keeps the element's value; at least one attribute is set (validation-only; serde accepts a run without any).
 */
export interface TextRun {
  start: number;
  len: number;
  /**
   * the bounds are validation-only; the library accepts what it accepts for the element's weight
   */
  weight?: number;
  italic?: boolean;
  underline?: boolean;
  strikethrough?: boolean;
}
export interface BarcodeElement {
  id: string;
  frame: Rect;
  rotation?: Rotation2;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'barcode';
  symbology: Symbology1D;
  data: string;
  moduleUm: number;
  heightUm: number;
  humanReadable?: HumanReadable;
  checkDigit?: boolean;
  gs1?: boolean;
}
export interface QrElement {
  id: string;
  frame: Rect;
  rotation?: Rotation3;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'qr';
  /**
   * structured QR payload, defined by reyin-qr
   */
  payload: {
    [k: string]: unknown;
  };
  ecc?: Ecc;
  /**
   * hard floor: 400 µm (QR_MIN_MODULE_UM); smaller values fail validation
   */
  minModuleUm: number;
  version?: number | null;
  logo?: string | null;
}
export interface Matrix2DElement {
  id: string;
  frame: Rect;
  rotation?: Rotation4;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'matrix2d';
  symbology: Matrix2DSymbology;
  data: string;
  moduleUm: number;
  options?: {
    [k: string]: unknown;
  };
}
export interface ImageElement {
  id: string;
  frame: Rect;
  rotation?: Rotation5;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'image';
  /**
   * asset reference sha256:{hex}
   */
  source: string;
  fit?: ImageFit;
  dither?: Dither | null;
  threshold?: number | null;
}
export interface DitherThreshold {
  threshold: DitherThresholdParams;
}
export interface DitherThresholdParams {
  level: number;
}
export interface LineElement {
  id: string;
  frame: Rect;
  rotation?: Rotation6;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'line';
  x2: number;
  y2: number;
  thicknessUm: number;
}
export interface RectElement {
  id: string;
  frame: Rect;
  rotation?: Rotation7;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'rect';
  strokeUm: number;
  fill?: Fill;
  cornerRadiusUm?: number;
}
export interface EllipseElement {
  id: string;
  frame: Rect;
  rotation?: Rotation8;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'ellipse';
  strokeUm: number;
  fill?: Fill1;
}
export interface DateElement {
  id: string;
  frame: Rect;
  rotation?: Rotation9;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'date';
  /**
   * Unicode TR35 pattern, e.g. dd/MM/yyyy
   */
  format: string;
  offset?: string | null;
  timezone?: string | null;
  style?: TextStyle;
}
export interface TextStyle {
  font?: string | null;
  sizePt?: number;
  /**
   * the bounds are validation-only; serde accepts any u16
   */
  weight?: number;
  align?: HAlign1;
}
export interface CounterElement {
  id: string;
  frame: Rect;
  rotation?: Rotation10;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'counter';
  name: string;
  start: number;
  step: number;
  pad?: number;
  prefix?: string;
  suffix?: string;
  style?: TextStyle1;
}
export interface TextStyle1 {
  font?: string | null;
  sizePt?: number;
  /**
   * the bounds are validation-only; serde accepts any u16
   */
  weight?: number;
  align?: HAlign1;
}
export interface TableElement {
  id: string;
  frame: Rect;
  rotation?: Rotation11;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'table';
  columns: number[];
  rows: TableCell[][];
  borders?: boolean;
}
export interface TableCell {
  text: string;
  style?: TextStyle2;
  valign?: VAlign1;
  fit?: TextFit1;
  invert?: boolean;
}
export interface TextStyle2 {
  font?: string | null;
  sizePt?: number;
  /**
   * the bounds are validation-only; serde accepts any u16
   */
  weight?: number;
  align?: HAlign1;
}
export interface GroupElement {
  id: string;
  frame: Rect;
  rotation?: Rotation12;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'group';
  children: Element[];
}
export interface RawElement {
  id: string;
  frame: Rect;
  rotation?: Rotation13;
  locked?: boolean;
  hidden?: boolean;
  printIf?: string | null;
  type: 'raw-passthrough';
  language: Language;
  data: string;
}
export interface LanguageOther {
  other: string;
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
  orientation?: Rotation14 | null;
}
export interface RollIndex {
  index: number;
}
export interface LengthModeFixed {
  mode: 'fixed';
}
export interface LengthModeAuto {
  mode: 'auto';
  endMargin: number;
  min: number;
  max: number;
}
/**
 * Several label cells side by side.
 */
export interface RepeatSpec {
  /**
   * the minimum is validation-only; serde accepts any u8
   */
  across: number;
  columnGap: number;
}
export interface DocumentMeta {
  created: string;
  modified: string;
  tags?: string[];
  template?: boolean;
  /**
   * Embedded PNG bytes in base64, keyed by the SHA-256 of the decoded bytes.
   */
  images?: {
    [k: string]: string;
  };
}
