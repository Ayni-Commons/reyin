#!/bin/sh
# Tests of reyin-service that need no root, no systemd and no network: the dry run changes
# nothing, a staged --root install/join/leave/migrate/uninstall produces the expected tree, and
# every refusal refuses. Optional extras run when the tool is present: shellcheck, and
# `systemd-analyze verify` on the unit. (T142-S7 "script" checks.)
#
# The check names that start with `script::` are the evidence names used by the threat model.
# Needs GNU tar, mv, cp and stat: run it on Linux.
#
# Usage: sh packaging/linux/test-reyin-service.sh
set -eu
LC_ALL=C
export LC_ALL

HERE=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
SCRIPT="$HERE/reyin-service"
SRC=$(CDPATH='' cd -- "$HERE/../.." && pwd)
WORK=$(mktemp -d "${TMPDIR:-/tmp}/reyin-service-test.XXXXXX")
# The staged root must be its own canonical path (the script refuses anything else).
WORK=$(CDPATH='' cd -- "$WORK" && pwd -P)
trap 'rm -rf "$WORK"' EXIT
FAILS=0
OUT="$WORK/out"

pass() { printf 'ok   %s\n' "$1"; }
fail() {
    printf 'FAIL %s\n' "$1"
    FAILS=$((FAILS + 1))
}

# run EXPECTED_STATUS ARGS...: run the script, keep stdout+stderr in $OUT.
run() {
    want=$1
    shift
    set +e
    sh "$SCRIPT" "$@" </dev/null >"$OUT" 2>&1
    got=$?
    set -e
    [ "$got" -eq "$want" ] || {
        printf '  expected status %s, got %s; output:\n' "$want" "$got"
        sed 's/^/    /' "$OUT"
        return 1
    }
}

# run_with_path DIR EXPECTED_STATUS ARGS...: like run, with DIR first in PATH (a stand-in for
# one tool, to make a step fail on purpose).
run_with_path() {
    dir=$1
    shift
    saved_path=$PATH
    PATH="$dir:$saved_path"
    status=0
    run "$@" || status=1
    PATH=$saved_path
    return "$status"
}

has() { grep -F -q -- "$1" "$OUT"; }
lacks() { ! grep -F -q -- "$1" "$OUT"; }

# mode_of PATH: octal permission bits.
mode_of() {
    stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1"
}

check() {
    name=$1
    shift
    if "$@"; then pass "$name"; else fail "$name"; fi
}

new_root() {
    ROOT="$WORK/root-$1"
    rm -rf "$ROOT"
    mkdir -p "$ROOT/etc" "$ROOT/var/lib/reyin"
    printf 'alice:x:1000:1000::/h:/bin/sh\nbob:x:1001:1001::/h:/bin/sh\n' >"$ROOT/etc/passwd"
    printf 'lp:x:7:\n' >"$ROOT/etc/group"
}

# no_staging ROOT: no private staging directory of migrate is left behind.
no_staging() {
    [ -z "$(find "$1/var/lib" -maxdepth 1 -name '.reyin-migrate.*')" ]
}

BIN="$WORK/reyind"
printf '#!/bin/sh\nexit 0\n' >"$BIN"
chmod 755 "$BIN"

# ---- dry run ---------------------------------------------------------------------------

t_dry_run_changes_nothing() {
    new_root dry
    before=$(find "$ROOT" | sort)
    run 0 --root "$ROOT" install --user alice --binary "$BIN" || return 1
    after=$(find "$ROOT" | sort)
    [ "$before" = "$after" ] || return 1
    has "dry run, nothing is changed" && has "would run: install -m 0755 $BIN $ROOT/usr/local/bin/reyind" &&
        has "would run: install -m 0640" && has "would set in $ROOT/etc/reyin/reyind.toml: allowed_users = [\"alice\"]" &&
        has "newgrp reyin-control" && has "skip (staged root): systemctl restart reyind.service" &&
        has "skip (staged root): systemd-sysusers" && has "dry run: nothing was changed"
}
check "dry run prints the plan and changes nothing" t_dry_run_changes_nothing

t_dry_run_is_default() {
    new_root default
    run 0 --root "$ROOT" install --user alice --binary "$BIN" || return 1
    [ ! -e "$ROOT/usr" ] && [ ! -e "$ROOT/etc/reyin" ]
}
check "the dry run is the default without --apply" t_dry_run_is_default

