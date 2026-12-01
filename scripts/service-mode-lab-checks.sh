#!/bin/sh
# Checks of the Linux service-user mode on a REAL machine, run by hand. These are the
# `lab::` items that no unprivileged test can show: uid separation and the kernel's group and
# permission checks. It is run by hand, as root, on a host where `reyin-service install` was
# applied. Nothing runs it automatically, no pipeline or automated tool may run it, and it is not part
# of any test gate.
#
# By default it only reads and connects. The checks that change state (a file in the inbox,
# a leave followed by a join) run only with --mutate, and tell you what they change.
#
# It never reads or prints the control token: connections go through the `reyin` command,
# which sends the token itself.
#
# How to read the result. A denial only counts as evidence when the setup around it is proven:
#   - every account that is tested runs, through setpriv, with the user id it is supposed to
#     have, and can read an ordinary file (so a refusal is not a broken setup);
#   - the listed, in-group person gets a daemon status first (the positive control: the
#     daemon is up, the client works), and gets one again right after each denial (the
#     service did not die in between). If the positive control fails, no denial is
#     interpreted and the item FAILS.
#   - an account's role (in the group, listed or not) is checked against the system before it
#     is used. A wrong setup is a FAIL, never a PASS and never silently skipped.
#
# usage (as root):
#   sh scripts/service-mode-lab-checks.sh --person NAME [--unlisted-member NAME] [--outsider NAME]
#                                   [--listed-outside NAME] [--leaver NAME] [--mutate]
#                                   [--cli PATH] [--service-script PATH]
#
#   --person           an account that is in allowed_users AND in the control group; it is the
#                      positive control and the "remaining user" of the leave check
#   --unlisted-member  an account in the control group but NOT in allowed_users
#   --outsider         an account in neither
#   --listed-outside   an account in allowed_users but NOT in the control group
#   --leaver           with --mutate: a second account, listed and in the group, that is
#                      removed and added again (must differ from --person)
#
# Output: one line per item, `PASS`, `FAIL`, `SKIP` (an optional account was not given, so the
# item did not run: skipped items are not evidence) or `MANUAL` (a step only a person can do).
# Exit status 1 if any item FAILED.
set -u
LC_ALL=C
export LC_ALL

HERE=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
ACCOUNT=reyin
GROUP=reyin-control
CONTROL_DIR=/run/reyin
DATA=/var/lib/reyin
INBOX=/var/lib/reyin-inbox
CONF_DIR=/etc/reyin
CONF=/etc/reyin/reyind.toml
UNIT=reyind.service

PERSON=''
UNLISTED=''
OUTSIDER=''
LISTED_OUTSIDE=''
LEAVER=''
MUTATE=0
CLI=/usr/local/bin/reyin
SERVICE_SCRIPT="$HERE/../packaging/linux/reyin-service"

FAILS=0
SKIPS=0
POSITIVE=0
REJOIN_PENDING=0
TMP=''

usage() {
    cat >&2 <<'EOF'
usage (as root): sh scripts/service-mode-lab-checks.sh --person NAME [--unlisted-member NAME]
                 [--outsider NAME] [--listed-outside NAME] [--leaver NAME] [--mutate]
                 [--cli PATH] [--service-script PATH]
See the comment at the top of the script for what each account must be.
EOF
}

valid_name() {
    case $1 in
        '' | *[!a-z0-9_-]* | [!a-z_]*) return 1 ;;
    esac
    [ "${#1}" -le 32 ]
}

while [ $# -gt 0 ]; do
    case $1 in
        --person | --unlisted-member | --outsider | --listed-outside | --leaver | --cli | --service-script)
            [ $# -ge 2 ] || {
                echo "$1 needs a value" >&2
                exit 2
            }
            case $1 in
                --person) PERSON=$2 ;;
                --unlisted-member) UNLISTED=$2 ;;
                --outsider) OUTSIDER=$2 ;;
                --listed-outside) LISTED_OUTSIDE=$2 ;;
                --leaver) LEAVER=$2 ;;
                --cli) CLI=$2 ;;
                --service-script) SERVICE_SCRIPT=$2 ;;
            esac
            shift 2
            ;;
        --mutate)
            MUTATE=1
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            echo "unknown argument: $1" >&2
            usage
            exit 2
            ;;
    esac
done

