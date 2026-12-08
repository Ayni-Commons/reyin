# Daemon guide: reyind

reyind is the backend binary that runs a print server, a sync hub, or both. It runs
on Unix systems; a Windows service is not implemented.

## Modes

    reyind                       print server (Manager + IPP server)
    reyind --hub                 print server + SQLite hub
    reyind --hub-only            SQLite hub only
    reyind --pdf-worker          per-document PDF child process

The print server binds loopback by default. The PDF worker is a per-document child
under the same UID: it provides crash isolation only, not a sandbox. Release builds contain no PDFium (a developer build can enable it with `--features pdfium`; `pdf.engine = "pdfium"` is refused otherwise); the opt-in PDFium worker is an open, unaccepted residual (AR-1; see KNOWN-ISSUES.md).

## Configuration

Configuration is a TOML file with a data_dir, control socket path, TLS mode and hub
options. See bins/reyind/contrib/reyind.toml.example.
Key points:

- The data dir is tightened to 0700.
- The control socket is a local Unix socket (0600) with constant-time token auth.
- The hub database is owner-only (0600).
- A second hub process on the same hub database is refused via its `<database>.lock` file.
- A second instance in the same data dir is refused via an instance lock.
- Webhook deliveries wait in `automation.db` in the data dir until they are handed to a flow.
  A signed delivery keeps the buyer's order (names, addresses, items) for at most 24 hours
  (setting range 1 to 24 hours, default 24; the sweep that removes it runs at least hourly, so allow up to one more hour); the order is removed when the delivery is handed
  over, dropped or expired, and the file's write-ahead log is truncated afterwards. Run
  contexts hold order data until the run ends. `hooks.purge` clears held orders on demand; the orders it clears
  will not print, and runs already started keep their copy; `hooks.deliveries` lists deliveries without any order data. Exclude the data directory from cloud backups
  and from Time Machine. If you do not, say plainly to whoever owns those backups that they
  can hold up to 24 hours of order data, and that a restored backup can bring back orders
  that were already removed.
- A flow file names its connections by alias (for example `shop`). When you import it you give
  `bindings`, and a connection alias may be bound to a connection of your configuration that has
  a different name, for example `{"connections": {"shop": "shop-eu"}, ...}`. The stored flow then
  uses `shop-eu` everywhere; the summary you approve lists the pairs (`renamed_connections`) and
  its hash covers them. For a flow you hold for approval, call `flow.get` with the same
  `bindings` to see the summary and hash that approval will need. Printers and templates are
  bound to the name of the same text. A later revision of the file that still says `shop` is held
  again until you approve it with the mapping.

## IPP listener and web pages

The IPP print server is on by default and listens on `127.0.0.1:8631` only. It has no credential: any program on this computer can print, cancel and list jobs through it. Web pages cannot use it. A request is refused (403, before its body is read) when it carries an `Origin` header, which browsers send, or when the name it asks for is not one of `localhost`, `127.0.0.1` or `[::1]` (a port after the name is fine). This stops a web page that points its own name at 127.0.0.1. Any other name for this computer is refused too, so use one of these three in the printer address, for example `ipp://localhost:8631/ipp/print/<queue>`.

## Same-user access in the default mode (T142)

**The High remains in the default single-user desktop mode: any process running as the same user can read the data directory and the control token and drive the daemon.** The data directory is 0700, the control socket is 0600 and the control token is a file in the data directory, but all of them belong to the user who runs `reyind`, so malware running as that user can read the token, call the control API (including `flow.approve_import` and `batch` methods, subject to the confirmation rules) and read what the daemon keeps, such as held webhook orders and secret files the user can read. The operating-system keychain backend is not built, so secrets come from the environment or a user-only file.

A service-user mode (a dedicated account for `reyind`, the data directory 0700 for that account, a control socket reachable by a group with the peer-credential check) narrows this on Linux (next section); it is opt-in. Threat T142 stays an open High, listed in KNOWN-ISSUES.md at the repository root; it is not accepted (MD-21).