t_flags_exclude() {
    new_root flags
    run 2 --root "$ROOT" --apply --dry-run install --user alice --binary "$BIN"
}
check "--apply with --dry-run is a usage error" t_flags_exclude

t_real_apply_needs_root() {
    [ "$(id -u)" -ne 0 ] || return 0
    run 1 --apply install --user alice --binary "$BIN" && has "needs root"
}
check "apply on the real system refuses a non-root caller" t_real_apply_needs_root

# ---- the staged root itself ------------------------------------------------------------

t_root_ambiguous() {
    new_root amb
    # An empty value must never mean the real system.
    run 2 --root "" install --user alice --binary "$BIN" && has "non-empty" || return 1
    run 2 --root relative/dir install --user alice --binary "$BIN" || return 1
    run 2 --root "$ROOT/" install --user alice --binary "$BIN" || return 1
    run 2 --root "$ROOT/../root-amb" install --user alice --binary "$BIN" || return 1
    run 2 --root "$ROOT/./" install --user alice --binary "$BIN" || return 1
    run 2 --root "$WORK//root-amb" install --user alice --binary "$BIN" || return 1
    run 1 --root "$WORK/does-not-exist" install --user alice --binary "$BIN" || return 1
    # The root itself reached through a link is not its own canonical path.
    ln -s "$ROOT" "$WORK/root-amb-link"
    run 1 --root "$WORK/root-amb-link" install --user alice --binary "$BIN" && has "canonical" || return 1
    [ ! -e "$ROOT/usr" ]
}
check "an empty, ambiguous, missing or linked --root is refused" t_root_ambiguous

t_root_symlinked_component() {
    new_root lnk
    outside="$WORK/outside-usr"
    rm -rf "$outside"
    mkdir -p "$outside"
    ln -s "$outside" "$ROOT/usr"
    run 1 --root "$ROOT" --apply install --user alice --binary "$BIN" && has "symbolic link inside the staged root" || return 1
    run 1 --root "$ROOT" install --user alice --binary "$BIN" && has "symbolic link inside the staged root" || return 1
    [ -z "$(ls -A "$outside")" ] || return 1
    # A linked directory under etc is refused for the same reason, for every command.
    new_root lnk2
    outside_etc="$WORK/outside-etc"
    rm -rf "$outside_etc"
    mkdir -p "$outside_etc"
    mv "$ROOT/etc/passwd" "$ROOT/etc/group" "$outside_etc/"
    rmdir "$ROOT/etc"
    ln -s "$outside_etc" "$ROOT/etc"
    run 1 --root "$ROOT" --apply uninstall && has "symbolic link inside the staged root" || return 1
    [ -e "$outside_etc/passwd" ] && [ -e "$outside_etc/group" ]
}
check "a symbolic link below the staged root fails closed and writes nothing outside" t_root_symlinked_component

t_lp_missing() {
    new_root nolp
    printf 'audio:x:29:\n' >"$ROOT/etc/group"
    run 1 --root "$ROOT" install --user alice --binary "$BIN" && has "no group lp"
}
check "install refuses a host without the group lp" t_lp_missing

# ---- staged install, join, leave -------------------------------------------------------

new_root stage
t_staged_install() {
    run 0 --root "$ROOT" --apply install --user alice --binary "$BIN" || return 1
    [ -x "$ROOT/usr/local/bin/reyind" ] &&
        [ "$(mode_of "$ROOT/usr/local/bin/reyind")" = 755 ] &&
        [ "$(mode_of "$ROOT/etc/reyin/reyind.toml")" = 640 ] &&
        [ "$(mode_of "$ROOT/etc/systemd/system/reyind.service")" = 644 ] &&
        [ "$(mode_of "$ROOT/etc/sysusers.d/reyin.conf")" = 644 ] &&
        [ "$(mode_of "$ROOT/etc/tmpfiles.d/reyin.conf")" = 644 ] &&
        [ "$(mode_of "$ROOT/etc/udev/rules.d/70-reyin.rules")" = 644 ] &&
        grep -qx 'allowed_users = \["alice"\]' "$ROOT/etc/reyin/reyind.toml" &&
        grep -qx 'mode = "service"' "$ROOT/etc/reyin/reyind.toml" &&
        cmp -s "$SRC/bins/reyind/contrib/systemd/reyind.service" "$ROOT/etc/systemd/system/reyind.service" &&
        [ ! -e "$ROOT/etc/systemd/system/reyind.service.d" ] &&
        has "skip (staged root): systemctl enable reyind.service" &&
        has "skip (staged root): systemctl restart reyind.service"
}
check "staged install writes the files with the expected modes and one user" t_staged_install

