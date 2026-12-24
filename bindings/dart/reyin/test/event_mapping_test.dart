import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:reyin/reyin.dart';
import 'package:reyin/src/impl_reyin.dart';
import 'package:reyin/src/mapping.dart';

JobInfo _job(String id) => JobInfo(
      id: id,
      printerId: 'printer',
      state: JobState.pending,
      title: 'title',
      origin: const ApiOrigin(),
      created: DateTime.utc(2026, 1, 1),
      updated: DateTime.utc(2026, 1, 1),
    );

const PrinterInfo _printer = PrinterInfo(
  id: 'printer',
  name: 'Printer',
  profileId: 'sim',
  address: DeviceAddress(kind: TransportKind.simulator, address: 'sim:1'),
  state: PrinterState.idle,
);

void main() {
  test('text cut off at the label edge is an error with its own message', () {
    final warning = previewFromWire({
      'warnings': [
        {'type': 'text-cut-off', 'element': 'title'},
      ],
    }, Uint8List(0))
        .warnings
        .single;
    expect(warning.message,
        'Text in title runs past the label edge and is cut off.');
    expect(warning.severity, LayoutWarningSeverity.error);
    expect(warning.elementId, 'title');
  });

  test('job events map to their job id', () {
    final job = _job('job-1');
    final events = <ReyinEvent>[
      JobQueuedEvent(job),
      JobProgressEvent(job),
      JobPausedEvent(job, const OfflinePauseReason()),
      JobResumedEvent(job),
      JobReconnectingEvent(job),
      JobCompletedEvent(job),
      JobFailedEvent(job, ErrorCode.internal),
      JobCanceledEvent(job),
    ];
    for (final event in events) {
      expect(jobIdOfEvent(event), 'job-1',
          reason: event.runtimeType.toString());
    }
  });

  test('non-job events map to null', () {
    final nonJob = <ReyinEvent>[
      const PrinterAddedEvent(_printer),
      const PrinterRemovedEvent('printer'),
      const PrinterStatusEvent(
        'printer',
        PrinterStatus(state: PrinterState.idle),
      ),
    ];
    for (final event in nonJob) {
      expect(jobIdOfEvent(event), isNull, reason: event.runtimeType.toString());
    }
  });
}
