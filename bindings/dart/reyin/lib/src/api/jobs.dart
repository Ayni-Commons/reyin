// SPDX-License-Identifier: MIT OR Apache-2.0
// Job and event values exposed by the Reyin Dart binding. Names, fields and
// signatures are the editor contract; prose and implementation are ours.
import 'errors.dart';
import 'printer.dart';

/// Where a print job is in its lifecycle.
enum JobState {
  pending,
  processing,
  paused,
  reconnecting,
  held,
  completed,
  canceled,
  failed;

  static const Set<JobState> _finished = <JobState>{
    completed,
    canceled,
    failed,
  };

  /// Whether no further transition is expected from this state.
  bool get isTerminal => _finished.contains(this);
}

/// The origin of a job.
sealed class JobOrigin {
  const JobOrigin();
}

/// A job created through the in-app API.
final class ApiOrigin extends JobOrigin {
  /// Creates an API origin.
  const ApiOrigin();
}

/// A job received by the embedded IPP server.
final class IppOrigin extends JobOrigin {
  /// Creates an IPP origin.
  const IppOrigin({required this.jobId, this.user});

  /// The numeric IPP job id.
  final int jobId;

  /// The authenticated user, if IPP supplied one.
  final String? user;
}

/// A job started by the command-line tool.
final class CliOrigin extends JobOrigin {
  /// Creates a CLI origin.
  const CliOrigin();
}

/// A job replicated from another synced device.
final class SyncOrigin extends JobOrigin {
  /// Creates a sync origin.
  const SyncOrigin({required this.device});

  /// The originating device id.
  final String device;
}

/// Why a job stopped before finishing.
sealed class PauseReason {
  const PauseReason();
}

/// The printer reported one or more stop conditions.
final class PrinterPauseReason extends PauseReason {
  /// Creates a printer pause.
  const PrinterPauseReason(this.reasons);

  /// The reported conditions, most severe first.
  final List<PrinterStateReason> reasons;
}

/// The connection was not restored within the reconnect window.
final class OfflinePauseReason extends PauseReason {
  /// Creates an offline pause.
  const OfflinePauseReason();
}

/// The app restarted while the job was printing.
final class HostRestartedPauseReason extends PauseReason {
  /// Creates a host-restart pause.
  const HostRestartedPauseReason();
}

/// Labels in the range may have printed; the user must decide.
final class NeedsUserPauseReason extends PauseReason {
  /// Creates a user-decision pause over the inclusive range [from]..[to].
  const NeedsUserPauseReason({required this.from, required this.to});

  /// First label that might have printed.
  final int from;

  /// Last label that might have printed.
  final int to;
}

/// A secret value was needed but was not retained across a restart.
final class SecretsNotRetainedPauseReason extends PauseReason {
  /// Creates a secrets pause.
  const SecretsNotRetainedPauseReason();
}

/// The job sat paused for more than a day.
final class ExpiredPauseReason extends PauseReason {
  /// Creates an expiry pause.
  const ExpiredPauseReason();
}

/// The user held the job.
final class UserHoldPauseReason extends PauseReason {
  /// Creates a user-hold pause.
  const UserHoldPauseReason();
}

/// The point a paused job continues from.
sealed class ResumeFrom {
  const ResumeFrom();
}

/// Continue at the first label whose print was not confirmed.
final class ResumeFirstUnconfirmed extends ResumeFrom {
  /// Creates the resume point.
  const ResumeFirstUnconfirmed();
}

/// Continue at an explicit label number.
final class ResumeLabel extends ResumeFrom {
  /// Creates the resume point.
  const ResumeLabel(this.label);

  /// The label number to start at.
  final int label;
}

/// Skip the doubtful labels and continue after them.
final class ResumeSkip extends ResumeFrom {
  /// Creates the resume point.
  const ResumeSkip();
}