t_install_keeps_policy() {
    # A second install keeps the existing policy file and only adds the person.
    printf '# local edit\n' >>"$ROOT/etc/reyin/reyind.toml"
    run 0 --root "$ROOT" --apply install --user bob --binary "$BIN" || return 1
    has "kept the existing" &&
        grep -qx '# local edit' "$ROOT/etc/reyin/reyind.toml" &&
        grep -qx 'allowed_users = \["alice", "bob"\]' "$ROOT/etc/reyin/reyind.toml" &&
        [ "$(mode_of "$ROOT/etc/reyin/reyind.toml")" = 640 ]
}
check "a second install keeps the policy and adds the person" t_install_keeps_policy

t_join_idempotent() {
    run 0 --root "$ROOT" --apply join --user bob || return 1
    has "already in allowed_users" &&
        [ "$(grep -c '^allowed_users' "$ROOT/etc/reyin/reyind.toml")" = 1 ]
}
check "join twice leaves one entry" t_join_idempotent

t_leave_one() {
    run 0 --root "$ROOT" --apply leave --user bob || return 1
    grep -qx 'allowed_users = \["alice"\]' "$ROOT/etc/reyin/reyind.toml" &&
        has "skip (staged root): systemctl restart reyind.service" &&
        lacks "systemctl disable" &&
        [ "$(mode_of "$ROOT/etc/reyin/reyind.toml")" = 640 ]
}
check "script::leave_removes_person_and_restarts" t_leave_one

t_leave_last_stops() {
    run 0 --root "$ROOT" --apply leave --user alice || return 1
    grep -qx 'allowed_users = \[\]' "$ROOT/etc/reyin/reyind.toml" &&
        has "skip (staged root): systemctl disable --now reyind.service" &&
        lacks "systemctl restart"
}
check "script::leave_last_disables_and_stops_the_unit" t_leave_last_stops

t_join_after_last_enables() {
    run 0 --root "$ROOT" --apply join --user alice || return 1
    has "skip (staged root): systemctl enable reyind.service" &&
        has "skip (staged root): systemctl restart reyind.service" &&
        grep -qx 'allowed_users = \["alice"\]' "$ROOT/etc/reyin/reyind.toml"
}
check "script::join_after_the_last_leave_enables_the_unit_again" t_join_after_last_enables

t_leave_dry_run() {
    run 0 --root "$ROOT" join --user bob || return 1
    grep -qx 'allowed_users = \["alice"\]' "$ROOT/etc/reyin/reyind.toml" &&
        has "would set in $ROOT/etc/reyin/reyind.toml: allowed_users = [\"alice\", \"bob\"]"
}
check "join in a dry run does not edit the policy" t_leave_dry_run

t_bluetooth_dropin() {
    new_root bt
    printf 'bluetooth:x:105:\n' >>"$ROOT/etc/group"
    run 0 --root "$ROOT" --apply install --user alice --binary "$BIN" || return 1
    grep -qx 'SupplementaryGroups=bluetooth' "$ROOT/etc/systemd/system/reyind.service.d/bluetooth-group.conf"
}
check "the bluetooth drop-in exists only when the group does" t_bluetooth_dropin

# ---- --no-start and an existing data directory ----------------------------------------

t_no_start() {
    new_root nostart
    printf 'precious\n' >"$ROOT/var/lib/reyin/automation.db"
    chmod 600 "$ROOT/var/lib/reyin/automation.db"
    before=$(find "$ROOT/var/lib" | sort)
    run 0 --root "$ROOT" --apply install --no-start --user alice --binary "$BIN" || return 1
    has "--no-start: the unit is neither enabled nor started" &&
        lacks "skip (staged root): systemctl restart" &&
        lacks "skip (staged root): systemctl enable" &&
        has "skip (staged root): systemctl daemon-reload" &&
        has "systemctl enable --now reyind.service" &&
        [ -x "$ROOT/usr/local/bin/reyind" ] || return 1
    # The data directory is exactly as it was: the install never touches it.
    [ "$(find "$ROOT/var/lib" | sort)" = "$before" ] &&
        [ "$(cat "$ROOT/var/lib/reyin/automation.db")" = precious ] &&
        [ "$(mode_of "$ROOT/var/lib/reyin/automation.db")" = 600 ] || return 1
    # A populated data directory is never merged into, and stays unchanged after the refusal.
    old="$WORK/old-nostart"
    rm -rf "$old"
    mkdir -p "$old"
    printf 'old\n' >"$old/automation.db"
    run 1 --root "$ROOT" --apply migrate --from "$old" && has "never merges" || return 1
    [ "$(find "$ROOT/var/lib" | sort)" = "$before" ] &&
        [ "$(cat "$ROOT/var/lib/reyin/automation.db")" = precious ] &&
        [ "$(cat "$old/automation.db")" = old ] &&
        no_staging "$ROOT"
}
check "script::install_no_start_leaves_existing_data_unchanged_and_migrate_refuses" t_no_start

