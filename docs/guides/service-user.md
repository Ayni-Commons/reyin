# Service-user mode on Linux: install, join, leave, migrate, uninstall

## In short

Normally `reyind` runs as **you**, and any program you run can read what it keeps and give it
orders ([daemon guide](daemon.md#same-user-access-in-the-default-mode-t142)). On a Linux machine
that stays on (a small server, a shop computer), you can instead run it under its **own account**,
`reyin`, so that other accounts, and your own everyday programs, cannot read its data. You still
control it from your login, through a group.

Pick it when: the machine is Linux with systemd, `reyind` stays on, and it holds flows or a print
queue you care about. It is Linux only: there is no such mode on macOS or Windows. It narrows the risk, it does not close it: a program running as you can still
drive the daemon.

The whole path, each step explained below. Always look first, then apply:

    sh packaging/linux/reyin-service install --user alice --binary /path/to/reyind          # look
    sh packaging/linux/reyin-service --apply install --no-start --user alice --binary /path/to/reyind
    # as root, edit /etc/reyin/reyind.toml: for flows turn on [automation] and [batch]
    # (the same keys the daemon guide tests; not run in service mode here)
    systemctl enable --now reyind.service
    export REYIN_CONTROL_DIR=/run/reyin
    reyin daemon status

If you already ran `reyind` as yourself, migrate its data **before** the first start (below).


This guide is for the person who administers a Linux machine that runs `reyind` as its own system account. It covers the packaging that comes with the mode: one script, `packaging/linux/reyin-service`, and the files it installs. What the mode protects, and what it does not, is explained in [daemon](daemon.md) ("Service-user mode on Linux"); the protections are a dedicated service account, a data directory only that account can read, and a control directory reached through a group and an explicit list of allowed users (CA-25, CA-26, CA-30 to CA-33).

**What stays open.** The High remains in the default single-user desktop mode: any process running as the same user can read the data directory and drive the daemon. On Linux the service-user mode narrows this, and it is the mode of the packaged service: the unit runs as `reyin` and `install` writes the service policy, so installing the service needs no extra choice (a `reyind` you start yourself stays in the default mode). In this mode the daemon runs under its own account, so other accounts and the person's programs cannot read its data directory. It does not remove it from the person's own session: a program running as a person on the allowed list can read the group-readable token and drive the control API (a residual that is documented, not tested and not accepted). The mode protects what the daemon keeps and its own secrets, not the person's session.

Linux only, with systemd. No package is built and nothing is signed: files are copied from a source checkout or from a release tarball with the same layout, and the daemon binary is one you name.

## Before you start

- **systemd 247 or newer.** The unit uses `ProtectProc=` (247) and `ProtectClock=` (245). An older systemd does not know a key, skips it and starts the daemon with less protection, so the script refuses to install on an older version.
- **A group named `lp`.** The unit and the udev rule give the daemon this group for USB printers. The distribution creates `lp`; this package does not, and the script refuses a host that has none. A group named `bluetooth` is optional: when it exists the script adds a drop-in that gives the daemon that group (Bluetooth printing itself is not verified, see the end of this guide).
- **Tools.** `install`, `systemd-sysusers`, `systemd-tmpfiles`, `udevadm`, `gpasswd` and `getent`; `migrate` also needs `setpriv` (util-linux), GNU `tar` and GNU `mv`.
- **A root-owned, verified installation source.** The script copies the daemon binary, the `reyin` command, the unit, the sysusers and tmpfiles files, the udev rule and the policy template **as root**, and the daemon later runs from `/usr/local/bin/reyind`. If a person can change the source, they can change what runs. So first get the release tarball or checkout, check it the way you check anything you install (the hash or signature the release publishes, or the commit you reviewed), and put it where only root can write: copy or extract it as root into a directory such as `/root/reyin-release` or `/opt/reyin-release`, owned by root, with no group or other write bit on it, on the files, or on any directory above them. On the real system `--apply` refuses a source file, or a directory above it, that root does not own or that group or others can write; a dry run prints the same finding as a warning. The check cannot tell you that the files are the ones you meant to install: that is your verification step.

## What it installs

| Item | Where | Owner and mode |
| --- | --- | --- |
| Daemon binary (and, with `--cli`, the `reyin` command) | `/usr/local/bin/reyind` | root, 0755 |
| Unit | `/etc/systemd/system/reyind.service` | root, 0644 |
| Account and groups | `/etc/sysusers.d/reyin.conf` | root, 0644 |
| Directories | `/etc/tmpfiles.d/reyin.conf` | root, 0644 |
| USB printer access (group `lp`) | `/etc/udev/rules.d/70-reyin.rules` | root, 0644 |
| Policy file | `/etc/reyin/reyind.toml` | `root:reyin`, 0640 |
| Bluetooth group (only if the host has a group `bluetooth`) | `/etc/systemd/system/reyind.service.d/bluetooth-group.conf` | root, 0644 |

The account `reyin` has no login shell and no home directory. The groups are `reyin` (its own) and `reyin-control` (the control group). `systemd-tmpfiles` makes the three directories the daemon and the client check, with exactly these modes:

| Directory | Owner | Mode | Holds |
| --- | --- | --- | --- |
| `/run/reyin` | `reyin:reyin-control` | 0750 | the socket (0660) and the token (0640), both made by the daemon |
| `/var/lib/reyin` | `reyin:reyin` | 0700 | the data: database, secrets, held orders |
| `/var/lib/reyin/tls` | `reyin:reyin` | 0700 | the IPPS certificate and key (the daemon also makes it when missing) |
| `/var/lib/reyin-inbox` | `reyin:reyin-control` | 2770 | files the person hands to the daemon; never a place for secrets |

The policy file is read only by the daemon, which refuses to start unless root owns it and its directory chain and nobody but root can write it. It sets `mode = "service"`, the control group, the one inbox as `input_dirs`, and `allowed_users`, and it turns the IPP print server off (`[ipp] enabled = false`). Edit it only as root. The line `allowed_users = [...]` must stay on one line; `join` and `leave` rewrite it and refuse any other shape.

**IPP is off in this mode, and why.** The IPP listener (`127.0.0.1:8631`) has no credential and is outside both gates above: the control group and `allowed_users` protect the control socket only. With IPP on, any process of any account on this host could print on every printer, cancel and hold jobs, read job names, and send PDF and image files to the decoders that run as the service account `reyin`, so a decoder flaw would give that account's reach to whoever sent the file. Turn it on (`[ipp] enabled = true`, as root) only on a host where every local account is trusted; the daemon then logs a warning naming this exposure each time it starts. Web pages are kept out either way: the listener refuses any request with an `Origin` header or a `Host` that is not its own name.

**Installed before this change?** Your `/etc/reyin/reyind.toml` still has `[ipp] enabled = true`: updating does not rewrite the policy file, so you only get the start warning. To turn IPP off, edit the file as root, set `enabled = false` under `[ipp]` (leave the file's owner and mode as they are), and restart the daemon with `systemctl restart reyind`. `journalctl -u reyind` then shows no IPP warning and no "IPP server started" line.

## Look first: the dry run

Every command is a dry run until you add `--apply`. It prints each command it would run and changes nothing:

    sh packaging/linux/reyin-service install --user alice --binary /path/to/reyind

`--binary` is required: the script builds and downloads nothing. Add `--cli /path/to/reyin` to install the command line too, and `--source DIR` when the script is not inside a checkout (DIR holds the same `packaging/` and `bins/reyind/contrib/` layout).

To see the files without touching the machine, stage them in a directory. With `--root DIR` every path is placed under DIR, and the commands that only make sense on a live host (`systemd-sysusers`, `systemd-tmpfiles`, `udevadm`, `systemctl`, `gpasswd`, `chown`, dropping to another account, account and group removal) are skipped and named in the output:

    sh packaging/linux/reyin-service --root /tmp/stage --apply install --user alice --binary /path/to/reyind

`--root /` is the real system. Any other `DIR` must be an existing directory written as its own canonical path: an empty value, a relative path, a trailing slash, `//`, a `.` or `..` component, or a path with a symbolic-link component is refused, and so is a staged tree in which a directory the script would write through is a link. A staged run exercises the same steps with your own privileges (it does not change identity), so it shows the lifecycle, not the privilege separation.

## Install

Run it as root on the machine (the script never calls `sudo` itself; `--apply` on the real system refuses without root):

    sh packaging/linux/reyin-service --apply install --user alice --binary /path/to/reyind --cli /path/to/reyin

`--user` is an existing account that is not root and not `reyin`. The script copies the files, runs `systemd-sysusers` and `systemd-tmpfiles --create`, reloads the udev rules, adds the person to the group `reyin-control` and to `allowed_users`, enables the unit and restarts it. An existing policy file is kept: only `allowed_users` is edited. The script never touches `/var/lib/reyin`: an existing data directory is left exactly as it is. Then it tells you to **log out and in (or run `newgrp reyin-control`)** so the group applies to the session.

**Starting the unit fills the data directory.** The daemon creates its database and secrets in `/var/lib/reyin` the first time it runs, and `migrate` never merges into a populated directory. So if you will bring an earlier data directory over, install with `--no-start`:

    sh packaging/linux/reyin-service --apply install --no-start --user alice --binary /path/to/reyind --cli /path/to/reyin

With `--no-start` the script does everything above except `systemctl enable` and `systemctl restart`: the unit is neither enabled nor started (and it warns if it finds the unit already running). `join --no-start` does the same for a join. Then follow [Migrate an earlier data directory](#migrate-an-earlier-data-directory). If you have nothing to bring over, install without the flag.

The unit is hardened (`NoNewPrivileges`, no capabilities, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`, `UMask=0077`, kernel and clock protection, a restricted address-family list; the file lists them all). Of the three directories above, the daemon may write only `/var/lib/reyin` and `/run/reyin` (`ReadWritePaths`); the inbox is `ReadOnlyPaths`, because the daemon only reads what the people put there. Two things are deliberate:

- **No capability by default.** The default binds are loopback high ports. To bind below 1024, add a drop-in with `AmbientCapabilities=CAP_NET_BIND_SERVICE` and `CapabilityBoundingSet=CAP_NET_BIND_SERVICE`.
- **`PrivateDevices=no`.** USB printers need the device nodes. The unit sets no `DevicePolicy` allow list.

To record how exposed the unit is, run `systemd-analyze verify /etc/systemd/system/reyind.service` and `systemd-analyze security reyind.service`, and note the number. It is a receipt, not a gate. The unit sets no system-call filter.

## Use it

The mode is explicit. Set it for the shell or pass the flag; it is never detected and never falls back:

    export REYIN_CONTROL_DIR=/run/reyin
    reyin daemon status
    reyin inbox put orders.csv

The daemon cannot read your home directory (`ProtectHome=yes`, and it is another user), so give it files through the inbox: `reyin inbox put FILE` copies one file in whole, mode 0660, under a random name, and prints the path. Details and limits are in [daemon](daemon.md). Nothing removes inbox files: delete them after the run.

## Join and leave

    sh packaging/linux/reyin-service --apply join  --user bob
    sh packaging/linux/reyin-service --apply leave --user bob

Each makes the same two edits, the group and the list, and restarts the unit (`join` also enables it, so it comes back after the last person had left). The token is new at each start, and the daemon checks the connecting user id against the list, so a person who left is refused after the restart even in a session that still holds the old group. `leave` removes the person from the list first, then from the group. When the last person leaves, the list would be empty and the daemon refuses an empty list, so the script **disables and stops** the unit (`systemctl disable --now`) instead of restarting it; the next `join` enables and starts it again.

**Group membership and sessions.** `gpasswd` writes the membership into `/etc/group`, so it survives a reboot and a package update, and `systemd-sysusers` only ever adds `reyin` itself to the group, never removes people. A session that is already open keeps the groups it had at login: after a `join` the person must log out and in (or run `newgrp reyin-control`); after a `leave` an old session still holds the group, and the kernel still lets it into `/run/reyin`, but the daemon refuses its user id because it is no longer in the list. If your accounts come from a directory service, or `/etc` is rebuilt from an image, `gpasswd` changes may not persist: manage the group in that system, and keep `allowed_users` in step by hand with `join` and `leave`.

`--no-start` is also accepted by `join` and means: edit the group and the list, but do not enable or restart the unit. Do not use `join` or `leave` between an `install --no-start` and the migration unless you add `--no-start`: a plain `join` enables and starts the unit, which fills the data directory.

## Migrate an earlier data directory

The old directory is the data directory of a default-mode run. The order matters, because starting the service fills `/var/lib/reyin`:

1. Quit the old desktop-mode daemon yourself (as its user). The script does not stop other users' processes.
2. Install with `--no-start` (see Install), or stop the unit if it is running: `systemctl stop reyind.service`.
3. Dry run, then apply. Run both as root:

        sh packaging/linux/reyin-service migrate --from /path/to/old/data/dir
        sh packaging/linux/reyin-service --apply migrate --from /path/to/old/data/dir

4. Start the unit: `systemctl enable --now reyind.service`. Migrate never starts it.
5. Delete the old directory and rotate its secrets (below).

**What the script does, and why it is split in two.** The old directory belongs to an ordinary user, so anything in it is that user's to shape. The script therefore never reads it as root and never writes it into the service directory with root's authority:

- the identity that reads is the owner of the old directory. On the real system it is looked up (it must be an existing account that is not root and not `reyin`), and every read runs through `setpriv` with that user id and group id, no supplementary groups, no new privileges, and a minimal environment and `PATH`. Before reading, the script checks that the command really runs with that user id and no other group, and refuses otherwise. A directory owned by root is refused;
- the old directory is scanned through that identity: it must hold only plain files and directories, owned by that user, with no link, no special file, no hard link and no name with a newline;
- what is read goes through a pipe into `tar --extract` run by the **service account** `reyin`, into a fresh private staging directory next to `/var/lib/reyin` that only that account can enter. Ownership, ACLs, extended attributes and permissions of the old tree are not carried over;
- root then inspects the staging directory by metadata only (it opens no file and follows no link) and publishes nothing unless the tree is plain files and directories, all owned by `reyin`, without hard links, with the file and directory counts of the scan (minus the old token). `reyin` removes the old `control.token` (the service writes its own) and closes the modes (no group, other or special bits);
- only then is the staging directory renamed over the empty `/var/lib/reyin` (same file system; if `/var/lib/reyin` is a mount point or on another file system the script stops before copying). Root never changes the ownership of copied data.

**If anything fails**, the old directory and `/var/lib/reyin` are exactly as they were: the script only reads the old directory and renames at the very end. It removes only the private staging directory that this run created (emptied by `reyin`), and it says so if it cannot. A staged `--root` run does the same steps with the runner's own privileges.

It refuses when:

- the desktop-mode daemon looks to be running (its socket still exists). Quit it yourself, and remove the socket only if it is stale after a crash;
- the old directory is owned by root, holds a link, a special file, a hard link or a name with a newline, or holds an entry its owner does not own (nothing is copied);
- the service unit is running;
- `/var/lib/reyin` is not empty (it never merges), or the old directory is the service directory or inside it.

**Recover from an install that already started the unit.** If you ran a plain `install` and the daemon has started, `/var/lib/reyin` holds the data of a fresh daemon (its own new keys and database, nothing of yours) and `migrate` refuses, by design. Nothing is lost: stop the unit, set that fresh data aside, let `systemd-tmpfiles` make an empty directory again, and migrate:

    systemctl disable --now reyind.service
    mv /var/lib/reyin /var/lib/reyin.fresh
    systemd-tmpfiles --create /etc/tmpfiles.d/reyin.conf
    sh packaging/linux/reyin-service --apply migrate --from /path/to/old/data/dir
    systemctl enable --now reyind.service

Delete `/var/lib/reyin.fresh` yourself once you have confirmed that the migrated service works and that you do not need what the fresh daemon created (it is a stray copy of the service's own state, readable only by `reyin`). If the migration fails, `/var/lib/reyin` is still the empty directory `systemd-tmpfiles` made: remove it with `rmdir /var/lib/reyin` (it refuses if it is not empty) and put the original back with `mv /var/lib/reyin.fresh /var/lib/reyin`.

**The old copy is exactly what T142 describes: any program running as its owner can read it. Until you delete it and rotate the secrets it held (webhook signing secrets, hub keys, tokens), nothing is gained by the move.** The script never deletes it. Paths that the old configuration named outside the data directory are not moved.

## Uninstall

    sh packaging/linux/reyin-service --apply uninstall
    sh packaging/linux/reyin-service --apply uninstall --purge

Without `--purge` the script disables and stops the unit, and then removes the unit, the Bluetooth drop-in it wrote (only that file, and only if you have not edited it; the drop-in directory goes only if it is then empty, so your own drop-ins stay), the sysusers and tmpfiles files, the udev rule and `/run/reyin`. It keeps `/var/lib/reyin`, the inbox, the policy file and the account, and it leaves the installed binaries in place. The stop must succeed: if `systemctl` fails or the unit is still active afterwards, the script stops with nothing removed. With `--purge` it first asks you to type the account name (`reyin`); anything else changes nothing. It then, after the stop, also removes the data, the inbox, the policy file, the account and both groups (each only if it exists; a failing `userdel` or `groupdel` is an error, not ignored). It refuses a data or inbox directory that is a link.

## When the daemon refuses to start

The daemon names the failed check and never prints a token. The common ones:

| Check | Meaning |
| --- | --- |
| `euid_zero` | the unit runs as root; the unit file was changed |
| `empty_list`, `unknown_user`, `uid_zero` | `allowed_users` is empty, names an account that does not exist, or names root |
| `unknown_group`, `gid_zero`, `not_in_control_group` | the control group is missing, is group 0, or the daemon account is not in it (see `SupplementaryGroups` in the unit and `m reyin reyin-control` in sysusers) |
| `config_owner`, `config_writable`, `config_dir_writable`, `config_dir_link` | the policy file or a directory above it is not root's, or others can write it |
| `data_dir_mode`, `data_dir_link` | `/var/lib/reyin` is not 0700 and the account's, or is a link: run `systemd-tmpfiles --create` |
| `control_dir` | `/run/reyin` is not 0750 with group `reyin-control`: run `systemd-tmpfiles --create` |
| `inbox`, `input_dirs` | the inbox is not 2770 with the control group, or more than one input directory is configured |
| `token_off` | `require_token = false` is refused in this mode |

On the client side, `reyin` refuses with `service mode refused (check ...)` and names the failed check (owner, mode, group, link, the account, or the server's user) before it sends the token.

## What is checked, and where

- **No root needed:** `sh packaging/linux/test-reyin-service.sh` (dry run, a staged `--root` install, `--no-start` with existing data, join, leave, migrate with a failed copy and a refused staged tree, and uninstall, and every refusal; it also runs `shellcheck` and `systemd-analyze verify` when they are installed; it needs GNU `tar`, `mv`, `cp` and `stat`, so run it on Linux). Its checks named `script::...` are the evidence names of the threat model. The staged runs prove the lifecycle with the runner's privileges; the identity drop (`setpriv`), the root-owned source check and the systemd and `lp` prerequisites only run on the real system and are covered by the manual steps below. `cargo test -p reyind --test service_mode` covers the daemon's refusals (including a policy owner that is not the service account, and the refusal of a data directory given by flag), the shipped `tmpfiles.d`, `sysusers.d` and policy template against the daemon's own checks, and a daemon-and-client run in the packaged layout. Run as root, the Rust tests re-run themselves as an unprivileged user through `setpriv`.
- **On a real machine, as root, by the maintainer:** `scripts/service-mode-lab-checks.sh` (uid separation, the group and peer checks, the leave check, the layout and capability checks, and a list of manual steps). Nothing runs it automatically. It fails, rather than skips, when the account setup is wrong, when `setpriv` does not run as the intended user id, when an ordinary file cannot be read, when the daemon does not answer the listed person (the positive control, before and after each denial), or when the leave or the rejoin fails; a refusal is only counted after those hold. Skipped items (an optional account was not given) did not run and are not evidence. The leave check also removes only the one inbox file it created. USB printing, Bluetooth printing (BlueZ over the system bus needs a bus policy for the account) and reboot persistence are **hardware-pending** and are not claimed; the migration and install on a real host are listed as manual steps for the same reason.

**What was run for this guide (a Mac, no systemd, no root).** The dry run on a Mac stops at the first
missing tool (`systemctl is not installed on this host`), as it should. A staged install under a
scratch folder (`--root DIR --apply install`, then `leave`, then `uninstall`) ran and wrote the six
files listed above under that folder; `leave` emptied `allowed_users`, and `uninstall` kept the data
directories and the binaries and said so. **Not run here:** everything that needs a Linux host and
root (the account, groups, `systemd-sysusers`, `systemd-tmpfiles`, the unit starting, the group and
peer checks, `migrate`, `reyin inbox put`). Those are the maintainer's lab checks above, and the
guide says "container lab, not yet a full real host" for that reason.