[ "$(id -u)" -eq 0 ] || {
    echo "run this as root on the machine under test (it drops to other accounts itself)" >&2
    exit 2
}
[ -n "$PERSON" ] || {
    echo "--person NAME is required" >&2
    exit 2
}
for account_name in "$PERSON" "$UNLISTED" "$OUTSIDER" "$LISTED_OUTSIDE" "$LEAVER"; do
    [ -z "$account_name" ] || valid_name "$account_name" || {
        echo "not a plain account name: $account_name" >&2
        exit 2
    }
done
if [ -n "$LEAVER" ] && [ "$LEAVER" = "$PERSON" ]; then
    echo "--leaver must differ from --person: the person is the account that must keep working" >&2
    exit 2
fi
for tool in setpriv stat id getent systemctl awk head tail tr grep sleep cmp ps mktemp sed date hostname; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "missing tool: $tool" >&2
        exit 2
    }
done
[ -f "/etc/systemd/system/$UNIT" ] || {
    echo "the unit is not installed at /etc/systemd/system/$UNIT: run reyin-service install first" >&2
    exit 2
}
[ -x "$CLI" ] || {
    echo "the reyin command is not at $CLI (use --cli PATH)" >&2
    exit 2
}
[ -f "$SERVICE_SCRIPT" ] || {
    echo "the reyin-service script is not at $SERVICE_SCRIPT (use --service-script PATH)" >&2
    exit 2
}

# A private scratch directory (never a predictable name in /tmp: this runs as root). It is
# searchable by others so that the accounts under test can read the probe file inside it. It
# is the only directory this script ever removes, and only if mktemp made it.
TMP=$(mktemp -d "${TMPDIR:-/tmp}/reyin-lab.XXXXXX") || exit 2
case $TMP in
    */reyin-lab.??????) ;;
    *)
        echo "unexpected scratch directory name: $TMP" >&2
        exit 2
        ;;
esac
chmod 755 "$TMP"
ERR="$TMP/err"

pass() { printf 'PASS   %s\n' "$*"; }
fail() {
    printf 'FAIL   %s\n' "$*"
    FAILS=$((FAILS + 1))
}
skip() {
    printf 'SKIP   %s\n' "$*"
    SKIPS=$((SKIPS + 1))
}
manual() { printf 'MANUAL %s\n' "$*"; }

# ---- running as another account --------------------------------------------------------

# as_user NAME COMMAND...: run COMMAND as NAME with the groups of the account database, as a
# fresh login would have them, in a minimal environment.
as_user() {
    au_name=$1
    shift
    au_gid=$(id -g "$au_name") || return 125
    au_home=$(getent passwd "$au_name" | awk -F: '{ print $6 }')
    env -i PATH=/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C HOME="${au_home:-/nonexistent}" \
        setpriv --reuid="$au_name" --regid="$au_gid" --init-groups -- "$@"
}

# as_user_with_group NAME GID COMMAND...: as NAME, holding exactly the group GID (an open
# session that still carries the group after it was removed from the database).
as_user_with_group() {
    ag_name=$1
    ag_grp=$2
    shift 2
    ag_gid=$(id -g "$ag_name") || return 125
    ag_home=$(getent passwd "$ag_name" | awk -F: '{ print $6 }')
    env -i PATH=/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C HOME="${ag_home:-/nonexistent}" \
        setpriv --reuid="$ag_name" --regid="$ag_gid" --groups="$ag_grp" -- "$@"
}

in_group_db() {
    id -nG "$1" 2>/dev/null | tr ' ' '\n' | grep -qx "$GROUP"
}

# listed NAME: NAME is in the allowed_users line of the policy file.
listed() {
    awk -v n="\"$1\"" '/^allowed_users/ && index($0, n) { found = 1 } END { exit !found }' "$CONF"
}

daemon_status_as() { # NAME
    as_user "$1" "$CLI" --control-dir "$CONTROL_DIR" daemon status
}

# wait_ready NAME SECONDS: the daemon answers a status request from NAME within SECONDS.
wait_ready() {
    wr_left=$2
    while :; do
        if daemon_status_as "$1" >/dev/null 2>&1; then
            return 0
        fi
        [ "$wr_left" -gt 0 ] || return 1
        wr_left=$((wr_left - 1))
        sleep 1
    done
}