t_no_start_scope() {
    new_root nsscope
    run 2 --root "$ROOT" leave --user alice --no-start || return 1
    run 2 --root "$ROOT" uninstall --no-start || return 1
    # join accepts the flag, and still refuses before an install.
    run 1 --root "$ROOT" join --user alice --no-start && has "not installed"
}
check "--no-start belongs to install and join" t_no_start_scope

# ---- refusals --------------------------------------------------------------------------

t_bad_names() {
    new_root names
    for bad in 'root' 'reyin' 'Alice' '-x' 'a b' 'a;b' '1abc' "$(printf 'a%.0s' 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33)"; do
        run 1 --root "$ROOT" install --user "$bad" --binary "$BIN" || return 1
        [ ! -e "$ROOT/usr" ] || return 1
    done
    run 1 --root "$ROOT" install --user carol --binary "$BIN" && has "no such account"
}
check "invalid, root, service and unknown names are refused" t_bad_names

t_config_shapes() {
    new_root shape
    run 0 --root "$ROOT" --apply install --user alice --binary "$BIN" || return 1
    conf="$ROOT/etc/reyin/reyind.toml"
    cp "$conf" "$WORK/good.toml"
    printf 'allowed_users = ["bob"]\n' >>"$conf"
    run 1 --root "$ROOT" --apply join --user bob || return 1
    cp "$WORK/good.toml" "$conf"
    sed 's/^allowed_users = /allowed_users=/' "$WORK/good.toml" >"$conf"
    run 1 --root "$ROOT" --apply join --user bob || return 1
    cp "$WORK/good.toml" "$conf"
    sed 's/^allowed_users = \[.*\]$/allowed_users = ["al ice"]/' "$WORK/good.toml" >"$conf"
    run 1 --root "$ROOT" --apply join --user bob || return 1
    rm -f "$conf"
    ln -s "$WORK/good.toml" "$conf"
    run 1 --root "$ROOT" --apply join --user bob && has "missing or is a link" &&
        [ "$(grep -c bob "$WORK/good.toml" || true)" = 0 ]
}
check "an unexpected allowed_users shape or a linked policy file is refused unchanged" t_config_shapes

t_not_installed() {
    new_root none
    run 1 --root "$ROOT" --apply join --user alice && has "not installed"
}
check "join before install is refused" t_not_installed

t_missing_sources() {
    new_root src
    run 1 --root "$ROOT" install --user alice --binary "$BIN" --source "$WORK" && has "source file missing"
}
check "a source tree without the files is refused" t_missing_sources

t_missing_binary() {
    new_root bin
    run 2 --root "$ROOT" install --user alice || return 1
    run 1 --root "$ROOT" install --user alice --binary "$WORK/nope" && has "not an executable file"
}
check "install needs an existing binary" t_missing_binary

# ---- migrate ---------------------------------------------------------------------------

# make_old DIR: an earlier default-mode data directory with a token, a nested tree and a
# world-writable file.
make_old() {
    old=$1
    rm -rf "$old"
    mkdir -p "$old/secrets" "$old/sub/deep"
    printf 'db\n' >"$old/automation.db"
    printf 's\n' >"$old/secrets/webhook"
    printf 't\n' >"$old/control.token"
    printf 'x\n' >"$old/sub/deep/file"
    chmod 666 "$old/automation.db"
}

