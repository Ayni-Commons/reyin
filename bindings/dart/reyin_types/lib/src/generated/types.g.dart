// GENERATED CODE - DO NOT MODIFY BY HAND

part of 'types.dart';

// **************************************************************************
// JsonSerializableGenerator
// **************************************************************************

MatchRules _$MatchRulesFromJson(Map<String, dynamic> json) => MatchRules(
  usb:
      (json['usb'] as List<dynamic>?)
          ?.map((e) => UsbMatch.fromJson(e as Map<String, dynamic>))
          .toList() ??
      [],
  ieee1284:
      (json['ieee1284'] as List<dynamic>?)
          ?.map((e) => Ieee1284Match.fromJson(e as Map<String, dynamic>))
          .toList() ??
      [],
  btName:
      (json['bt_name'] as List<dynamic>?)?.map((e) => e as String).toList() ??
      [],
  btNameHint:
      (json['bt_name_hint'] as List<dynamic>?)
          ?.map((e) => e as String)
          .toList() ??
      [],
  bleService:
      (json['ble_service'] as List<dynamic>?)
          ?.map((e) => e as String)
          .toList() ??
      [],
);

Map<String, dynamic> _$MatchRulesToJson(MatchRules instance) =>
    <String, dynamic>{
      'usb': instance.usb.map((e) => e.toJson()).toList(),
      'ieee1284': instance.ieee1284.map((e) => e.toJson()).toList(),
      'bt_name': instance.btName,
      'bt_name_hint': instance.btNameHint,
      'ble_service': instance.bleService,
    };

UsbMatch _$UsbMatchFromJson(Map<String, dynamic> json) => UsbMatch(
  vid: (json['vid'] as num).toInt(),
  pid: (json['pid'] as num).toInt(),
  product: json['product'] as String?,
  manufacturer: json['manufacturer'] as String?,
  weak: json['weak'] as bool? ?? false,
);

Map<String, dynamic> _$UsbMatchToJson(UsbMatch instance) => <String, dynamic>{
  'vid': instance.vid,
  'pid': instance.pid,
  'product': ?instance.product,
  'manufacturer': ?instance.manufacturer,
  'weak': instance.weak,
};

Ieee1284Match _$Ieee1284MatchFromJson(Map<String, dynamic> json) =>
    Ieee1284Match(mfg: json['mfg'] as String, mdl: json['mdl'] as String);

Map<String, dynamic> _$Ieee1284MatchToJson(Ieee1284Match instance) =>
    <String, dynamic>{'mfg': instance.mfg, 'mdl': instance.mdl};

MediaLimits _$MediaLimitsFromJson(Map<String, dynamic> json) => MediaLimits(
  resolutions: (json['resolutions'] as List<dynamic>)
      .map((e) => Dpi.fromJson(e as Map<String, dynamic>))
      .toList(),
  resolutionQuery: json['resolution_query'] as bool? ?? false,
  maxWidthDots: (json['max_width_dots'] as num).toInt(),
  minLengthMm: (json['min_length_mm'] as num).toDouble(),
  maxLengthMm: (json['max_length_mm'] as num).toDouble(),
  printAreaOffsetDots: (json['print_area_offset_dots'] as num?)?.toInt() ?? 0,
);

Map<String, dynamic> _$MediaLimitsToJson(MediaLimits instance) =>
    <String, dynamic>{
      'resolutions': instance.resolutions.map((e) => e.toJson()).toList(),
      'resolution_query': instance.resolutionQuery,
      'max_width_dots': instance.maxWidthDots,
      'min_length_mm': instance.minLengthMm,
      'max_length_mm': instance.maxLengthMm,
      'print_area_offset_dots': instance.printAreaOffsetDots,
    };

Dpi _$DpiFromJson(Map<String, dynamic> json) =>
    Dpi(x: (json['x'] as num).toInt(), y: (json['y'] as num).toInt());

Map<String, dynamic> _$DpiToJson(Dpi instance) => <String, dynamic>{
  'x': instance.x,
  'y': instance.y,
};

RollIndex _$RollIndexFromJson(Map<String, dynamic> json) =>
    RollIndex(index: (json['index'] as num).toInt());

Map<String, dynamic> _$RollIndexToJson(RollIndex instance) => <String, dynamic>{
  'index': instance.index,
};

Ranges _$RangesFromJson(Map<String, dynamic> json) => Ranges(
  darkness: DarknessRange.fromJson(json['darkness'] as Map<String, dynamic>),
  speedIpsX10: IntRange.fromJson(json['speed_ips_x10'] as Map<String, dynamic>),
  tearOffsetUm: json['tear_offset_um'] == null
      ? null
      : IntRange.fromJson(json['tear_offset_um'] as Map<String, dynamic>),
  mediaOffsetUm: json['media_offset_um'] == null
      ? null
      : IntRange.fromJson(json['media_offset_um'] as Map<String, dynamic>),
);

Map<String, dynamic> _$RangesToJson(Ranges instance) => <String, dynamic>{
  'darkness': instance.darkness.toJson(),
  'speed_ips_x10': instance.speedIpsX10.toJson(),
  'tear_offset_um': instance.tearOffsetUm?.toJson(),
  'media_offset_um': instance.mediaOffsetUm?.toJson(),
};

DarknessRange _$DarknessRangeFromJson(Map<String, dynamic> json) =>
    DarknessRange(
      min: (json['min'] as num).toInt(),
      max: (json['max'] as num).toInt(),
      defaultValue: (json['default'] as num).toInt(),
      nativeMin: (json['native_min'] as num).toInt(),
      nativeMax: (json['native_max'] as num).toInt(),
    );

Map<String, dynamic> _$DarknessRangeToJson(DarknessRange instance) =>
    <String, dynamic>{
      'min': instance.min,
      'max': instance.max,
      'default': instance.defaultValue,
      'native_min': instance.nativeMin,
      'native_max': instance.nativeMax,
    };