## Service-user mode on Linux

The mode is opt-in and the default mode above is unchanged (MD-63). It has been checked in a container lab, not yet on a full real host; the install script and its guide are in [service-user](service-user.md).

On Linux an opt-in service-user mode narrows the default-mode High. `reyind` runs as a system account named `reyin`; the data directory (`/var/lib/reyin`) is 0700 for that account, so another user id, including the person's own programs, cannot read the database, the secrets or the held orders. The person still drives the daemon through a control directory (`/run/reyin`, 0750, group `reyin-control`) that holds a 0660 socket and a 0640 token. Two independent gates decide who connects: the kernel's group check on the socket, and the daemon's check of the connecting user id against an explicit `allowed_users` list.

<a href="../diagrams/automation/svg/automation-service-user.svg"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../diagrams/automation/svg/automation-service-user-dark.svg">
  <img src="../diagrams/automation/svg/automation-service-user.svg" alt="Who can reach what in service-user mode: the person reaches the control directory through the group, other accounts are refused, input files go through the inbox, and the data directory is open to the service account only">
</picture></a>

The IPP print server is outside both gates: it has no credential, so in this mode any local account could print, cancel and read jobs through it and feed documents to the decoders that run as the service account. The shipped policy file therefore sets `[ipp] enabled = false`; if you turn it on, `reyind` logs a warning that names this exposure at every start. Details in [service-user](service-user.md#what-it-installs).

What stays open, in plain words: **a program running as a person on the allowed list can read the group-readable token and drive the control API.** The confirmation rules are only a weak bound on that, because `confirm` is an assertion that a token holder can send (CA-24); the kill switch and the daily caps also limit it. The mode protects what the daemon keeps and its own secrets, not the person's session (a High residual that is not accepted). Approval outside the person's session would close it and is not built yet.

How a person uses it:

- Service mode is chosen explicitly: set `REYIN_CONTROL_DIR=/run/reyin` or pass `--control-dir`. There is no automatic detection and no fallback to the default mode, in either direction. The client checks the owner, mode and group of the control directory, socket and token before it sends the token.
- The client reads the account and group from `/etc/passwd` and `/etc/group` and requires both files, and `/etc` itself, to be owned by root and not writable by group or others. A process of the same user can unset `REYIN_CONTROL_DIR` in the shell profile and so fall back to the default mode; no service token is sent then, but the command's data goes to whatever answers there. The mode is never detected, so this stays a known same-user limit.
- The commands that talk to the daemon are `reyin daemon`, `reyin automation`, `reyin flow` and `reyin hooks`, and the editor. `reyin batch` runs in the CLI process and does not use the service account. `reyin inbox put` uses the explicit mode only to check the account and group, and sends no request to the daemon.
- The daemon cannot read files in a home directory, so files for it go through the inbox (`/var/lib/reyin-inbox`): use `reyin inbox put FILE`, or `cp` followed by `chmod 660` (a plain `cp` under a restrictive umask leaves a file the daemon cannot read). The inbox is writable by the group, so it is never a place for secrets, and its files are order data that every group member can read. Nothing removes them: delete them after the run. Group members can delete each other's files, which is fine for one person.
- `reyin inbox put FILE` is Linux only and needs the service mode (`--control-dir` or `REYIN_CONTROL_DIR`, as above; it is never detected and never defaults). It copies one regular file of at most 64 MiB into the inbox whole, as mode 0660, under a random name (the extension is kept when it is 1 to 8 lowercase letters or digits), and prints the new path (`--json`: `path`, `name`, `bytes`, `mode`). It never replaces an entry and never deletes one. It first checks that the inbox is a directory (a link in the last part of its path is refused) of the service account, of the control group, with exactly mode 2770, and refuses (exit 5, naming the check) when it is not. Do not change the source file while it is being copied: that is unsupported, and the command only makes a best effort to notice it. The file is written to an unnamed temporary file inside the inbox and given its name only when it is complete, so no other member ever sees a partial file or a temporary name. If the file system or kernel cannot make such a file, or the link is refused (for example because `/proc` is not mounted), the command refuses with the check name `inbox_tmpfile` or `inbox_publish` and does not try a slower route: use `cp` followed by `chmod 660`. It needs no administrator rights. If a member of the group changes the new entry in the instant after it is published, the command reports an error that names the entry and leaves it in place for you to check. The inbox path is fixed; an install that moved the daemon's `input_dirs` elsewhere will see the daemon refuse the file, which is a safe failure. The daemon's control socket must exist for the checks to pass, so start the daemon first.
- The data directory of an earlier default-mode run is exactly what T142 describes. Moving it to the service account gains nothing until the old copy is deleted and its secrets are rotated. Install with `--no-start` and migrate before the unit first starts, because a started service fills its data directory and the migration never merges (the order and the recovery are in [service-user](service-user.md#migrate-an-earlier-data-directory)).
- Linux only. macOS (Bluetooth and USB printing need the user session) and Windows keep the default mode and its open High. Shared machines, per-person tokens or roles, approval by a second person and audit reporting are team features and are not built.

The configuration file is policy: it is owned by root (recommended `root:reyin`, mode 0640) with no group or other write bit, in a directory chain owned by root, and the daemon refuses to start in service mode otherwise, so neither the person nor a compromised daemon can edit `allowed_users`, `group` or `input_dirs`.

The hardening the unit carries (a system-call filter is not part of it yet): `NoNewPrivileges=yes`, `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateTmp=yes`, `UMask=0077`, `StateDirectoryMode=0700`, `ConfigurationDirectory=reyin`, `ProtectKernelTunables=yes`, `ProtectKernelModules=yes`, `ProtectControlGroups=yes`, `ProtectClock=yes`, `ProtectProc=invisible`, `RestrictSUIDSGID=yes`, `RestrictNamespaces=yes`, `LockPersonality=yes`, `SystemCallArchitectures=native`, `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK AF_BLUETOOTH`, an empty `CapabilityBoundingSet=` (`CAP_NET_BIND_SERVICE` only when a bound port is below 1024), `LimitCORE=0`, `ReadWritePaths=/var/lib/reyin /run/reyin`, and `ReadOnlyPaths=/var/lib/reyin-inbox` (the daemon only reads the inbox). It needs systemd 247 or newer and a group `lp` on the host. USB access needs device access: `PrivateDevices=no` for now, and a `DevicePolicy=closed` allow list for USB printers is still to be tried on hardware, together with Bluetooth.

The configuration keys are listed in `bins/reyind/contrib/reyind.toml.example` (CA-30).

## Hub options

    --hub-admin-socket PATH  operator service (read root key, set/read quota,
                              close/reopen a device or workspace)

The daemon's hub verifies no access tickets: it admits every paired device in its
roster. The removed `[hub] auth_jwks` setting and `--hub-auth-jwks` flag make the
daemon refuse to start. The daemon serves one workspace, so creation tickets
are not accepted. The admin socket is local only and never exposed on the
network.

## Admin surface

The admin socket supports status, quota, root_key, close_device and close_workspace.
It is protected by an owner-only 0600 socket and a validated owner-only parent
directory; it has no token or peer-credential check, so any same-UID process can
administer the hub (a known residual under investigation).

## Service files

Prepared but never installed:

- Linux: bins/reyind/contrib/systemd/reyind.service
- macOS: bins/reyind/contrib/launchd/com.reyin.reyind.plist

## Connector subcommands

reyind connect enrol|run|status are implemented; the connector crate has fake-relay tests. Live relay/TLS, the full operation set and test vectors and fuzzing are not implemented yet.

## Verifying

    cargo test -p reyind --test daemon

runs 31 tests covering IPP serving, authenticated control, hub mode, admin socket,
cleanup and service-file checks.

See services.md for the library-side IPP/sync/connector surfaces, and
KNOWN-ISSUES.md at the repository root for open security limits.