# identity_ok NAME: the account exists, is not root, setpriv really runs commands as its user
# id, and it can read an ordinary file. Only then is a refusal of that account interpretable.
identity_ok() {
    io_name=$1
    io_expected=$(id -u "$io_name" 2>/dev/null) || {
        fail "setup: there is no account named $io_name"
        return 1
    }
    if [ "$io_expected" = 0 ]; then
        fail "setup: $io_name has user id 0"
        return 1
    fi
    io_got=$(as_user "$io_name" id -u 2>"$ERR") || {
        fail "setup: cannot run a command as $io_name through setpriv: $(head -n 1 "$ERR")"
        return 1
    }
    if [ "$io_got" != "$io_expected" ]; then
        fail "setup: a command run as $io_name had user id $io_got, expected $io_expected"
        return 1
    fi
    if ! as_user "$io_name" head -n 1 /etc/passwd >/dev/null 2>"$ERR"; then
        fail "setup: $io_name cannot read an ordinary file (/etc/passwd): $(head -n 1 "$ERR"); a refusal would prove nothing"
        return 1
    fi
    pass "setup: $io_name runs as user id $io_got and reads an ordinary file"
    return 0
}

# expect_stat ID PATH MODE OWNER:GROUP
expect_stat() {
    es_got=$(stat -c '%a %U:%G' "$2" 2>/dev/null) || {
        fail "$1: cannot stat $2"
        return
    }
    if [ "$es_got" = "$3 $4" ]; then
        pass "$1: $2 is $3 $4"
    else
        fail "$1: $2 is '$es_got', expected '$3 $4'"
    fi
}

# need_positive ITEM: a denial is interpreted only when the positive control passed.
need_positive() {
    if [ "$POSITIVE" -ne 1 ]; then
        fail "$1: the positive control did not pass (see the setup lines), so a refusal here proves nothing"
        return 1
    fi
    return 0
}

# still_serving ITEM: the person still gets a status after a denial (the service did not die).
still_serving() {
    if wait_ready "$PERSON" 5; then
        return 0
    fi
    fail "$1: the service stopped answering the listed person during the check; the refusal is not evidence"
    return 1
}

cleanup() {
    if [ "$REJOIN_PENDING" -eq 1 ] && [ -n "$LEAVER" ]; then
        echo "restoring: adding $LEAVER again (the run ended after the leave)"
        sh "$SERVICE_SCRIPT" --apply join --user "$LEAVER" || echo "COULD NOT RESTORE $LEAVER: run 'reyin-service --apply join --user $LEAVER' yourself"
        REJOIN_PENDING=0
    fi
    if [ -n "$TMP" ] && [ -d "$TMP" ] && [ ! -L "$TMP" ]; then
        rm -rf -- "$TMP"
    fi
}
trap cleanup EXIT
trap 'exit 130' HUP INT TERM

echo "== T142 service-mode checks: $(date -u +%Y-%m-%dT%H:%M:%SZ) on $(hostname) =="
echo "unit: $(systemctl is-active "$UNIT" 2>&1)   systemd: $(systemctl --version | head -n 1)"

# ---- layout and process (read only) ---------------------------------------------------

expect_stat layout "$CONTROL_DIR" 750 "$ACCOUNT:$GROUP"
expect_stat layout "$CONTROL_DIR/reyind.sock" 660 "$ACCOUNT:$GROUP"
expect_stat layout "$CONTROL_DIR/control.token" 640 "$ACCOUNT:$GROUP"
expect_stat layout "$DATA" 700 "$ACCOUNT:$ACCOUNT"
expect_stat layout "$INBOX" 2770 "$ACCOUNT:$GROUP"
expect_stat layout "$CONF_DIR" 755 root:root
expect_stat layout "$CONF" 640 "root:$ACCOUNT"

pid=$(systemctl show -p MainPID --value "$UNIT" 2>/dev/null)
if [ -n "$pid" ] && [ "$pid" -gt 0 ] 2>/dev/null; then
    owner=$(ps -o user= -p "$pid" 2>/dev/null | tr -d ' ')
    if [ "$owner" = "$ACCOUNT" ]; then
        pass "process: the daemon (pid $pid) runs as $ACCOUNT"
    else
        fail "process: the daemon runs as '$owner', expected $ACCOUNT"
    fi
    caps=$(awk '/^CapEff:/ { print $2 }' "/proc/$pid/status")
    if [ "$caps" = 0000000000000000 ]; then
        pass "T142-S6: no effective capability ($caps)"
    else
        fail "T142-S6: effective capabilities are $caps, expected none"
    fi
    nnp=$(awk '/^NoNewPrivs:/ { print $2 }' "/proc/$pid/status")
    if [ "$nnp" = 1 ]; then
        pass "T142-S6: NoNewPrivs is set"
    else
        fail "T142-S6: NoNewPrivs is '$nnp'"
    fi