IntRange _$IntRangeFromJson(Map<String, dynamic> json) => IntRange(
  min: (json['min'] as num).toInt(),
  max: (json['max'] as num).toInt(),
  defaultValue: (json['default'] as num).toInt(),
);

Map<String, dynamic> _$IntRangeToJson(IntRange instance) => <String, dynamic>{
  'min': instance.min,
  'max': instance.max,
  'default': instance.defaultValue,
};

TransportTuning _$TransportTuningFromJson(Map<String, dynamic> json) =>
    TransportTuning(
      chunkBytes: (json['chunk_bytes'] as num?)?.toInt(),
      chunkDelayMs: (json['chunk_delay_ms'] as num?)?.toInt(),
      usb: json['usb'] == null
          ? null
          : UsbTuning.fromJson(json['usb'] as Map<String, dynamic>),
      ble: json['ble'] == null
          ? null
          : BleTuning.fromJson(json['ble'] as Map<String, dynamic>),
      tcp: json['tcp'] == null
          ? null
          : TcpTuning.fromJson(json['tcp'] as Map<String, dynamic>),
    );

Map<String, dynamic> _$TransportTuningToJson(TransportTuning instance) =>
    <String, dynamic>{
      'chunk_bytes': instance.chunkBytes,
      'chunk_delay_ms': instance.chunkDelayMs,
      'usb': instance.usb?.toJson(),
      'ble': instance.ble?.toJson(),
      'tcp': instance.tcp?.toJson(),
    };

UsbTuning _$UsbTuningFromJson(Map<String, dynamic> json) =>
    UsbTuning(interface: (json['interface'] as num?)?.toInt() ?? 0);

Map<String, dynamic> _$UsbTuningToJson(UsbTuning instance) => <String, dynamic>{
  'interface': instance.interface,
};

BleTuning _$BleTuningFromJson(Map<String, dynamic> json) => BleTuning(
  mtuTarget: (json['mtu_target'] as num?)?.toInt(),
  writeWithoutResponse: json['write_without_response'] as bool? ?? false,
  chunkDelayMs: (json['chunk_delay_ms'] as num?)?.toInt() ?? 0,
  service: json['service'] as String?,
  writeCharacteristic: json['write_characteristic'] as String?,
  notifyCharacteristic: json['notify_characteristic'] as String?,
);

Map<String, dynamic> _$BleTuningToJson(BleTuning instance) => <String, dynamic>{
  'mtu_target': instance.mtuTarget,
  'write_without_response': instance.writeWithoutResponse,
  'chunk_delay_ms': instance.chunkDelayMs,
  'service': instance.service,
  'write_characteristic': instance.writeCharacteristic,
  'notify_characteristic': instance.notifyCharacteristic,
};

TcpTuning _$TcpTuningFromJson(Map<String, dynamic> json) =>
    TcpTuning(port: (json['port'] as num?)?.toInt());

Map<String, dynamic> _$TcpTuningToJson(TcpTuning instance) => <String, dynamic>{
  'port': instance.port,
};

Quirks _$QuirksFromJson(Map<String, dynamic> json) => Quirks(
  needsResetBeforeJob: json['needs_reset_before_job'] as bool? ?? false,
  statusOnlyWhenIdle: json['status_only_when_idle'] as bool? ?? false,
  invertedBitmap: json['inverted_bitmap'] as bool? ?? false,
  feedAfterReload: json['feed_after_reload'] as bool? ?? false,
);

Map<String, dynamic> _$QuirksToJson(Quirks instance) => <String, dynamic>{
  'needs_reset_before_job': instance.needsResetBeforeJob,
  'status_only_when_idle': instance.statusOnlyWhenIdle,
  'inverted_bitmap': instance.invertedBitmap,
  'feed_after_reload': instance.feedAfterReload,
};

DeviceProfile _$DeviceProfileFromJson(Map<String, dynamic> json) =>
    DeviceProfile(
      schemaVersion: (json['schema_version'] as num).toInt(),
      id: json['id'] as String,
      vendor: json['vendor'] as String,
      model: json['model'] as String,
      driver: json['driver'] as String,
      driverOptions: json['driver_options'] as Map<String, dynamic>? ?? {},
      match: json['match'] == null
          ? const MatchRules()
          : _deviceProfileMatchFromJson(json['match']),
      media: MediaLimits.fromJson(json['media'] as Map<String, dynamic>),
      features:
          (json['features'] as List<dynamic>?)
              ?.map((e) => $enumDecode(_$FeatureEnumMap, e))
              .toList() ??
          [],
      labelModes:
          (json['label_modes'] as List<dynamic>?)
              ?.map((e) => $enumDecode(_$LabelModeEnumMap, e))
              .toList() ??
          [],
      printMethods:
          (json['print_methods'] as List<dynamic>?)
              ?.map((e) => $enumDecode(_$PrintMethodEnumMap, e))
              .toList() ??
          [],
      rolls: json['rolls'] == null
          ? const <Roll>[]
          : rollListFromJson(json['rolls']),
      ranges: Ranges.fromJson(json['ranges'] as Map<String, dynamic>),
      transport: json['transport'] == null
          ? const TransportTuning()
          : _deviceProfileTransportFromJson(json['transport']),
      quirks: json['quirks'] == null
          ? const Quirks()
          : _deviceProfileQuirksFromJson(json['quirks']),
    );

