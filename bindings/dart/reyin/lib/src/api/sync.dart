// SPDX-License-Identifier: MIT OR Apache-2.0
// Encrypted-workspace sync values and client surface for the Reyin binding.
/// The kind of a synced library entry.
enum ItemKind {
  label,
  template,
  mediaProfile,
  deviceProfile,
  settings,
  asset,
  directory,
}

/// A workspace a device is joined to.
class WorkspaceInfo {
  /// Creates a workspace description.
  const WorkspaceInfo({
    required this.deviceId,
    required this.name,
    required this.id,
    this.isAdmin = false,
  });

  /// This device's own id.
  final String deviceId;

  /// The workspace display name.
  final String name;

  /// The workspace identifier.
  final String id;

  /// Whether this device can approve or revoke other devices.
  final bool isAdmin;
}

/// A device that asked to join the workspace.
class JoinRequest {
  /// Creates a join request.
  const JoinRequest({
    required this.verificationCode,
    required this.deviceName,
    required this.deviceId,
  });

  /// The six-digit code both devices display.
  final String verificationCode;

  /// The requesting device's display name.
  final String deviceName;

  /// The requesting device id.
  final String deviceId;
}

/// Summary metadata for a synced library entry.
class ItemMeta {
  /// Creates item metadata.
  const ItemMeta({
    required this.updated,
    required this.name,
    required this.kind,
    required this.id,
    this.containsSecrets = false,
    this.revision = 1,
  });

  /// Last modification time.
  final DateTime updated;

  /// Display name.
  final String name;

  /// The entry kind.
  final ItemKind kind;

  /// The entry id.
  final String id;

  /// Whether the entry carries a secret value.
  final bool containsSecrets;

  /// Current revision number.
  final int revision;
}

/// One entry from an item's revision history.
class Revision {
  /// Creates a revision record.
  const Revision({
    required this.updated,
    required this.deviceId,
    required this.revision,
    required this.id,
  });

  /// When this revision was written.
  final DateTime updated;

  /// The device that wrote it.
  final String deviceId;

  /// The revision number.
  final int revision;

  /// The item id this revision belongs to.
  final String id;
}

/// One node in the library tree.
class DirectoryEntry {
  /// Creates a directory entry.
  const DirectoryEntry({
    required this.name,
    required this.kind,
    this.itemId,
    this.children = const [],
  });

  /// Display name of the node.
  final String name;

  /// What the node represents.
  final ItemKind kind;

  /// The item id, when the node is an item rather than a folder.
  final String? itemId;

  /// Child nodes, for folders.
  final List<DirectoryEntry> children;
}

/// Something reported by the sync client.
sealed class SyncEvent {
  const SyncEvent();
}

/// The client connected to a workspace hub.
final class SyncConnected extends SyncEvent {
  /// Creates the event.
  const SyncConnected(this.workspace);

  /// The workspace that was joined.
  final WorkspaceInfo workspace;
}

/// The connection to the hub was lost.
final class SyncDisconnected extends SyncEvent {
  /// Creates the event.
  const SyncDisconnected();
}

/// Another device asked to join.
final class SyncJoinRequested extends SyncEvent {
  /// Creates the event.
  const SyncJoinRequested(this.request);

  /// The pending request.
  final JoinRequest request;
}

/// A library item changed.
final class SyncItemChanged extends SyncEvent {
  /// Creates the event.
  const SyncItemChanged(this.item);

  /// Metadata for the item.
  final ItemMeta item;
}

/// A stored library item could not be loaded and is left out of the library.
final class SyncItemSkipped extends SyncEvent {
  /// Creates the event.
  const SyncItemSkipped(this.id);

  /// The id of the skipped item.
  final String id;
}

/// A device was revoked from the workspace.
final class SyncDeviceRevoked extends SyncEvent {
  /// Creates the event.
  const SyncDeviceRevoked(this.deviceId);

  /// The revoked device id.
  final String deviceId;
}

/// The workspace sync client.
abstract class SyncClient {
  /// Joins the hub at [hub].
  ///
  /// The scheme must be `wss`. `ws` is accepted only for a literal loopback
  /// address (`127.0.0.0/8`, `::1`; not the name `localhost`). Any other
  /// endpoint (plaintext to another host, user information in the URL, an odd
  /// host spelling) is refused before a socket opens, with the error code
  /// `E_INSECURE_CHANNEL`. TLS is 1.3 only and there is no option to weaken it.
  Future<void> connect(Uri hub);

  /// Accepts a pairing URI after the user confirms the code.
  ///
  /// The pairing URI is data from a scanned code, so its hub goes through the
  /// same rules as [connect]. A certificate fingerprint in the URI applies to a
  /// `wss` hub only; a fingerprint with a plaintext hub is refused with
  /// `E_INSECURE_CHANNEL` (it is never dropped silently).
  Future<WorkspaceInfo> pair(Uri pairingUri);

  /// The current pairing verification code, when pairing.
  String? get verificationCode;

  /// Creates a single-use offer to share with another device.
  Future<Uri> createPairingOffer();

  /// Devices currently waiting for approval.
  List<JoinRequest> get pendingJoins;

  /// Approves [request].
  Future<void> approveJoin(JoinRequest request);

  /// Rejects [request].
  Future<void> rejectJoin(JoinRequest request);

  /// Revokes [deviceId] from the workspace.
  Future<void> revokeDevice(String deviceId);

  /// Library entries, optionally narrowed to [kind].
  List<ItemMeta> items({ItemKind? kind});

  /// Loads and decodes one typed item.
  Future<T> get<T>(String id);

  /// Stores [item] in the workspace.
  Future<void> put(Object item);

  /// The revision history for item [id].
  List<Revision> history(String id);

  /// Restores [revisionId] for item [id].
  Future<void> restore(String id, String revisionId);

  /// The current library tree.
  List<DirectoryEntry> get directory;

  /// The sync event stream.
  Stream<SyncEvent> get events;
}

/// Another device was approved into the workspace.
final class SyncJoinApproved extends SyncEvent {
  /// Creates the event.
  const SyncJoinApproved(this.deviceId);

  /// The approved device id.
  final String deviceId;
}