t_migrate() {
    new_root mig
    make_old "$WORK/old-data"
    old="$WORK/old-data"
    run 0 --root "$ROOT" migrate --from "$old" || return 1
    has "would verify: 3 files and 4 directories" &&
        has "identity used for reading: uid $(id -u)" || return 1
    [ -z "$(ls -A "$ROOT/var/lib/reyin")" ] && no_staging "$ROOT" || return 1
    run 0 --root "$ROOT" --apply migrate --from "$old" || return 1
    has "verified: 3 files and 4 directories" && has "delete the old directory yourself" &&
        has "identity used for reading: uid $(id -u)" &&
        has "The unit was not started" &&
        [ ! -e "$ROOT/var/lib/reyin/control.token" ] &&
        [ -d "$ROOT/var/lib/reyin" ] && [ ! -L "$ROOT/var/lib/reyin" ] &&
        [ "$(mode_of "$ROOT/var/lib/reyin")" = 700 ] &&
        [ "$(mode_of "$ROOT/var/lib/reyin/automation.db")" = 600 ] &&
        [ "$(mode_of "$ROOT/var/lib/reyin/secrets")" = 700 ] &&
        [ "$(cat "$ROOT/var/lib/reyin/secrets/webhook")" = s ] &&
        [ "$(find "$ROOT/var/lib/reyin" ! -user "$(id -u)" | wc -l | tr -d ' ')" = 0 ] &&
        [ -e "$old/automation.db" ] && [ -e "$old/control.token" ] &&
        [ "$(mode_of "$old/automation.db")" = 666 ] &&
        no_staging "$ROOT"
}
check "script::migrate_stages_validates_publishes_and_keeps_the_old_copy" t_migrate

t_migrate_refusals() {
    new_root migr
    old="$WORK/old2"
    rm -rf "$old"
    mkdir -p "$old"
    printf 'db\n' >"$old/automation.db"
    # A socket (the old daemon may be running).
    : >"$old/reyind.sock"
    run 1 --root "$ROOT" --apply migrate --from "$old" && has "stop the desktop-mode daemon" || return 1
    rm -f "$old/reyind.sock"
    # A link inside the old tree.
    ln -s /etc/passwd "$old/link"
    run 1 --root "$ROOT" --apply migrate --from "$old" && has "link or a special file" || return 1
    rm -f "$old/link"
    # A hard link: the second name of a file is not copied.
    ln "$old/automation.db" "$old/second-name"
    run 1 --root "$ROOT" --apply migrate --from "$old" && has "hard link" || return 1
    rm -f "$old/second-name"
    # A name with a newline.
    nl_name=$(printf 'two\nlines')
    : >"$old/$nl_name"
    run 1 --root "$ROOT" --apply migrate --from "$old" && has "newline" || return 1
    rm -f "$old/$nl_name"
    # A non-empty destination is never merged.
    printf 'x\n' >"$ROOT/var/lib/reyin/other"
    run 1 --root "$ROOT" --apply migrate --from "$old" && has "never merges" || return 1
    rm -f "$ROOT/var/lib/reyin/other"
    # The source is the destination, relative paths, links.
    run 1 --root "$ROOT" migrate --from "$ROOT/var/lib/reyin" || return 1
    run 1 --root "$ROOT" migrate --from relative/path || return 1
    ln -s "$old" "$WORK/old2-link"
    run 1 --root "$ROOT" migrate --from "$WORK/old2-link" || return 1
    [ -z "$(ls -A "$ROOT/var/lib/reyin")" ] && [ -e "$old/automation.db" ] && no_staging "$ROOT"
}
check "migrate refuses a socket, a link, a hard link, a newline name, a non-empty destination and bad sources" t_migrate_refusals

t_migrate_root_owner() {
    # On the real system the owner of the old directory must be an ordinary user: a root-owned
    # directory is refused before anything is read. (A dry run; it changes nothing.)
    run 1 migrate --from / && has "owned by root"
}
check "script::migrate_refuses_a_root_owned_source_on_the_real_system" t_migrate_root_owner

# stub_tar NAME ACTION: a `tar` that behaves as the real one, then after an extraction either
# fails (ACTION fail) or leaves a dangling symbolic link in the destination (ACTION plant).
stub_tar() {
    stub_dir="$WORK/stub-$1"
    rm -rf "$stub_dir"
    mkdir -p "$stub_dir"
    real_tar=$(command -v tar)
    sed -e "s#@REAL@#$real_tar#" -e "s#@ACTION@#$2#" >"$stub_dir/tar" <<'EOF'
#!/bin/sh
real=@REAL@
mode=other
dir=
for arg in "$@"; do
    case $arg in
        --extract) mode=extract ;;
        --directory=*) dir=${arg#--directory=} ;;
    esac
done
if [ "$mode" != extract ]; then
    exec "$real" "$@"
fi
"$real" "$@" || exit 1
case @ACTION@ in
    fail) exit 1 ;;
    plant) ln -s /nonexistent-target "$dir/planted-link" ;;