Map<String, dynamic> _$DeviceProfileToJson(DeviceProfile instance) =>
    <String, dynamic>{
      'schema_version': instance.schemaVersion,
      'id': instance.id,
      'vendor': instance.vendor,
      'model': instance.model,
      'driver': instance.driver,
      'driver_options': instance.driverOptions,
      'match': _deviceProfileMatchToJson(instance.match),
      'media': instance.media.toJson(),
      'features': instance.features.map((e) => _$FeatureEnumMap[e]!).toList(),
      'label_modes': instance.labelModes
          .map((e) => _$LabelModeEnumMap[e]!)
          .toList(),
      'print_methods': instance.printMethods
          .map((e) => _$PrintMethodEnumMap[e]!)
          .toList(),
      'rolls': rollListToJson(instance.rolls),
      'ranges': instance.ranges.toJson(),
      'transport': _deviceProfileTransportToJson(instance.transport),
      'quirks': _deviceProfileQuirksToJson(instance.quirks),
    };

const _$FeatureEnumMap = {
  Feature.cutter: 'cutter',
  Feature.peeler: 'peeler',
  Feature.tear_bar: 'tear_bar',
  Feature.gap_sensor: 'gap_sensor',
  Feature.mark_sensor: 'mark_sensor',
  Feature.continuous: 'continuous',
  Feature.multi_roll: 'multi_roll',
  Feature.status_query: 'status_query',
  Feature.native_barcodes: 'native_barcodes',
  Feature.ribbon: 'ribbon',
  Feature.calibrate: 'calibrate',
  Feature.persist_settings: 'persist_settings',
  Feature.rewinder: 'rewinder',
};

const _$LabelModeEnumMap = {
  LabelMode.tear_off: 'tear-off',
  LabelMode.peel_off: 'peel-off',
  LabelMode.cutter: 'cutter',
  LabelMode.cutter_delayed: 'cutter-delayed',
  LabelMode.rewind: 'rewind',
  LabelMode.applicator: 'applicator',
  LabelMode.kiosk: 'kiosk',
};

const _$PrintMethodEnumMap = {
  PrintMethod.direct_thermal: 'direct-thermal',
  PrintMethod.thermal_transfer: 'thermal-transfer',
};

MediaSize _$MediaSizeFromJson(Map<String, dynamic> json) => MediaSize(
  width: (json['width'] as num).toInt(),
  length: (json['length'] as num?)?.toInt(),
);

Map<String, dynamic> _$MediaSizeToJson(MediaSize instance) => <String, dynamic>{
  'width': instance.width,
  'length': instance.length,
};

DpiChoiceFixed _$DpiChoiceFixedFromJson(Map<String, dynamic> json) =>
    DpiChoiceFixed(fixed: Dpi.fromJson(json['fixed'] as Map<String, dynamic>));

Map<String, dynamic> _$DpiChoiceFixedToJson(DpiChoiceFixed instance) =>
    <String, dynamic>{'fixed': instance.fixed.toJson()};

Margins _$MarginsFromJson(Map<String, dynamic> json) => Margins(
  top: (json['top'] as num?)?.toInt() ?? 0,
  right: (json['right'] as num?)?.toInt() ?? 0,
  bottom: (json['bottom'] as num?)?.toInt() ?? 0,
  left: (json['left'] as num?)?.toInt() ?? 0,
);

Map<String, dynamic> _$MarginsToJson(Margins instance) => <String, dynamic>{
  'top': instance.top,
  'right': instance.right,
  'bottom': instance.bottom,
  'left': instance.left,
};

Rect _$RectFromJson(Map<String, dynamic> json) => Rect(
  x: (json['x'] as num).toInt(),
  y: (json['y'] as num).toInt(),
  w: (json['w'] as num).toInt(),
  h: (json['h'] as num).toInt(),
);

Map<String, dynamic> _$RectToJson(Rect instance) => <String, dynamic>{
  'x': instance.x,
  'y': instance.y,
  'w': instance.w,
  'h': instance.h,
};

LabelMedia _$LabelMediaFromJson(Map<String, dynamic> json) => LabelMedia(
  size: MediaSize.fromJson(json['size'] as Map<String, dynamic>),
  kind: $enumDecode(_$MediaKindEnumMap, json['kind']),
  dpi: _labelMediaDpiReqFromJson(json['dpi']),
);

Map<String, dynamic> _$LabelMediaToJson(LabelMedia instance) =>
    <String, dynamic>{
      'size': instance.size.toJson(),
      'kind': _$MediaKindEnumMap[instance.kind]!,
      'dpi': _labelMediaDpiReqToJson(instance.dpi),
    };

const _$MediaKindEnumMap = {
  MediaKind.die_cut: 'die-cut',
  MediaKind.black_mark: 'black-mark',
  MediaKind.continuous: 'continuous',
  MediaKind.receipt: 'receipt',
  MediaKind.tag: 'tag',
};

PrintOptions _$PrintOptionsFromJson(Map<String, dynamic> json) => PrintOptions(
  labelMode: $enumDecodeNullable(_$LabelModeEnumMap, json['labelMode']),
  tearOffset: (json['tearOffset'] as num?)?.toInt(),
  mediaTracking: $enumDecodeNullable(
    _$MediaTrackingEnumMap,
    json['mediaTracking'],
  ),
  mediaTopOffset: (json['mediaTopOffset'] as num?)?.toInt(),
  mediaLeftOffset: (json['mediaLeftOffset'] as num?)?.toInt(),
  darknessPct: (json['darknessPct'] as num?)?.toInt(),
  resolution: json['resolution'] == null
      ? null
      : Dpi.fromJson(json['resolution'] as Map<String, dynamic>),
  roll: rollFromJson(json['roll']),
  speedIpsX10: (json['speedIpsX10'] as num?)?.toInt(),
  mediaSize: json['mediaSize'] == null
      ? null
      : MediaSize.fromJson(json['mediaSize'] as Map<String, dynamic>),
  printMethod: $enumDecodeNullable(_$PrintMethodEnumMap, json['printMethod']),
  copies: (json['copies'] as num?)?.toInt(),
  cutEvery: (json['cutEvery'] as num?)?.toInt(),
  dither: ditherFromJson(json['dither']),
  scaling: $enumDecodeNullable(_$ScalingEnumMap, json['scaling']),
  orientation: $enumDecodeNullable(_$RotationEnumMap, json['orientation']),
);

