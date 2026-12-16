# Daemon guide: reyind

reyind is the backend binary that runs a print server, a sync hub, or both. It runs
on Unix systems; a Windows service is not implemented.

## Who this is for

`reyind` is the background program behind three things the `reyin` command cannot do alone:
**share a printer on the network** (an IPP print queue other computers can use), **run flows**
(printing without you pressing a button, see [flows](flows.md)), and **hold a sync hub** for the
editor. If you only print from the editor or a spreadsheet, you do not need it.

If you run it on a machine of your own (a small server, a shop computer), read in this order:
this section, then [Modes](#modes) and [Configuration](#configuration) below, then, on Linux, the
[service-user guide](service-user.md) for a dedicated account. Before you share it beyond your
own session, read [Same-user access](#same-user-access-in-the-default-mode-t142): any program that
runs as the same user can control the daemon.

## Running it yourself

Install it the way getting started installs the command (`cargo install reyind --version
0.1.0-alpha.3 --locked`), or use a build from a checkout. Write a small configuration file,
`reyind.toml`. This one turns on flows and batches and moves the print queue to another port; every
other key has a default:

    data_dir = "/path/to/reyin-data"

    [ipp]
    bind = ["127.0.0.1:18632"]

    [automation]
    enabled = true

    [batch]
    enabled = true

Then check it, start it, and ask it a question from another terminal:

    reyind --config reyind.toml --check-config
    reyind --config reyind.toml
    reyin --data-dir /path/to/reyin-data daemon status

    version   0.1.0-alpha.3
    mode      print-server
    data-dir  /path/to/reyin-data
    printers  1
    ipp       127.0.0.1:18632

`--check-config` prints the settings the daemon would use and starts nothing. The daemon runs in
the foreground and logs to the terminal; stop it by ending the process (a plain `kill`). Add `--sim`
to use a simulated printer instead of real ones while you try things. The first start makes the data
directory (mode 0700), a control socket (0600), a control token and the databases in it. On macOS the
token goes into your login keychain and the data directory only holds an empty `control.keychain`
file that points to it; elsewhere it is the 0600 file `control.token` (see
[Same-user access](#same-user-access-in-the-default-mode-t142)). If
`[log]` is in the file, give both `level` and `format`.

What to know before you leave it running:

* **The print queue has no password.** The IPP listener (`127.0.0.1:8631` by default) is
  loopback only, and a request from a web page is refused (see below), but any program on this
  computer can print through it. Keep it on loopback.
* **Turning on `[automation]`** starts a webhook listener on `127.0.0.1:8633` once you declare a
  `[[automation.connections]]` entry; without one it says `hooks=none`.
* **Back-ups.** Keep the data directory out of cloud back-ups and Time Machine: it holds orders
  for up to 24 hours (see Configuration).
* **Starting it for good.** On Linux, use the [service-user guide](service-user.md). On macOS the
  repository has an unused launchd file (see [Service files](#service-files)); nothing here installs
  it for you, and a daemon started by `launchd` cannot ask for the Bluetooth permission.

## Modes

    reyind                       print server (Manager + IPP server)
    reyind --hub                 print server + SQLite hub
    reyind --hub-only            SQLite hub only
    reyind --pdf-worker          per-document PDF child process

The print server binds loopback by default. PDF input is off by default: PDF jobs are
refused and IPP advertises raster formats only until `[pdf] input = true` (or
`REYIN_PDF_INPUT=1`); the daemon then prints the AR-1 summary at every start. The PDF worker is a per-document child
under the same UID: it provides crash isolation only, not a sandbox. Release builds contain no PDFium (a developer build can enable it with `--features pdfium`; `pdf.engine = "pdfium"` is refused otherwise); the opt-in PDFium worker is a risk that is still open and that nobody has accepted (listed as AR-1 in KNOWN-ISSUES.md).

## Configuration

Configuration is a TOML file with a data_dir, control socket path, TLS mode and hub
options. See bins/reyind/contrib/reyind.toml.example.
Key points:

- The data dir is tightened to 0700.
- The control socket is a local Unix socket (0600) with constant-time token auth.
- `[control] token_store` says where the default mode keeps the token: `"keychain"` (macOS only, and
  the default there) or `"file"` (the default elsewhere, and on macOS for a configuration that asks
  for it). Only the configuration file sets it. The service mode always uses its file.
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

In plain words: a program that runs as you can take over the daemon. T142 is this risk's number in the project's risk list.

**The High remains in the default single-user desktop mode: any process running as the same user can drive the daemon and read the data directory.** The data directory is 0700 and the control socket is 0600, but both belong to the user who runs `reyind`, so malware running as that user can read what the daemon keeps, such as held webhook orders and secret files the user can read, and can reach the control API (including `flow.approve_import` and `batch` methods, subject to the confirmation rules) once it has the token. Outside macOS the token is the 0600 file `control.token` in the data directory, which such a program reads. The connection secrets still come from the environment or a user-only file.

**What is reduced on macOS.** `reyind` keeps the control token in your login keychain (`token_store = "keychain"`, the default on macOS) and writes no token file: the data directory holds only the empty `control.keychain` marker. A program that reads your files, such as a backup or a file-stealing tool, no longer finds the token there, and a program other than `reyind` that asks the keychain for it gets the system's prompt first. At each start `reyind` deletes the item and adds a new one, so it is always the item's creator and the item never keeps an access list that another program set. The `reyin` command and the editor read it from the keychain, so macOS asks you to allow them after every start of the daemon; allow only Reyin's own programs.

**What stays open on macOS.** A program you allowed, or one that can make you click "Allow", reads the token, and with it can also stand in for the daemon. A program running as you can stand in for the daemon without the token too: it can take the socket path before `reyind` starts (or after it stops) and receive the token from the editor or the command, because the token is sent as it is and the client only checks that the other end runs as you. The programs are not signed with a Developer ID yet, so the keychain cannot tell an updated `reyind` from another program of the same name, and nothing stops another program from being loaded into them. Everything else in the data directory (secrets, `automation.db`, held orders, `hub-admin.token`) stays readable by your programs. The keychain must be usable when the daemon starts: a locked keychain waits for your password, and a start with no screen (over SSH, or before you log in) can fail; use `token_store = "file"` there.

**Moving to the keychain.** Nothing to do: the first start of this version on macOS stores the token in the keychain and deletes the old `control.token` file. An older `reyin` command or editor then finds no token file and stops with "is reyind running"; update it. To stay with the file (for a test machine, for example), set `token_store = "file"` in `[control]`; the next start removes the marker and writes the file again. The keychain item (service `com.reyin.reyind.control-token`, account: the data directory's full path) stays when the daemon stops and is replaced at the next start; the token of a stopped daemon opens nothing.

On Linux, the packaged service runs `reyind` under its own account (next section), which narrows this for servers. This risk (T142) stays open and rated High, is listed in KNOWN-ISSUES.md at the repository root, and nobody has accepted it (decision MD-21 records that); what the keychain store and the service mode leave open needs a new rating by the maintainer.

## Service-user mode on Linux

The packaged Linux service (the unit and the policy that `reyin-service install` puts in place) runs in this mode by default; `reyind` started by hand keeps the default mode above (decision MD-63; the account must exist first, so the binary cannot default to it). It has been checked in a container lab, not yet on a full real host; the install script and its guide are in [service-user](service-user.md).

On Linux the service-user mode narrows the default-mode High. `reyind` runs as a system account named `reyin`; the data directory (`/var/lib/reyin`) is 0700 for that account, so another user id, including the person's own programs, cannot read the database, the secrets or the held orders. The person still drives the daemon through a control directory (`/run/reyin`, 0750, group `reyin-control`) that holds a 0660 socket and a 0640 token. Two independent gates decide who connects: the kernel's group check on the socket, and the daemon's check of the connecting user id against an explicit `allowed_users` list.

<a href="../diagrams/automation/svg/automation-service-user.svg"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../diagrams/automation/svg/automation-service-user-dark.svg">
  <img src="../diagrams/automation/svg/automation-service-user.svg" alt="Who can reach what in service-user mode: the person reaches the control directory through the group, other accounts are refused, input files go through the inbox, and the data directory is open to the service account only">
</picture></a>

The IPP print server is outside both gates: it has no credential, so in this mode any local account could print, cancel and read jobs through it and feed documents to the decoders that run as the service account. The shipped policy file therefore sets `[ipp] enabled = false`; if you turn it on, `reyind` logs a warning that names this exposure at every start. Details in [service-user](service-user.md#what-it-installs).

What stays open, in plain words: **a program running as a person on the allowed list can read the group-readable token and drive the control API.** The confirmation rules are only a weak bound on that, because `confirm` is an assertion that a token holder can send (rule CA-24 of the control interface: a confirmation is only a statement the caller makes); the kill switch and the daily caps also limit it. The mode protects what the daemon keeps and its own secrets, not the person's session (a High residual that is not accepted). Approval outside the person's session would close it and is not built yet.

How a person uses it:

- Service mode is chosen explicitly: set `REYIN_CONTROL_DIR=/run/reyin` or pass `--control-dir`. There is no automatic detection and no fallback to the default mode, in either direction. The client checks the owner, mode and group of the control directory, socket and token before it sends the token.
- The client reads the account and group from `/etc/passwd` and `/etc/group` and requires both files, and `/etc` itself, to be owned by root and not writable by group or others. A process of the same user can unset `REYIN_CONTROL_DIR` in the shell profile and so fall back to the default mode; no service token is sent then, but the command's data goes to whatever answers there. The mode is never detected, so this stays a known same-user limit.
- The commands that talk to the daemon are `reyin daemon`, `reyin automation`, `reyin flow` and `reyin hooks`, and the editor. `reyin batch` runs in the CLI process and does not use the service account. `reyin inbox put` uses the explicit mode only to check the account and group, and sends no request to the daemon.
- The daemon cannot read files in a home directory, so files for it go through the inbox (`/var/lib/reyin-inbox`): use `reyin inbox put FILE`, or `cp` followed by `chmod 660` (a plain `cp` under a restrictive umask leaves a file the daemon cannot read). The inbox is writable by the group, so it is never a place for secrets, and its files are order data that every group member can read. Nothing removes them: delete them after the run. Group members can delete each other's files, which is fine for one person.
- `reyin inbox put FILE` is Linux only and needs the service mode (`--control-dir` or `REYIN_CONTROL_DIR`, as above; it is never detected and never defaults). It copies one regular file of at most 64 MiB into the inbox whole, as mode 0660, under a random name (the extension is kept when it is 1 to 8 lowercase letters or digits), and prints the new path (`--json`: `path`, `name`, `bytes`, `mode`). It never replaces an entry and never deletes one. It first checks that the inbox is a directory (a link in the last part of its path is refused) of the service account, of the control group, with exactly mode 2770, and refuses (exit 5, naming the check) when it is not. Do not change the source file while it is being copied: that is unsupported, and the command only makes a best effort to notice it. The file is written to an unnamed temporary file inside the inbox and given its name only when it is complete, so no other member ever sees a partial file or a temporary name. If the file system or kernel cannot make such a file, or the link is refused (for example because `/proc` is not mounted), the command refuses with the check name `inbox_tmpfile` or `inbox_publish` and does not try a slower route: use `cp` followed by `chmod 660`. It needs no administrator rights. If a member of the group changes the new entry in the instant after it is published, the command reports an error that names the entry and leaves it in place for you to check. The inbox path is fixed; an install that moved the daemon's `input_dirs` elsewhere will see the daemon refuse the file, which is a safe failure. The daemon's control socket must exist for the checks to pass, so start the daemon first.
- The data directory of an earlier default-mode run is exactly the risk described under "Same-user access" above (T142). Moving it to the service account gains nothing until the old copy is deleted and its secrets are rotated. Install with `--no-start` and migrate before the unit first starts, because a started service fills its data directory and the migration never merges (the order and the recovery are in [service-user](service-user.md#migrate-an-earlier-data-directory)).
- Linux only. macOS (Bluetooth and USB printing need the user session) and Windows keep the default mode and its open High. Shared machines, per-person tokens or roles, approval by a second person and audit reporting are team features and are not built.

The configuration file is policy: it is owned by root (recommended `root:reyin`, mode 0640) with no group or other write bit, in a directory chain owned by root, and the daemon refuses to start in service mode otherwise, so neither the person nor a compromised daemon can edit `allowed_users`, `group` or `input_dirs`.

The hardening the unit carries (a system-call filter is not part of it yet): `NoNewPrivileges=yes`, `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateTmp=yes`, `UMask=0077`, `StateDirectoryMode=0700`, `ConfigurationDirectory=reyin`, `ProtectKernelTunables=yes`, `ProtectKernelModules=yes`, `ProtectControlGroups=yes`, `ProtectClock=yes`, `ProtectProc=invisible`, `RestrictSUIDSGID=yes`, `RestrictNamespaces=yes`, `LockPersonality=yes`, `SystemCallArchitectures=native`, `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK AF_BLUETOOTH`, an empty `CapabilityBoundingSet=` (`CAP_NET_BIND_SERVICE` only when a bound port is below 1024), `LimitCORE=0`, `ReadWritePaths=/var/lib/reyin /run/reyin`, and `ReadOnlyPaths=/var/lib/reyin-inbox` (the daemon only reads the inbox). It needs systemd 247 or newer and a group `lp` on the host. USB access needs device access: `PrivateDevices=no` for now, and a `DevicePolicy=closed` allow list for USB printers is still to be tried on hardware, together with Bluetooth.

The configuration keys are listed in `bins/reyind/contrib/reyind.toml.example` (rule CA-30 of the control interface covers them).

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

On macOS, a program that uses Bluetooth without the system's Bluetooth permission is ended by
the system (signal 6). A plain executable has no `Info.plist`, so a daemon started from an app
without that permission (an agent, or `launchd` as the `_reyin` user) would die at start.
`reyind` therefore checks Bluetooth once at start in a short child process (the same executable
with a hidden argument, up to 30 seconds). If Bluetooth is off, not allowed or does not answer,
it logs one warning (`Bluetooth skipped; continuing with the other transports`) and runs with
USB and network printers only. Started from Terminal with Bluetooth allowed, it keeps Bluetooth.
Under `launchd` nobody can answer the permission question, so the daemon may wait up to 30 seconds at start and then logs `Bluetooth skipped`; it does not retry until it is restarted.

## Connector subcommands

reyind connect enrol|run|status are implemented; the connector crate has fake-relay tests. Live relay/TLS, the full operation set and test vectors and fuzzing are not implemented yet.

## Verifying

    cargo test -p reyind --test daemon

runs 31 tests covering IPP serving, authenticated control, hub mode, admin socket,
cleanup and service-file checks.

See services.md for the library-side IPP/sync/connector surfaces, and
KNOWN-ISSUES.md at the repository root for open security limits.