esac
EOF
    chmod 755 "$stub_dir/tar"
}

t_migrate_failed_copy() {
    new_root mfail
    make_old "$WORK/old-fail"
    old="$WORK/old-fail"
    stub_tar fail fail
    run_with_path "$WORK/stub-fail" 1 --root "$ROOT" --apply migrate --from "$old" || return 1
    has "the copy failed" || return 1
    # Source and destination are as they were; the staging directory is gone.
    [ -z "$(ls -A "$ROOT/var/lib/reyin")" ] &&
        [ -d "$ROOT/var/lib/reyin" ] &&
        [ "$(find "$old" -type f | wc -l | tr -d ' ')" = 4 ] &&
        [ "$(cat "$old/control.token")" = t ] &&
        [ "$(mode_of "$old/automation.db")" = 666 ] &&
        no_staging "$ROOT" || return 1
    # The same data migrates once the failure is gone.
    run 0 --root "$ROOT" --apply migrate --from "$old" && has "verified: 3 files and 4 directories"
}
check "script::migrate_failed_copy_leaves_source_and_destination_and_removes_only_staging" t_migrate_failed_copy

t_migrate_staged_validation() {
    new_root mval
    make_old "$WORK/old-val"
    old="$WORK/old-val"
    stub_tar plant plant
    run_with_path "$WORK/stub-plant" 1 --root "$ROOT" --apply migrate --from "$old" || return 1
    has "link or a special file" && has "nothing was published" || return 1
    [ -z "$(ls -A "$ROOT/var/lib/reyin")" ] &&
        [ -e "$old/automation.db" ] &&
        no_staging "$ROOT"
}
check "script::migrate_validates_the_staged_tree_and_publishes_nothing_on_a_link" t_migrate_staged_validation

# ---- uninstall -------------------------------------------------------------------------

t_uninstall() {
    new_root uni
    mkdir -p "$ROOT/var/lib/reyin-inbox" "$ROOT/run/reyin"
    run 0 --root "$ROOT" --apply install --user alice --binary "$BIN" || return 1
    printf 'keep\n' >"$ROOT/var/lib/reyin/automation.db"
    : >"$ROOT/run/reyin/control.token"
    run 0 --root "$ROOT" uninstall || return 1
    [ -e "$ROOT/etc/systemd/system/reyind.service" ] || return 1
    run 0 --root "$ROOT" --apply uninstall || return 1
    [ ! -e "$ROOT/etc/systemd/system/reyind.service" ] &&
        [ ! -e "$ROOT/etc/sysusers.d/reyin.conf" ] &&
        [ ! -e "$ROOT/etc/tmpfiles.d/reyin.conf" ] &&
        [ ! -e "$ROOT/etc/udev/rules.d/70-reyin.rules" ] &&
        [ ! -e "$ROOT/run/reyin" ] &&
        [ -e "$ROOT/var/lib/reyin/automation.db" ] &&
        [ -d "$ROOT/var/lib/reyin-inbox" ] &&
        [ -e "$ROOT/etc/reyin/reyind.toml" ] &&
        has "kept" && has "were left in place"
}
check "uninstall removes the unit files and keeps data, inbox and policy" t_uninstall

t_purge() {
    # Dry run: lists the sizes and deletes nothing.
    run 0 --root "$ROOT" uninstall --purge || return 1
    has "would ask for the typed account name" && [ -e "$ROOT/var/lib/reyin/automation.db" ] || return 1
    # A wrong typed name changes nothing.
    set +e
    printf 'yes\n' | sh "$SCRIPT" --root "$ROOT" --apply uninstall --purge >"$OUT" 2>&1
    got=$?
    set -e
    [ "$got" -ne 0 ] && has "not confirmed" && [ -e "$ROOT/var/lib/reyin/automation.db" ] || return 1
    # The typed account name does.
    printf 'reyin\n' | sh "$SCRIPT" --root "$ROOT" --apply uninstall --purge >"$OUT" 2>&1 || return 1
    [ ! -e "$ROOT/var/lib/reyin" ] && [ ! -e "$ROOT/var/lib/reyin-inbox" ] && [ ! -e "$ROOT/etc/reyin" ]
}
check "purge needs the typed account name and then removes data, inbox and policy" t_purge