Map<String, dynamic> _$PrintOptionsToJson(PrintOptions instance) =>
    <String, dynamic>{
      'labelMode': _$LabelModeEnumMap[instance.labelMode],
      'tearOffset': instance.tearOffset,
      'mediaTracking': _$MediaTrackingEnumMap[instance.mediaTracking],
      'mediaTopOffset': instance.mediaTopOffset,
      'mediaLeftOffset': instance.mediaLeftOffset,
      'darknessPct': instance.darknessPct,
      'resolution': instance.resolution?.toJson(),
      'roll': rollToJson(instance.roll),
      'speedIpsX10': instance.speedIpsX10,
      'mediaSize': instance.mediaSize?.toJson(),
      'printMethod': _$PrintMethodEnumMap[instance.printMethod],
      'copies': instance.copies,
      'cutEvery': instance.cutEvery,
      'dither': ditherToJson(instance.dither),
      'scaling': _$ScalingEnumMap[instance.scaling],
      'orientation': _$RotationEnumMap[instance.orientation],
    };

const _$MediaTrackingEnumMap = {
  MediaTracking.gap: 'gap',
  MediaTracking.mark: 'mark',
  MediaTracking.continuous: 'continuous',
};

const _$ScalingEnumMap = {
  Scaling.none: 'none',
  Scaling.fit: 'fit',
  Scaling.fill: 'fill',
  Scaling.auto: 'auto',
};

const _$RotationEnumMap = {
  Rotation.r0: 0,
  Rotation.r90: 90,
  Rotation.r180: 180,
  Rotation.r270: 270,
};

DitherThreshold _$DitherThresholdFromJson(Map<String, dynamic> json) =>
    DitherThreshold(
      threshold: DitherThresholdParams.fromJson(
        json['threshold'] as Map<String, dynamic>,
      ),
    );

Map<String, dynamic> _$DitherThresholdToJson(DitherThreshold instance) =>
    <String, dynamic>{'threshold': instance.threshold.toJson()};

DitherThresholdParams _$DitherThresholdParamsFromJson(
  Map<String, dynamic> json,
) => DitherThresholdParams(level: (json['level'] as num).toInt());

Map<String, dynamic> _$DitherThresholdParamsToJson(
  DitherThresholdParams instance,
) => <String, dynamic>{'level': instance.level};

LengthModeAuto _$LengthModeAutoFromJson(Map<String, dynamic> json) =>
    LengthModeAuto(
      endMargin: (json['endMargin'] as num).toInt(),
      min: (json['min'] as num).toInt(),
      max: (json['max'] as num).toInt(),
    );

Map<String, dynamic> _$LengthModeAutoToJson(LengthModeAuto instance) =>
    <String, dynamic>{
      'endMargin': instance.endMargin,
      'min': instance.min,
      'max': instance.max,
    };

RepeatSpec _$RepeatSpecFromJson(Map<String, dynamic> json) => RepeatSpec(
  across: (json['across'] as num).toInt(),
  columnGap: (json['columnGap'] as num).toInt(),
);

Map<String, dynamic> _$RepeatSpecToJson(RepeatSpec instance) =>
    <String, dynamic>{
      'across': instance.across,
      'columnGap': instance.columnGap,
    };

DocumentMeta _$DocumentMetaFromJson(Map<String, dynamic> json) => DocumentMeta(
  created: json['created'] as String,
  modified: json['modified'] as String,
  tags:
      (json['tags'] as List<dynamic>?)?.map((e) => e as String).toList() ?? [],
  template: json['template'] as bool? ?? false,
  images: json['images'],
);

Map<String, dynamic> _$DocumentMetaToJson(DocumentMeta instance) =>
    <String, dynamic>{
      'created': instance.created,
      'modified': instance.modified,
      'tags': instance.tags,
      'template': instance.template,
      'images': ?instance.images,
    };

VariableDecl _$VariableDeclFromJson(Map<String, dynamic> json) => VariableDecl(
  key: json['key'] as String,
  kind: _variableDeclKindReqFromJson(json['kind']),
  label: json['label'] as String,
  isRequired: json['required'] as bool? ?? false,
  defaultValue: json['default'],
);

Map<String, dynamic> _$VariableDeclToJson(VariableDecl instance) =>
    <String, dynamic>{
      'key': instance.key,
      'kind': _variableDeclKindReqToJson(instance.kind),
      'label': instance.label,
      'required': instance.isRequired,
      'default': instance.defaultValue,
    };

VariableKindText _$VariableKindTextFromJson(Map<String, dynamic> json) =>
    VariableKindText(maxLen: (json['maxLen'] as num?)?.toInt());

Map<String, dynamic> _$VariableKindTextToJson(VariableKindText instance) =>
    <String, dynamic>{'maxLen': instance.maxLen};

VariableKindMultiline _$VariableKindMultilineFromJson(
  Map<String, dynamic> json,
) => VariableKindMultiline(maxLen: (json['maxLen'] as num?)?.toInt());

Map<String, dynamic> _$VariableKindMultilineToJson(
  VariableKindMultiline instance,
) => <String, dynamic>{'maxLen': instance.maxLen};

VariableKindNumber _$VariableKindNumberFromJson(Map<String, dynamic> json) =>
    VariableKindNumber(pattern: json['pattern'] as String?);

Map<String, dynamic> _$VariableKindNumberToJson(VariableKindNumber instance) =>
    <String, dynamic>{'pattern': instance.pattern};

VariableKindDate _$VariableKindDateFromJson(Map<String, dynamic> json) =>
    VariableKindDate(rule: json['rule'] as String?);