else
    fail "process: the unit has no main process (is it running?)"
fi

# ---- setup and the positive control ----------------------------------------------------

PERSON_OK=0
ACCOUNT_OK=0
identity_ok "$ACCOUNT" && ACCOUNT_OK=1
if identity_ok "$PERSON"; then
    PERSON_OK=1
fi
if [ "$PERSON_OK" -eq 1 ]; then
    if ! in_group_db "$PERSON"; then
        fail "setup: $PERSON is not in the group $GROUP"
        PERSON_OK=0
    fi
    if ! listed "$PERSON"; then
        fail "setup: $PERSON is not in allowed_users of $CONF"
        PERSON_OK=0
    fi
fi
if [ "$PERSON_OK" -eq 1 ] && [ "$ACCOUNT_OK" -eq 1 ]; then
    # The daemon may still be starting: give it a moment, then it must answer.
    if systemctl is-active --quiet "$UNIT" && wait_ready "$PERSON" 20; then
        POSITIVE=1
        pass "lab::cli_connects_in_service_mode: $PERSON gets a daemon status (the daemon is up and the client works; this is the positive control)"
    else
        daemon_status_as "$PERSON" >/dev/null 2>"$ERR"
        fail "lab::cli_connects_in_service_mode: $PERSON gets no daemon status (unit $(systemctl is-active "$UNIT" 2>&1)): $(head -n 1 "$ERR")"
    fi
else
    fail "lab::cli_connects_in_service_mode: setup is wrong, no positive control was possible"
fi

# ---- lab::data_dir_unreadable_by_person (CA-30, T142-S1) -------------------------------

item=lab::data_dir_unreadable_by_person
if need_positive "$item"; then
    # The service account can list the directory: it exists and is a real place to read.
    if [ "$ACCOUNT_OK" -ne 1 ] || ! as_user "$ACCOUNT" ls "$DATA" >/dev/null 2>"$ERR"; then
        fail "$item: even $ACCOUNT cannot list $DATA ($(head -n 1 "$ERR")); the check proves nothing"
    else
        denied=1
        for probe_cmd in "ls" "test -r" "test -x"; do
            # shellcheck disable=SC2086
            if as_user "$PERSON" $probe_cmd "$DATA" >/dev/null 2>"$ERR"; then
                fail "$item: '$probe_cmd $DATA' succeeded as $PERSON"
                denied=0
            elif [ "$probe_cmd" = ls ] && ! grep -q 'Permission denied' "$ERR"; then
                fail "$item: listing $DATA as $PERSON failed for another reason than permission: $(head -n 1 "$ERR")"
                denied=0
            fi
        done
        if as_user "$ACCOUNT" test -e "$DATA/automation.db"; then
            if ! as_user "$ACCOUNT" head -c 1 "$DATA/automation.db" >/dev/null 2>"$ERR"; then
                fail "$item: $ACCOUNT cannot read automation.db ($(head -n 1 "$ERR"))"
                denied=0
            elif as_user "$PERSON" head -c 1 "$DATA/automation.db" >/dev/null 2>"$ERR"; then
                fail "$item: $PERSON reads automation.db"
                denied=0
            elif ! grep -q 'Permission denied' "$ERR"; then
                fail "$item: reading automation.db as $PERSON failed for another reason than permission: $(head -n 1 "$ERR")"
                denied=0
            fi
        fi
        if [ "$denied" -eq 1 ] && still_serving "$item"; then
            pass "$item: $PERSON is denied $DATA by permission, and $ACCOUNT can read it"
        fi
    fi
fi

# ---- lab::config_not_writable_by_service (CA-30, T142-S6, T142-S8) ---------------------

item=lab::config_not_writable_by_service
if [ "$ACCOUNT_OK" -ne 1 ]; then
    fail "$item: the account $ACCOUNT could not be run as, so the check proves nothing"