t_purge_link() {
    new_root plink
    rm -rf "$ROOT/var/lib/reyin"
    mkdir -p "$WORK/precious"
    ln -s "$WORK/precious" "$ROOT/var/lib/reyin"
    run 1 --root "$ROOT" --apply uninstall --purge && has "is a link" && [ -d "$WORK/precious" ]
}
check "purge refuses a data directory that is a link" t_purge_link

t_purge_flag_scope() {
    run 2 --root "$WORK" join --user alice --purge
}
check "--purge belongs to uninstall" t_purge_flag_scope

t_uninstall_owned_dropin() {
    new_root unibt
    printf 'bluetooth:x:105:\n' >>"$ROOT/etc/group"
    run 0 --root "$ROOT" --apply install --user alice --binary "$BIN" || return 1
    dropin_dir="$ROOT/etc/systemd/system/reyind.service.d"
    printf '[Service]\nEnvironment=KEEP=1\n' >"$dropin_dir/local.conf"
    run 0 --root "$ROOT" --apply uninstall || return 1
    # Only the file the installer wrote is removed; an administrator's drop-in and its
    # directory stay.
    [ ! -e "$dropin_dir/bluetooth-group.conf" ] &&
        [ -e "$dropin_dir/local.conf" ] &&
        has "holds other drop-ins" || return 1
    # An edited copy of the installer's drop-in is kept as well.
    new_root unibt2
    printf 'bluetooth:x:105:\n' >>"$ROOT/etc/group"
    run 0 --root "$ROOT" --apply install --user alice --binary "$BIN" || return 1
    printf '[Service]\nSupplementaryGroups=bluetooth lp\n' >"$ROOT/etc/systemd/system/reyind.service.d/bluetooth-group.conf"
    run 0 --root "$ROOT" --apply uninstall || return 1
    [ -e "$ROOT/etc/systemd/system/reyind.service.d/bluetooth-group.conf" ] && has "edited after the install" || return 1
    # With nothing else in it the directory goes away with the file.
    new_root unibt3
    printf 'bluetooth:x:105:\n' >>"$ROOT/etc/group"
    run 0 --root "$ROOT" --apply install --user alice --binary "$BIN" || return 1
    run 0 --root "$ROOT" --apply uninstall || return 1
    [ ! -e "$ROOT/etc/systemd/system/reyind.service.d" ]
}
check "script::uninstall_removes_only_the_installers_dropin" t_uninstall_owned_dropin

# ---- the static files ------------------------------------------------------------------

t_unit_keys() {
    unit="$SRC/bins/reyind/contrib/systemd/reyind.service"
    for key in 'UMask=0077' 'StateDirectoryMode=0700' 'ConfigurationDirectory=reyin' 'ProtectHome=yes' \
        'ProtectProc=invisible' 'LimitCORE=0' \
        'PrivateTmp=yes' 'ProtectKernelTunables=yes' 'ProtectKernelModules=yes' 'ProtectControlGroups=yes' \
        'ProtectClock=yes' 'RestrictSUIDSGID=yes' 'RestrictNamespaces=yes' 'LockPersonality=yes' \
        'SystemCallArchitectures=native' 'NoNewPrivileges=yes' 'PrivateDevices=no' 'CapabilityBoundingSet=' \
        'AmbientCapabilities=' 'SupplementaryGroups=reyin-control lp' \
        'RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK AF_BLUETOOTH' \
        'ReadWritePaths=/var/lib/reyin /run/reyin' 'ReadOnlyPaths=/var/lib/reyin-inbox'; do
        grep -qx -- "$key" "$unit" || {
            printf '  missing unit line: %s\n' "$key"
            return 1
        }
    done
    # The capability is dropped by default.
    ! grep -q '^AmbientCapabilities=CAP_' "$unit" && ! grep -q '^CapabilityBoundingSet=CAP_' "$unit" || return 1
    # The inbox is read-only to the daemon: it is never in a writable list.
    ! grep -q '^ReadWritePaths=.*reyin-inbox' "$unit"
}
check "the unit carries every hardening line, a read-only inbox and no capability" t_unit_keys

t_unit_key_casing() {
    # systemd keys are case-sensitive; the documents that name them must match the unit.
    unit="$SRC/bins/reyind/contrib/systemd/reyind.service"
    guide="$SRC/docs/guides/service-user.md"
    daemon_guide="$SRC/docs/guides/daemon.md"
    grep -q 'RestrictSUIDSGID' "$unit" || return 1
    for file in "$unit" "$guide" "$daemon_guide"; do
        ! grep -q 'RestrictSuidSGID' "$file" || {
            printf '  wrong key casing in %s\n' "$file"
            return 1
        }
    done
}
check "the systemd keys in the unit and the documents use the real casing" t_unit_key_casing