Map<String, dynamic> _$VariableKindDateToJson(VariableKindDate instance) =>
    <String, dynamic>{'rule': instance.rule};

VariableKindCounter _$VariableKindCounterFromJson(Map<String, dynamic> json) =>
    VariableKindCounter(
      start: (json['start'] as num).toInt(),
      step: (json['step'] as num).toInt(),
      pad: (json['pad'] as num?)?.toInt() ?? 0,
    );

Map<String, dynamic> _$VariableKindCounterToJson(
  VariableKindCounter instance,
) => <String, dynamic>{
  'start': instance.start,
  'step': instance.step,
  'pad': instance.pad,
};

VariableKindChoice _$VariableKindChoiceFromJson(Map<String, dynamic> json) =>
    VariableKindChoice(
      options: (json['options'] as List<dynamic>)
          .map((e) => e as String)
          .toList(),
    );

Map<String, dynamic> _$VariableKindChoiceToJson(VariableKindChoice instance) =>
    <String, dynamic>{'options': instance.options};

VariableKindSecret _$VariableKindSecretFromJson(Map<String, dynamic> json) =>
    VariableKindSecret(multiline: json['multiline'] as bool? ?? false);

Map<String, dynamic> _$VariableKindSecretToJson(VariableKindSecret instance) =>
    <String, dynamic>{'multiline': instance.multiline};

ElementCommon _$ElementCommonFromJson(Map<String, dynamic> json) =>
    ElementCommon(
      id: json['id'] as String,
      frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
      rotation:
          $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ??
          Rotation.r0,
      locked: json['locked'] as bool? ?? false,
      hidden: json['hidden'] as bool? ?? false,
      printIf: json['printIf'] as String?,
    );

Map<String, dynamic> _$ElementCommonToJson(ElementCommon instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
    };

TextElement _$TextElementFromJson(Map<String, dynamic> json) => TextElement(
  id: json['id'] as String,
  frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
  rotation:
      $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ?? Rotation.r0,
  locked: json['locked'] as bool? ?? false,
  hidden: json['hidden'] as bool? ?? false,
  printIf: json['printIf'] as String?,
  text: json['text'] as String,
  font: json['font'] as String?,
  sizePt: (json['sizePt'] as num?)?.toDouble() ?? 10.0,
  weight: (json['weight'] as num?)?.toInt() ?? 400,
  italic: json['italic'] as bool? ?? false,
  underline: json['underline'] as bool?,
  strikethrough: json['strikethrough'] as bool?,
  align: $enumDecodeNullable(_$HAlignEnumMap, json['align']) ?? HAlign.left,
  valign: $enumDecodeNullable(_$VAlignEnumMap, json['valign']) ?? VAlign.top,
  lineSpacing: (json['lineSpacing'] as num?)?.toDouble() ?? 1.0,
  fit: $enumDecodeNullable(_$TextFitEnumMap, json['fit']) ?? TextFit.none,
  invert: json['invert'] as bool? ?? false,
  runs: (json['runs'] as List<dynamic>?)
      ?.map((e) => TextRun.fromJson(e as Map<String, dynamic>))
      .toList(),
);

Map<String, dynamic> _$TextElementToJson(TextElement instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
      'text': instance.text,
      'font': instance.font,
      'sizePt': instance.sizePt,
      'weight': instance.weight,
      'italic': instance.italic,
      'underline': ?instance.underline,
      'strikethrough': ?instance.strikethrough,
      'align': _$HAlignEnumMap[instance.align]!,
      'valign': _$VAlignEnumMap[instance.valign]!,
      'lineSpacing': instance.lineSpacing,
      'fit': _$TextFitEnumMap[instance.fit]!,
      'invert': instance.invert,
      'runs': ?instance.runs?.map((e) => e.toJson()).toList(),
    };

const _$HAlignEnumMap = {
  HAlign.left: 'left',
  HAlign.center: 'center',
  HAlign.right: 'right',
  HAlign.justify: 'justify',
};

const _$VAlignEnumMap = {
  VAlign.top: 'top',
  VAlign.middle: 'middle',
  VAlign.bottom: 'bottom',
};

const _$TextFitEnumMap = {
  TextFit.none: 'none',
  TextFit.shrink: 'shrink',
  TextFit.wrap: 'wrap',
  TextFit.clip: 'clip',
};

BarcodeElement _$BarcodeElementFromJson(Map<String, dynamic> json) =>
    BarcodeElement(
      id: json['id'] as String,
      frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
      rotation:
          $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ??
          Rotation.r0,
      locked: json['locked'] as bool? ?? false,
      hidden: json['hidden'] as bool? ?? false,
      printIf: json['printIf'] as String?,
      symbology: $enumDecode(_$Symbology1dEnumMap, json['symbology']),
      data: json['data'] as String,
      moduleUm: (json['moduleUm'] as num).toInt(),
      heightUm: (json['heightUm'] as num).toInt(),
      humanReadable:
          $enumDecodeNullable(_$HumanReadableEnumMap, json['humanReadable']) ??
          HumanReadable.below,
      checkDigit: json['checkDigit'] as bool? ?? false,
      gs1: json['gs1'] as bool? ?? false,
    );

Map<String, dynamic> _$BarcodeElementToJson(BarcodeElement instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
      'symbology': _$Symbology1dEnumMap[instance.symbology]!,
      'data': instance.data,
      'moduleUm': instance.moduleUm,
      'heightUm': instance.heightUm,
      'humanReadable': _$HumanReadableEnumMap[instance.humanReadable]!,
      'checkDigit': instance.checkDigit,
      'gs1': instance.gs1,
    };