elif ! as_user "$ACCOUNT" test -r "$CONF"; then
    fail "$item: $ACCOUNT cannot read $CONF (the daemon would not start), so a refusal to write proves nothing"
elif as_user "$ACCOUNT" test -w "$CONF" || as_user "$ACCOUNT" test -w "$CONF_DIR"; then
    fail "$item: $ACCOUNT can write the policy file or its directory"
else
    pass "$item: $ACCOUNT reads $CONF and cannot write $CONF or $CONF_DIR"
fi

# ---- lab::unlisted_group_member_refused (CA-26, T142-S3) -------------------------------

item=lab::unlisted_group_member_refused
if [ -z "$UNLISTED" ]; then
    skip "$item (give --unlisted-member NAME: in the group, not in allowed_users)"
elif need_positive "$item" && identity_ok "$UNLISTED"; then
    if ! in_group_db "$UNLISTED"; then
        fail "$item: $UNLISTED is not in the group $GROUP; fix the setup"
    elif listed "$UNLISTED"; then
        fail "$item: $UNLISTED is in allowed_users; fix the setup"
    elif ! as_user "$UNLISTED" test -x "$CONTROL_DIR"; then
        fail "$item: $UNLISTED cannot enter $CONTROL_DIR although it is in the group, so the check proves nothing (is the session group applied?)"
    elif daemon_status_as "$UNLISTED" >/dev/null 2>"$ERR"; then
        fail "$item: $UNLISTED is not listed and was served"
    elif still_serving "$item"; then
        pass "$item: $UNLISTED reaches the directory and is refused ($(head -n 1 "$ERR")); $PERSON is still served"
    fi
fi

# ---- lab::listed_person_outside_group_cannot_connect (CA-26, T142-S3) ------------------

item=lab::listed_person_outside_group_cannot_connect
if [ -z "$LISTED_OUTSIDE" ]; then
    skip "$item (give --listed-outside NAME: in allowed_users, not in the group)"
elif need_positive "$item" && identity_ok "$LISTED_OUTSIDE"; then
    if ! listed "$LISTED_OUTSIDE"; then
        fail "$item: $LISTED_OUTSIDE is not in allowed_users; fix the setup"
    elif in_group_db "$LISTED_OUTSIDE"; then
        fail "$item: $LISTED_OUTSIDE is in the group $GROUP; fix the setup"
    elif as_user "$LISTED_OUTSIDE" test -x "$CONTROL_DIR"; then
        fail "$item: $LISTED_OUTSIDE can enter $CONTROL_DIR although it is outside the group"
    elif daemon_status_as "$LISTED_OUTSIDE" >/dev/null 2>&1; then
        fail "$item: $LISTED_OUTSIDE was served"
    elif still_serving "$item"; then
        pass "$item: $LISTED_OUTSIDE is listed, outside the group, cannot enter the directory or connect; $PERSON is still served"
    fi
fi

# ---- an account in neither (CA-26, T142-S3) --------------------------------------------

item=T142-S3-outsider
if [ -z "$OUTSIDER" ]; then
    skip "$item (give --outsider NAME: in neither the list nor the group)"
elif need_positive "$item" && identity_ok "$OUTSIDER"; then
    if in_group_db "$OUTSIDER" || listed "$OUTSIDER"; then
        fail "$item: $OUTSIDER is in the group or in allowed_users; fix the setup"
    elif as_user "$OUTSIDER" test -x "$CONTROL_DIR" || as_user "$OUTSIDER" test -r "$CONTROL_DIR/control.token"; then
        fail "$item: $OUTSIDER can enter the control directory or read the token"
    elif daemon_status_as "$OUTSIDER" >/dev/null 2>&1; then
        fail "$item: $OUTSIDER was served"
    elif still_serving "$item"; then
        pass "$item: $OUTSIDER cannot enter $CONTROL_DIR or read the token, and is not served; $PERSON is still served"
    fi
fi

# ---- the inbox (changes state: --mutate only) -------------------------------------------