t_tmpfiles_modes() {
    f="$SRC/packaging/linux/tmpfiles.d/reyin.conf"
    grep -Eq '^d /run/reyin +0750 +reyin +reyin-control +-$' "$f" &&
        grep -Eq '^d /var/lib/reyin +0700 +reyin +reyin +-$' "$f" &&
        grep -Eq '^d /var/lib/reyin/tls +0700 +reyin +reyin +-$' "$f" &&
        grep -Eq '^d /var/lib/reyin-inbox +2770 +reyin +reyin-control +-$' "$f"
}
check "tmpfiles.d has the exact modes, owners and groups the daemon checks" t_tmpfiles_modes

# script::udev_reload_failure_only_warns: a failed `udevadm control --reload-rules` (no udevd
# running) warns and the install goes on, instead of stopping half done.
t_udev_reload_failure_only_warns() {
    svc="$SRC/packaging/linux/reyin-service"
    [ "$(grep -c '^ *sysact udevadm' "$svc")" -eq 0 ] &&
        [ "$(grep -c '^ *sysact_tolerant udevadm control --reload-rules$' "$svc")" -eq 2 ] || return 1
    fn="$WORK/sysact_tolerant.sh"
    awk '/^sysact_tolerant\(\) \{/ { on = 1 } on { print } on && /^}/ { exit }' "$svc" >"$fn"
    out=$(PROG=reyin-service ROOT='' APPLY=1 sh -c '. "$1"; sysact_tolerant false; echo after' sh "$fn" 2>&1) || return 1
    printf '%s\n' "$out" | grep -qx '+ false' &&
        printf '%s\n' "$out" | grep -q 'warning: false failed' &&
        printf '%s\n' "$out" | tail -n 1 | grep -qx after
}
check "script::udev_reload_failure_only_warns" t_udev_reload_failure_only_warns

t_sysusers() {
    f="$SRC/packaging/linux/sysusers.d/reyin.conf"
    grep -qx 'g reyin-control - -' "$f" &&
        grep -Eq '^u reyin - "Reyin print daemon" - /usr/sbin/nologin$' "$f" &&
        grep -qx 'm reyin reyin-control' "$f" &&
        ! grep -Eq '^[gum] +lp( |$)' "$f"
}
check "sysusers.d creates the account and the control group and never the group lp" t_sysusers

t_template_policy() {
    f="$SRC/packaging/linux/reyind-service.toml"
    grep -qx 'mode = "service"' "$f" && grep -qx 'group = "reyin-control"' "$f" &&
        grep -qx 'allowed_users = \[\]' "$f" &&
        grep -qx 'input_dirs = \["/var/lib/reyin-inbox"\]' "$f" &&
        ! grep -q 'require_token' "$f"
}
check "the policy template is service mode with the inbox and no token switch" t_template_policy

if command -v shellcheck >/dev/null 2>&1; then
    check "shellcheck is clean" shellcheck -s sh "$SCRIPT" "$HERE/test-reyin-service.sh" "$SRC/scripts/service-mode-lab-checks.sh"
else
    printf 'skip shellcheck (not installed)\n'
fi

if command -v systemd-analyze >/dev/null 2>&1; then
    # The unit names /usr/local/bin/reyind: verify wants it to exist, so stage a copy.
    verify_dir="$WORK/verify"
    mkdir -p "$verify_dir"
    sed "s#/usr/local/bin/reyind#$BIN#" "$SRC/bins/reyind/contrib/systemd/reyind.service" >"$verify_dir/reyind.service"
    if systemd-analyze verify "$verify_dir/reyind.service" >"$OUT" 2>&1; then
        pass "systemd-analyze verify is clean"
    else
        # Missing account/group names are expected on a host without the install.
        if grep -v -e 'User reyin' -e 'Group reyin' -e 'reyin-control' -e 'Failed to create' "$OUT" | grep -q .; then
            fail "systemd-analyze verify"
            sed 's/^/    /' "$OUT"
        else
            pass "systemd-analyze verify (only the not-yet-created account was reported)"
        fi
    fi
else
    printf 'skip systemd-analyze verify (not installed)\n'
fi

if [ "$FAILS" -ne 0 ]; then
    printf '%s check(s) failed\n' "$FAILS"
    exit 1
fi
printf 'all checks passed\n'