const _$Symbology1dEnumMap = {
  Symbology1d.code128: 'code128',
  Symbology1d.gs1_128: 'gs1-128',
  Symbology1d.ean13: 'ean13',
  Symbology1d.ean8: 'ean8',
  Symbology1d.upc_a: 'upc-a',
  Symbology1d.upc_e: 'upc-e',
  Symbology1d.code39: 'code39',
  Symbology1d.itf14: 'itf14',
  Symbology1d.codabar: 'codabar',
};

const _$HumanReadableEnumMap = {
  HumanReadable.none: 'none',
  HumanReadable.below: 'below',
  HumanReadable.above: 'above',
};

QrElement _$QrElementFromJson(Map<String, dynamic> json) => QrElement(
  id: json['id'] as String,
  frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
  rotation:
      $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ?? Rotation.r0,
  locked: json['locked'] as bool? ?? false,
  hidden: json['hidden'] as bool? ?? false,
  printIf: json['printIf'] as String?,
  payload: json['payload'],
  ecc: $enumDecodeNullable(_$EccEnumMap, json['ecc']) ?? Ecc.m,
  minModuleUm: (json['minModuleUm'] as num).toInt(),
  version: (json['version'] as num?)?.toInt(),
  logo: json['logo'] as String?,
);

Map<String, dynamic> _$QrElementToJson(QrElement instance) => <String, dynamic>{
  'id': instance.id,
  'frame': instance.frame.toJson(),
  'rotation': _$RotationEnumMap[instance.rotation]!,
  'locked': instance.locked,
  'hidden': instance.hidden,
  'printIf': instance.printIf,
  'payload': instance.payload,
  'ecc': _$EccEnumMap[instance.ecc]!,
  'minModuleUm': instance.minModuleUm,
  'version': instance.version,
  'logo': instance.logo,
};

const _$EccEnumMap = {Ecc.l: 'L', Ecc.m: 'M', Ecc.q: 'Q', Ecc.h: 'H'};

Matrix2dElement _$Matrix2dElementFromJson(Map<String, dynamic> json) =>
    Matrix2dElement(
      id: json['id'] as String,
      frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
      rotation:
          $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ??
          Rotation.r0,
      locked: json['locked'] as bool? ?? false,
      hidden: json['hidden'] as bool? ?? false,
      printIf: json['printIf'] as String?,
      symbology: $enumDecode(_$Matrix2dSymbologyEnumMap, json['symbology']),
      data: json['data'] as String,
      moduleUm: (json['moduleUm'] as num).toInt(),
      options: json['options'] as Map<String, dynamic>? ?? {},
    );

Map<String, dynamic> _$Matrix2dElementToJson(Matrix2dElement instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
      'symbology': _$Matrix2dSymbologyEnumMap[instance.symbology]!,
      'data': instance.data,
      'moduleUm': instance.moduleUm,
      'options': instance.options,
    };

const _$Matrix2dSymbologyEnumMap = {
  Matrix2dSymbology.datamatrix: 'datamatrix',
  Matrix2dSymbology.pdf417: 'pdf417',
  Matrix2dSymbology.aztec: 'aztec',
};

ImageElement _$ImageElementFromJson(Map<String, dynamic> json) => ImageElement(
  id: json['id'] as String,
  frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
  rotation:
      $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ?? Rotation.r0,
  locked: json['locked'] as bool? ?? false,
  hidden: json['hidden'] as bool? ?? false,
  printIf: json['printIf'] as String?,
  source: json['source'] as String,
  fit: $enumDecodeNullable(_$ImageFitEnumMap, json['fit']) ?? ImageFit.contain,
  dither: ditherFromJson(json['dither']),
  threshold: (json['threshold'] as num?)?.toInt(),
);

Map<String, dynamic> _$ImageElementToJson(ImageElement instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
      'source': instance.source,
      'fit': _$ImageFitEnumMap[instance.fit]!,
      'dither': ditherToJson(instance.dither),
      'threshold': instance.threshold,
    };

const _$ImageFitEnumMap = {
  ImageFit.contain: 'contain',
  ImageFit.cover: 'cover',
  ImageFit.stretch: 'stretch',
};

LineElement _$LineElementFromJson(Map<String, dynamic> json) => LineElement(
  id: json['id'] as String,
  frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
  rotation:
      $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ?? Rotation.r0,
  locked: json['locked'] as bool? ?? false,
  hidden: json['hidden'] as bool? ?? false,
  printIf: json['printIf'] as String?,
  x2: (json['x2'] as num).toInt(),
  y2: (json['y2'] as num).toInt(),
  thicknessUm: (json['thicknessUm'] as num).toInt(),
);

Map<String, dynamic> _$LineElementToJson(LineElement instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
      'x2': instance.x2,
      'y2': instance.y2,
      'thicknessUm': instance.thicknessUm,
    };

RectElement _$RectElementFromJson(Map<String, dynamic> json) => RectElement(
  id: json['id'] as String,
  frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
  rotation:
      $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ?? Rotation.r0,
  locked: json['locked'] as bool? ?? false,
  hidden: json['hidden'] as bool? ?? false,
  printIf: json['printIf'] as String?,
  strokeUm: (json['strokeUm'] as num).toInt(),
  fill: $enumDecodeNullable(_$FillEnumMap, json['fill']) ?? Fill.none,
  cornerRadiusUm: (json['cornerRadiusUm'] as num?)?.toInt() ?? 0,
);

Map<String, dynamic> _$RectElementToJson(RectElement instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
      'strokeUm': instance.strokeUm,
      'fill': _$FillEnumMap[instance.fill]!,
      'cornerRadiusUm': instance.cornerRadiusUm,
    };

const _$FillEnumMap = {
  Fill.none: 'none',
  Fill.black: 'black',
  Fill.hatch: 'hatch',
};