# inbox_path_is_ours PATH PROBE: PATH is a plain file directly inside the inbox, not a link,
# owned by the person, with exactly the probe's bytes. Only such a path is ever removed.
inbox_path_is_ours() {
    ip_path=$1
    ip_probe=$2
    case $ip_path in
        "$INBOX"/*) ;;
        *) return 1 ;;
    esac
    ip_rest=${ip_path#"$INBOX"/}
    case $ip_rest in
        '' | */* | . | .. | *[!A-Za-z0-9._-]*) return 1 ;;
    esac
    [ -f "$ip_path" ] && [ ! -L "$ip_path" ] || return 1
    [ "$(stat -c '%u' "$ip_path")" = "$(id -u "$PERSON")" ] || return 1
    as_user "$PERSON" cmp -s "$ip_probe" "$ip_path"
}

item=inbox
if [ "$MUTATE" -ne 1 ]; then
    skip "inbox put round trip and the leave check (add --mutate; they change state)"
elif need_positive "$item"; then
    probe="$TMP/probe.csv"
    printf 'sku,qty\nA1,1\n# %s-%s\n' "$$" "$(date +%s)" >"$probe"
    chmod 644 "$probe"
    if out=$(as_user "$PERSON" "$CLI" --control-dir "$CONTROL_DIR" inbox put "$probe" 2>&1); then
        path=$(printf '%s\n' "$out" | tail -n 1)
        if inbox_path_is_ours "$path" "$probe"; then
            if as_user "$ACCOUNT" test -r "$path" && [ "$(stat -c '%a' "$path")" = 660 ]; then
                pass "inbox: $PERSON put a file ($path), mode 660, and $ACCOUNT can read it"
            else
                fail "inbox: the put file is not 660 or $ACCOUNT cannot read it: $path"
            fi
            # Remove only the file this run created, as the person who owns it.
            if as_user "$PERSON" rm -f -- "$path" && [ ! -e "$path" ]; then
                echo "       (the test file was removed again by $PERSON)"
            else
                fail "inbox: could not remove the test file $path; remove it by hand"
            fi
        else
            fail "inbox: the printed path is not a plain file of ours directly inside $INBOX, so nothing was removed: $(printf '%s' "$path" | tr -c '[:print:]' '?')"
        fi
    else
        fail "inbox: put was refused: $out"
    fi
fi

# ---- a leave and a join (changes state: --mutate only) ----------------------------------

item=lab::removed_person_refused_after_leave
if [ "$MUTATE" -ne 1 ]; then
    :
elif [ -z "$LEAVER" ]; then
    skip "$item (give --leaver NAME with --mutate)"