/// A point-in-time description of a job.
class JobInfo {
  /// Creates a job snapshot.
  const JobInfo({
    required this.updated,
    required this.title,
    required this.state,
    required this.printerId,
    required this.origin,
    required this.id,
    required this.created,
    this.error,
    this.pauseReason,
    this.labelsSent = 0,
    this.labelsTotal,
    this.labelsConfirmed = 0,
  });

  /// Last update timestamp.
  final DateTime updated;

  /// Human-readable job title.
  final String title;

  /// Current lifecycle state.
  final JobState state;

  /// The printer handling the job.
  final String printerId;

  /// Who submitted the job.
  final JobOrigin origin;

  /// The job id.
  final String id;

  /// Creation timestamp.
  final DateTime created;

  /// The failure code after a failure.
  final ErrorCode? error;

  /// Why the job is paused, if it is.
  final PauseReason? pauseReason;

  /// Total label count, when known ahead of time.
  final int? labelsTotal;

  /// Labels the printer confirmed.
  final int labelsConfirmed;

  /// Labels handed to the printer so far.
  final int labelsSent;
}

/// Query options for the job history.
class JobFilter {
  /// Creates a filter.
  const JobFilter({
    this.limit = 50,
    this.states = const [],
    this.printerId,
    this.before,
  });

  /// Maximum number of records to return.
  final int limit;

  /// Restrict to these states; empty means every state.
  final List<JobState> states;

  /// Restrict to one printer.
  final String? printerId;

  /// Return only jobs older than this job id.
  final String? before;
}

/// Something that happened to a printer or a job.
sealed class ReyinEvent {
  const ReyinEvent();
}

/// A printer became available.
final class PrinterAddedEvent extends ReyinEvent {
  /// Creates the event.
  const PrinterAddedEvent(this.printer);

  /// The discovered printer.
  final PrinterInfo printer;
}

/// A printer is no longer available.
final class PrinterRemovedEvent extends ReyinEvent {
  /// Creates the event.
  const PrinterRemovedEvent(this.printerId);

  /// The removed printer id.
  final String printerId;
}

/// A printer reported a new status.
final class PrinterStatusEvent extends ReyinEvent {
  /// Creates the event.
  const PrinterStatusEvent(this.printerId, this.status);

  /// The printer id.
  final String printerId;

  /// The new status snapshot.
  final PrinterStatus status;
}

/// A job entered the queue.
final class JobQueuedEvent extends ReyinEvent {
  /// Creates the event.
  const JobQueuedEvent(this.job);

  /// The job snapshot.
  final JobInfo job;
}

/// A job made progress.
final class JobProgressEvent extends ReyinEvent {
  /// Creates the event.
  const JobProgressEvent(this.job);

  /// The job snapshot.
  final JobInfo job;
}

/// A job was paused.
final class JobPausedEvent extends ReyinEvent {
  /// Creates the event.
  const JobPausedEvent(this.job, this.reason);

  /// The job snapshot.
  final JobInfo job;

  /// The reason the job paused.
  final PauseReason reason;
}

/// A paused job continued.
final class JobResumedEvent extends ReyinEvent {
  /// Creates the event.
  const JobResumedEvent(this.job);

  /// The job snapshot.
  final JobInfo job;
}

/// The job is waiting for its printer to come back.
final class JobReconnectingEvent extends ReyinEvent {
  /// Creates the event.
  const JobReconnectingEvent(this.job);

  /// The job snapshot.
  final JobInfo job;
}

/// A job finished successfully.
final class JobCompletedEvent extends ReyinEvent {
  /// Creates the event.
  const JobCompletedEvent(this.job);

  /// The job snapshot.
  final JobInfo job;
}

/// A job failed.
final class JobFailedEvent extends ReyinEvent {
  /// Creates the event.
  const JobFailedEvent(this.job, this.error);

  /// The job snapshot.
  final JobInfo job;

  /// The failure code.
  final ErrorCode error;
}

/// A job was cancelled.
final class JobCanceledEvent extends ReyinEvent {
  /// Creates the event.
  const JobCanceledEvent(this.job);

  /// The job snapshot.
  final JobInfo job;
}