EllipseElement _$EllipseElementFromJson(Map<String, dynamic> json) =>
    EllipseElement(
      id: json['id'] as String,
      frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
      rotation:
          $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ??
          Rotation.r0,
      locked: json['locked'] as bool? ?? false,
      hidden: json['hidden'] as bool? ?? false,
      printIf: json['printIf'] as String?,
      strokeUm: (json['strokeUm'] as num).toInt(),
      fill: $enumDecodeNullable(_$FillEnumMap, json['fill']) ?? Fill.none,
    );

Map<String, dynamic> _$EllipseElementToJson(EllipseElement instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
      'strokeUm': instance.strokeUm,
      'fill': _$FillEnumMap[instance.fill]!,
    };

DateElement _$DateElementFromJson(Map<String, dynamic> json) => DateElement(
  id: json['id'] as String,
  frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
  rotation:
      $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ?? Rotation.r0,
  locked: json['locked'] as bool? ?? false,
  hidden: json['hidden'] as bool? ?? false,
  printIf: json['printIf'] as String?,
  format: json['format'] as String,
  offset: json['offset'] as String?,
  timezone: json['timezone'] as String?,
  style: json['style'] == null
      ? const TextStyle()
      : _dateElementStyleFromJson(json['style']),
);

Map<String, dynamic> _$DateElementToJson(DateElement instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
      'format': instance.format,
      'offset': instance.offset,
      'timezone': instance.timezone,
      'style': _dateElementStyleToJson(instance.style),
    };

CounterElement _$CounterElementFromJson(Map<String, dynamic> json) =>
    CounterElement(
      id: json['id'] as String,
      frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
      rotation:
          $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ??
          Rotation.r0,
      locked: json['locked'] as bool? ?? false,
      hidden: json['hidden'] as bool? ?? false,
      printIf: json['printIf'] as String?,
      name: json['name'] as String,
      start: (json['start'] as num).toInt(),
      step: (json['step'] as num).toInt(),
      pad: (json['pad'] as num?)?.toInt() ?? 0,
      prefix: json['prefix'] as String? ?? '',
      suffix: json['suffix'] as String? ?? '',
      style: json['style'] == null
          ? const TextStyle()
          : _counterElementStyleFromJson(json['style']),
    );

Map<String, dynamic> _$CounterElementToJson(CounterElement instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
      'name': instance.name,
      'start': instance.start,
      'step': instance.step,
      'pad': instance.pad,
      'prefix': instance.prefix,
      'suffix': instance.suffix,
      'style': _counterElementStyleToJson(instance.style),
    };

TableElement _$TableElementFromJson(Map<String, dynamic> json) => TableElement(
  id: json['id'] as String,
  frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
  rotation:
      $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ?? Rotation.r0,
  locked: json['locked'] as bool? ?? false,
  hidden: json['hidden'] as bool? ?? false,
  printIf: json['printIf'] as String?,
  columns: (json['columns'] as List<dynamic>)
      .map((e) => (e as num).toInt())
      .toList(),
  rows: (json['rows'] as List<dynamic>)
      .map(
        (e) => (e as List<dynamic>)
            .map((e) => TableCell.fromJson(e as Map<String, dynamic>))
            .toList(),
      )
      .toList(),
  borders: json['borders'] as bool? ?? false,
);

Map<String, dynamic> _$TableElementToJson(
  TableElement instance,
) => <String, dynamic>{
  'id': instance.id,
  'frame': instance.frame.toJson(),
  'rotation': _$RotationEnumMap[instance.rotation]!,
  'locked': instance.locked,
  'hidden': instance.hidden,
  'printIf': instance.printIf,
  'columns': instance.columns,
  'rows': instance.rows.map((e) => e.map((e) => e.toJson()).toList()).toList(),
  'borders': instance.borders,
};

GroupElement _$GroupElementFromJson(Map<String, dynamic> json) => GroupElement(
  id: json['id'] as String,
  frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
  rotation:
      $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ?? Rotation.r0,
  locked: json['locked'] as bool? ?? false,
  hidden: json['hidden'] as bool? ?? false,
  printIf: json['printIf'] as String?,
  children: elementListFromJson(json['children']),
);

Map<String, dynamic> _$GroupElementToJson(GroupElement instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
      'children': elementListToJson(instance.children),
    };

RawElement _$RawElementFromJson(Map<String, dynamic> json) => RawElement(
  id: json['id'] as String,
  frame: Rect.fromJson(json['frame'] as Map<String, dynamic>),
  rotation:
      $enumDecodeNullable(_$RotationEnumMap, json['rotation']) ?? Rotation.r0,
  locked: json['locked'] as bool? ?? false,
  hidden: json['hidden'] as bool? ?? false,
  printIf: json['printIf'] as String?,
  language: _rawElementLanguageReqFromJson(json['language']),
  data: json['data'] as String,
);

Map<String, dynamic> _$RawElementToJson(RawElement instance) =>
    <String, dynamic>{
      'id': instance.id,
      'frame': instance.frame.toJson(),
      'rotation': _$RotationEnumMap[instance.rotation]!,
      'locked': instance.locked,
      'hidden': instance.hidden,
      'printIf': instance.printIf,
      'language': _rawElementLanguageReqToJson(instance.language),
      'data': instance.data,
    };

LanguageOther _$LanguageOtherFromJson(Map<String, dynamic> json) =>
    LanguageOther(other: json['other'] as String);

Map<String, dynamic> _$LanguageOtherToJson(LanguageOther instance) =>
    <String, dynamic>{'other': instance.other};

TextRun _$TextRunFromJson(Map<String, dynamic> json) => TextRun(
  start: (json['start'] as num).toInt(),
  len: (json['len'] as num).toInt(),
  weight: (json['weight'] as num?)?.toInt(),
  italic: json['italic'] as bool?,
  underline: json['underline'] as bool?,
  strikethrough: json['strikethrough'] as bool?,
);