elif need_positive "$item"; then
    leave_ok=1
    leaver_ready=1
    identity_ok "$LEAVER" || leaver_ready=0
    if [ "$leaver_ready" -eq 1 ]; then
        if ! in_group_db "$LEAVER" || ! listed "$LEAVER"; then
            fail "$item: $LEAVER must be in the group and in allowed_users before the leave; fix the setup"
            leaver_ready=0
        elif ! listed "$PERSON"; then
            fail "$item: $PERSON (the remaining user) is not in allowed_users; fix the setup"
            leaver_ready=0
        elif ! wait_ready "$LEAVER" 10; then
            fail "$item: $LEAVER could not connect before the leave; fix the setup"
            leaver_ready=0
        fi
    fi
    group_id=$(getent group "$GROUP" | awk -F: '{ print $3 }')
    case $group_id in
        '' | *[!0-9]*)
            fail "$item: cannot read the numeric id of the group $GROUP"
            leaver_ready=0
            ;;
    esac
    if [ "$leaver_ready" -eq 1 ]; then
        REJOIN_PENDING=1
        if ! sh "$SERVICE_SCRIPT" --apply leave --user "$LEAVER" >"$TMP/leave.out" 2>&1; then
            fail "$item: the leave command failed: $(tail -n 1 "$TMP/leave.out")"
            leave_ok=0
        else
            # A dead service is never proof: the remaining listed user must be served again.
            if ! wait_ready "$PERSON" 30; then
                fail "$item: after the leave, $PERSON (still listed) is not served; the service is not answering, so a refusal of $LEAVER proves nothing"
                leave_ok=0
            else
                if in_group_db "$LEAVER"; then
                    fail "$item: $LEAVER is still in the group $GROUP after the leave"
                    leave_ok=0
                fi
                if listed "$LEAVER"; then
                    fail "$item: $LEAVER is still in allowed_users after the leave"
                    leave_ok=0
                fi
                # An open session that still holds the group (where setpriv can show it).
                lingering=$(as_user_with_group "$LEAVER" "$group_id" id -G 2>"$ERR") || lingering=''
                case " $lingering " in
                    *" $group_id "*)
                        if ! as_user_with_group "$LEAVER" "$group_id" test -x "$CONTROL_DIR"; then
                            skip "$item: lingering-group case (the old group no longer opens $CONTROL_DIR here, so the daemon's own refusal cannot be shown with it)"
                        elif as_user_with_group "$LEAVER" "$group_id" "$CLI" --control-dir "$CONTROL_DIR" daemon status >/dev/null 2>&1; then
                            fail "$item: $LEAVER was served in an open session that still holds the group"
                            leave_ok=0
                        else
                            echo "       ($LEAVER, still holding the group, reaches the directory and is refused by the daemon)"
                        fi
                        ;;
                    *)
                        skip "$item: lingering-group case (setpriv could not give $LEAVER the old group here: $(head -n 1 "$ERR"))"
                        ;;
                esac
                if daemon_status_as "$LEAVER" >/dev/null 2>&1; then
                    fail "$item: $LEAVER was served in a new session after the leave"
                    leave_ok=0
                fi
                if ! wait_ready "$PERSON" 5; then
                    fail "$item: the service stopped answering $PERSON during the refusals; they are not evidence"
                    leave_ok=0
                fi
            fi
        fi
        # Always put the account back, and fail if that does not work.
        if sh "$SERVICE_SCRIPT" --apply join --user "$LEAVER" >"$TMP/join.out" 2>&1; then
            REJOIN_PENDING=0
            if ! wait_ready "$PERSON" 30; then
                fail "$item: the service does not answer $PERSON after $LEAVER joined again"
                leave_ok=0
            elif ! wait_ready "$LEAVER" 30; then
                fail "$item: $LEAVER cannot connect after joining again"
                leave_ok=0
            else
                echo "       ($LEAVER was joined again and connects; log out and in for the group to apply to open sessions)"
            fi
        else
            fail "$item: the join that puts $LEAVER back failed: $(tail -n 1 "$TMP/join.out"); run 'reyin-service --apply join --user $LEAVER' yourself"
            leave_ok=0
        fi
        if [ "$leave_ok" -eq 1 ]; then
            pass "$item: $LEAVER is refused after the leave (new session and, where shown, with the old group), $PERSON keeps being served, and the rejoin works"
        fi
    fi
fi

# ---- receipts (not gates) ------------------------------------------------------------------

if command -v systemd-analyze >/dev/null 2>&1; then
    echo "-- systemd-analyze verify (receipt) --"
    systemd-analyze verify "/etc/systemd/system/$UNIT" 2>&1 | sed 's/^/   /'
    echo "-- systemd-analyze security (receipt: the number is recorded, not a gate) --"
    systemd-analyze security "$UNIT" --no-pager 2>&1 | tail -n 3 | sed 's/^/   /'
fi

# ---- steps only a person can do ----------------------------------------------------------

manual "lab::ancestor_owned_by_other_user_refused: make a control directory whose parent is owned by a second ordinary user, point a scratch policy at it, start the daemon by hand as $ACCOUNT, expect a refusal naming the control directory"
manual "lab::control_group_chown_with_a_foreign_group: give $CONTROL_DIR another group, restart, expect the daemon to refuse to start; restore with systemd-tmpfiles --create"
manual "USB printing as $ACCOUNT: a named USB printer prints a test label from the person's session (record model and result)"
manual "Bluetooth printing as $ACCOUNT: BlueZ over the system bus needs a bus policy for the account; record the policy used and the result (hardware-pending)"
manual "reboot persistence: after a reboot the unit is active, $CONTROL_DIR is recreated 0750 $ACCOUNT:$GROUP by systemd-tmpfiles, and a person can connect"
manual "install, migrate and uninstall on this machine: record the dry run output first, then the applied run; install with --no-start before migrate; after uninstall the account and the groups remain unless --purge"
manual "T142-S2 stays open: a program running as an allowed person can read the group-readable token and call the control API; this is documented, not tested, and not accepted"

echo "== done: $FAILS failed, $SKIPS skipped =="
if [ "$SKIPS" -ne 0 ]; then
    echo "skipped items did not run and are not evidence: the record is complete only with none skipped"
fi
[ "$FAILS" -eq 0 ]
