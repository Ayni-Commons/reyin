/* eslint-disable */
/**
 * Generated from schemas/device-profile.schema.json by scripts/generate-schema-types.js.
 * Do not edit by hand: run npm run build:types instead.
 */

/**
 * Hardware features, serialized as snake_case names.
 */
export type Features = (
  | 'cutter'
  | 'peeler'
  | 'tear_bar'
  | 'gap_sensor'
  | 'mark_sensor'
  | 'continuous'
  | 'multi_roll'
  | 'status_query'
  | 'native_barcodes'
  | 'ribbon'
  | 'calibrate'
  | 'persist_settings'
  | 'rewinder'
)[];
export type LabelMode = 'tear-off' | 'peel-off' | 'cutter' | 'cutter-delayed' | 'rewind' | 'applicator' | 'kiosk';
export type PrintMethod = 'direct-thermal' | 'thermal-transfer';
/**
 * Which roll to print on (serde externally tagged).
 */
export type Roll = RollMain | RollIndex | RollAuto;
export type RollMain = 'main';
export type RollAuto = 'auto';

/**
 * One printer model (profiles/devices/** /*.toml). Keys are snake_case and lengths are millimetres, matching the TOML files; unknown keys are rejected (serde deny_unknown_fields). Mirrored by reyin_model::device::DeviceProfile; keep in sync with the serde attributes there and with the schemars export of `cargo xtask schemas`.
 */
export interface DeviceProfile {
  schema_version: number;
  /**
   * unique kebab-case id, e.g. zebra-zd421-203
   */
  id: string;
  vendor: string;
  model: string;
  /**
   * driver id, e.g. zpl
   */
  driver: string;
  driver_options?: {
    [k: string]: unknown;
  };
  match?: MatchRules;
  media: MediaLimits;
  features?: Features;
  label_modes?: LabelMode[];
  print_methods?: PrintMethod[];
  rolls?: Roll[];
  ranges: Ranges;
  transport?: TransportTuning;
  quirks?: Quirks;
}
/**
 * Rules that identify a printer; any rule may match, the most specific wins.
 */
export interface MatchRules {
  usb?: UsbMatch[];
  ieee1284?: Ieee1284Match[];
  bt_name?: string[];
  ble_service?: string[];
}
export interface UsbMatch {
  vid: number;
  pid: number;
  /**
   * Regular expression the USB product string must match; a device that reports no product string does not match.
   */
  product?: string;
  /**
   * Regular expression the USB manufacturer string must match (same rules).
   */
  manufacturer?: string;
  /**
   * Only nominates the profile as a candidate (never chosen on its own); for ids shared by unrelated printers.
   */
  weak?: boolean;
}
export interface Ieee1284Match {
  /**
   * MFG value, compared exactly
   */
  mfg: string;
  /**
   * MDL regular expression
   */
  mdl: string;
}
export interface MediaLimits {
  resolutions: Dpi[];
  resolution_query?: boolean;
  max_width_dots: number;
  min_length_mm: number;
  max_length_mm: number;
  print_area_offset_dots?: number;
}
/**
 * Resolution in dots per inch; x and y differ on some printers. The minimum is validation-only; serde accepts any u16.
 */
export interface Dpi {
  x: number;
  y: number;
}
export interface RollIndex {
  index: number;
}
export interface Ranges {
  darkness: DarknessRange;
  speed_ips_x10: IntRange;
  tear_offset_um?: IntRange | null;
  media_offset_um?: IntRange | null;
}
/**
 * Darkness range: percent for users, plus the printer's native scale.
 */
export interface DarknessRange {
  min: number;
  max: number;
  default: number;
  native_min: number;
  native_max: number;
}
/**
 * An inclusive integer range with a default value.
 */
export interface IntRange {
  min: number;
  max: number;
  default: number;
}
export interface TransportTuning {
  chunk_bytes?: number | null;
  chunk_delay_ms?: number | null;
  usb?: UsbTuning | null;
  ble?: BleTuning | null;
  tcp?: TcpTuning | null;
}
export interface UsbTuning {
  interface?: number;
}
export interface BleTuning {
  mtu_target?: number | null;
  write_without_response?: boolean;
  chunk_delay_ms?: number;
  service?: string | null;
  write_characteristic?: string | null;
  notify_characteristic?: string | null;
}
export interface TcpTuning {
  port?: number | null;
}
export interface Quirks {
  needs_reset_before_job?: boolean;
  status_only_when_idle?: boolean;
  inverted_bitmap?: boolean;
  feed_after_reload?: boolean;
}