Map<String, dynamic> _$TextRunToJson(TextRun instance) => <String, dynamic>{
  'start': instance.start,
  'len': instance.len,
  'weight': ?instance.weight,
  'italic': ?instance.italic,
  'underline': ?instance.underline,
  'strikethrough': ?instance.strikethrough,
};

TextStyle _$TextStyleFromJson(Map<String, dynamic> json) => TextStyle(
  font: json['font'] as String?,
  sizePt: (json['sizePt'] as num?)?.toDouble() ?? 10.0,
  weight: (json['weight'] as num?)?.toInt() ?? 400,
  align: $enumDecodeNullable(_$HAlignEnumMap, json['align']) ?? HAlign.left,
);

Map<String, dynamic> _$TextStyleToJson(TextStyle instance) => <String, dynamic>{
  'font': instance.font,
  'sizePt': instance.sizePt,
  'weight': instance.weight,
  'align': _$HAlignEnumMap[instance.align]!,
};

TableCell _$TableCellFromJson(Map<String, dynamic> json) => TableCell(
  text: json['text'] as String,
  style: json['style'] == null
      ? const TextStyle()
      : _tableCellStyleFromJson(json['style']),
  valign: $enumDecodeNullable(_$VAlignEnumMap, json['valign']) ?? VAlign.top,
  fit: $enumDecodeNullable(_$TextFitEnumMap, json['fit']) ?? TextFit.none,
  invert: json['invert'] as bool? ?? false,
);

Map<String, dynamic> _$TableCellToJson(TableCell instance) => <String, dynamic>{
  'text': instance.text,
  'style': _tableCellStyleToJson(instance.style),
  'valign': _$VAlignEnumMap[instance.valign]!,
  'fit': _$TextFitEnumMap[instance.fit]!,
  'invert': instance.invert,
};

LabelDocument _$LabelDocumentFromJson(Map<String, dynamic> json) =>
    LabelDocument(
      schemaVersion: (json['schemaVersion'] as num).toInt(),
      id: json['id'] as String,
      name: json['name'] as String,
      media: LabelMedia.fromJson(json['media'] as Map<String, dynamic>),
      orientation:
          $enumDecodeNullable(_$RotationEnumMap, json['orientation']) ??
          Rotation.r0,
      margins: json['margins'] == null
          ? const Margins()
          : _labelDocumentMarginsFromJson(json['margins']),
      variables:
          (json['variables'] as List<dynamic>?)
              ?.map((e) => VariableDecl.fromJson(e as Map<String, dynamic>))
              .toList() ??
          [],
      elements: json['elements'] == null
          ? const <Element>[]
          : elementListFromJson(json['elements']),
      printDefaults: json['printDefaults'] == null
          ? const PrintOptions()
          : _labelDocumentPrintDefaultsFromJson(json['printDefaults']),
      lengthMode: json['lengthMode'] == null
          ? const LengthModeFixed()
          : _labelDocumentLengthModeFromJson(json['lengthMode']),
      repeat: json['repeat'] == null
          ? null
          : RepeatSpec.fromJson(json['repeat'] as Map<String, dynamic>),
      meta: DocumentMeta.fromJson(json['meta'] as Map<String, dynamic>),
      editorValues: json['editorValues'],
    );

Map<String, dynamic> _$LabelDocumentToJson(
  LabelDocument instance,
) => <String, dynamic>{
  'schemaVersion': instance.schemaVersion,
  'id': instance.id,
  'name': instance.name,
  'media': instance.media.toJson(),
  'orientation': _$RotationEnumMap[instance.orientation]!,
  'margins': _labelDocumentMarginsToJson(instance.margins),
  'variables': instance.variables.map((e) => e.toJson()).toList(),
  'elements': elementListToJson(instance.elements),
  'printDefaults': _labelDocumentPrintDefaultsToJson(instance.printDefaults),
  'lengthMode': _labelDocumentLengthModeToJson(instance.lengthMode),
  'repeat': instance.repeat?.toJson(),
  'meta': instance.meta.toJson(),
  'editorValues': ?instance.editorValues,
};

MediaProfile _$MediaProfileFromJson(Map<String, dynamic> json) => MediaProfile(
  schemaVersion: (json['schemaVersion'] as num).toInt(),
  id: json['id'] as String,
  name: json['name'] as String,
  kind: $enumDecode(_$MediaKindEnumMap, json['kind']),
  size: MediaSize.fromJson(json['size'] as Map<String, dynamic>),
  gapOrMark: (json['gapOrMark'] as num?)?.toInt(),
  labelsAcross: (json['labelsAcross'] as num).toInt(),
  columnGap: (json['columnGap'] as num).toInt(),
  cornerRadius: (json['cornerRadius'] as num).toInt(),
  margins: Margins.fromJson(json['margins'] as Map<String, dynamic>),
  dpi: _mediaProfileDpiReqFromJson(json['dpi']),
  options: PrintOptions.fromJson(json['options'] as Map<String, dynamic>),
  pinnedPrinter: json['pinnedPrinter'] as String?,
  vendorCode: json['vendorCode'] as String?,
);

Map<String, dynamic> _$MediaProfileToJson(MediaProfile instance) =>
    <String, dynamic>{
      'schemaVersion': instance.schemaVersion,
      'id': instance.id,
      'name': instance.name,
      'kind': _$MediaKindEnumMap[instance.kind]!,
      'size': instance.size.toJson(),
      'gapOrMark': instance.gapOrMark,
      'labelsAcross': instance.labelsAcross,
      'columnGap': instance.columnGap,
      'cornerRadius': instance.cornerRadius,
      'margins': instance.margins.toJson(),
      'dpi': _mediaProfileDpiReqToJson(instance.dpi),
      'options': instance.options.toJson(),
      'pinnedPrinter': instance.pinnedPrinter,
      'vendorCode': instance.vendorCode,
    };
