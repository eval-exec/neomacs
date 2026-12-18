#!/usr/bin/env bash
# nested-x.sh -- reproducible nested X server fixture for the EXWM/XCB spike.
#
# Starts a private X server (Xephyr when an outer X display is available,
# Xvfb otherwise) on its own display number, records the environment
# in a state directory, and exposes helpers to run commands against it.
#
# Usage:
#   nested-x.sh up [--display :N] [--geometry WxH] [--server xephyr|xvfb]
#   nested-x.sh env                    # print `export DISPLAY=... XAUTHORITY=...`
#   nested-x.sh run [--] CMD [ARG...]  # run CMD under the running fixture
#   nested-x.sh status
#   nested-x.sh down
#
# Environment:
#   NESTED_X_STATE_DIR   state/log directory (default: stable per-user/repo
#                        private directory under $XDG_RUNTIME_DIR or /tmp)
#   NESTED_X_GEOMETRY    default screen geometry (default: 1280x800)
#   NESTED_X_SERVER      force `xephyr` or `xvfb`
#
# The fixture is deliberately auth-free (`-ac`) because it is a private,
# throwaway server used by tests; it is never exposed beyond the local host.
set -euo pipefail

# Resolve state only after a command has accepted its arguments.  The default
# is stable per user/repository so separate shells address the same fixture.
STATE_DIR="${NESTED_X_STATE_DIR:-}"
default_state_dir() {
    local base="${XDG_RUNTIME_DIR:-/tmp}"
    local repo_id
    repo_id="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd | cksum | awk '{print $1}')"
    printf '%s/nested-x-%s-%s\n' "$base" "$(id -u)" "$repo_id"
}
resolve_state_dir() {
    if [[ -z "$STATE_DIR" ]]; then
        STATE_DIR="$(default_state_dir)"
    fi
    export NESTED_X_STATE_DIR="$STATE_DIR"
}
GEOMETRY="${NESTED_X_GEOMETRY:-1280x800}"
REQUESTED_DISPLAY="${NESTED_X_DISPLAY:-}"
REQUESTED_SERVER="${NESTED_X_SERVER:-}"
XPID=""
OWNED_PID=""
startup_lock_fd=""

log() { printf '[nested-x] %s\n' "$*" >&2; }
die() { printf '[nested-x] error: %s\n' "$*" >&2; exit 1; }

find_tool() {
    local name="$1"
    command -v "$name" 2>/dev/null || true
}

# Xephyr needs an outer X display to embed into. If none is present we fall
# back to a headless Xvfb server. Callers can force either with --server.
choose_server() {
    if [[ -n "$REQUESTED_SERVER" ]]; then
        case "$REQUESTED_SERVER" in
            xephyr) echo xephyr ;;
            xvfb) echo xvfb ;;
            *) die "unknown server '$REQUESTED_SERVER' (expected xephyr or xvfb)" ;;
        esac
        return
    fi
    if [[ -n "${DISPLAY:-}" ]]; then
        echo xephyr
    else
        echo xvfb
    fi
}

# Find an unused display number starting at :19.
pick_display() {
    local n
    for n in $(seq 19 99); do
        if [[ ! -e "/tmp/.X${n}-lock" && ! -e "/tmp/.X11-unix/X${n}" ]]; then
            echo ":${n}"
            return
        fi
    done
    die "no free X display number in :19..:99"
}

validate_state_dir() {
    [[ -d "$STATE_DIR" ]] || die "state directory $STATE_DIR does not exist (run 'nested-x.sh up' first)"
    [[ ! -L "$STATE_DIR" && -O "$STATE_DIR" ]] ||
        die "refusing untrusted state directory $STATE_DIR (must be owned by $USER and not a symlink)"
    local mode
    mode="$(stat -c '%a' "$STATE_DIR" 2>/dev/null || true)"
    [[ "$mode" == "700" ]] ||
        die "refusing state directory $STATE_DIR with mode ${mode:-unknown} (expected 700)"
}

init_state_dir() {
    if [[ ! -e "$STATE_DIR" ]]; then
        mkdir -p "$(dirname "$STATE_DIR")"
        (umask 077; mkdir "$STATE_DIR")
    fi
    validate_state_dir
}

# Kernel-released startup lock; a SIGKILL'd startup cannot leave a stale lock.
acquire_startup_lock() {
    local lock="$STATE_DIR/start.lock"
    exec {startup_lock_fd}>"$lock"
    if ! flock -n "$startup_lock_fd"; then
        exec {startup_lock_fd}>&-
        die "another nested-x startup owns $lock"
    fi
}

# Serialize teardown with `up`: wait for an in-progress startup instead of
# racing its state publication.
acquire_startup_lock_blocking() {
    local lock="$STATE_DIR/start.lock"
    exec {startup_lock_fd}>"$lock"
    flock "$startup_lock_fd"
}

release_startup_lock() {
    if [[ -n "${startup_lock_fd:-}" ]]; then
        flock -u "$startup_lock_fd" 2>/dev/null || true
        exec {startup_lock_fd}>&-
        startup_lock_fd=""
    fi
}

# Start-time identity of a live process (field 22 of /proc/PID/stat), used to
# reject a reused PID.  Prints nothing when the process is gone or unreadable.
process_start_time() {
    local pid="$1" stat rest
    [[ -r "/proc/$pid/stat" ]] || return 1
    stat="$(cat "/proc/$pid/stat" 2>/dev/null)" || return 1
    rest="${stat##*) }"
    # After the comm field, the remaining fields start at field 3 (state);
    # starttime is field 22, i.e. the 20th field of the remainder.  The 19
    # `_` placeholders below place `current` at that 20th field.  POSIX
    # parameter expansion avoids spawning awk/tr from a library function.
    read -r _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ current _ <<<"$rest"
    [[ -n "${current:-}" ]] || return 1
    printf '%s\n' "$current"
}

save_env() {
    init_state_dir
    umask 077
    printf '%s\n' "$DISPLAY" > "$STATE_DIR/display"
    printf '%s\n' "$SERVER_KIND" > "$STATE_DIR/server"
    printf '%s\n' "$XPID" > "$STATE_DIR/pid"
    process_start_time "$XPID" > "$STATE_DIR/starttime" 2>/dev/null || true
    cat > "$STATE_DIR/env" <<EOF
export DISPLAY='$DISPLAY'
EOF
}

load_state() {
    validate_state_dir
    [[ -f "$STATE_DIR/display" && ! -L "$STATE_DIR/display" ]] ||
        die "no fixture state in $STATE_DIR (run 'nested-x.sh up' first)"
    IFS= read -r DISPLAY < "$STATE_DIR/display"
    if [[ -f "$STATE_DIR/pid" && ! -L "$STATE_DIR/pid" ]]; then
        XPID="$(cat "$STATE_DIR/pid")"
    else
        XPID=""
    fi
    if [[ -f "$STATE_DIR/starttime" && ! -L "$STATE_DIR/starttime" ]]; then
        XSTARTTIME="$(cat "$STATE_DIR/starttime")"
    else
        XSTARTTIME=""
    fi
}

running() {
    [[ -n "${XPID:-}" ]] || return 1
    kill -0 "$XPID" 2>/dev/null || return 1
    # Reject a PID that was reused by a different process.  A saved state
    # without a start time (older fixture) still accepts a live PID.
    if [[ -n "${XSTARTTIME:-}" ]]; then
        local current
        current="$(process_start_time "$XPID")" || return 1
        [[ "$current" == "$XSTARTTIME" ]] || return 1
    fi
    return 0
}

require_running() {
    load_state
    running || die "no running fixture in $STATE_DIR (recorded pid ${XPID:-?} is gone)"
}

display_in_use() {
    local display="$1"
    local number="${display#:}"
    number="${number%%.*}"
    [[ -e "/tmp/.X${number}-lock" || -e "/tmp/.X11-unix/X${number}" ]]
}

cleanup_startup_resources() {
    release_startup_lock
    # Only terminate a server this invocation spawned; a second `up` that
    # refuses to replace a running fixture must leave that fixture alive.
    if [[ -n "${OWNED_PID:-}" ]] && kill -0 "$OWNED_PID" 2>/dev/null; then
        kill "$OWNED_PID" 2>/dev/null || true
        sleep 0.2
        kill -9 "$OWNED_PID" 2>/dev/null || true
    fi
}
handle_startup_signal() {
    cleanup_startup_resources
    trap - EXIT INT TERM
    exit 130
}

cmd_up() {
    local display="$REQUESTED_DISPLAY" geometry="$GEOMETRY" server
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --display) display="$2"; shift 2 ;;
            --geometry) geometry="$2"; shift 2 ;;
            --server) REQUESTED_SERVER="$2"; shift 2 ;;
            -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
            *) die "unknown argument: $1" ;;
        esac
    done
    geometry="${geometry%x*}"x"${geometry#*x}"
    server="$(choose_server)"

    resolve_state_dir
    [[ ! -L "$STATE_DIR" && ( ! -e "$STATE_DIR" || -O "$STATE_DIR" ) ]] ||
        die "refusing untrusted state directory $STATE_DIR (must be owned by $USER and not a symlink)"
    init_state_dir
    acquire_startup_lock
    trap 'cleanup_startup_resources' EXIT
    trap 'handle_startup_signal' INT TERM
    if [[ -f "$STATE_DIR/pid" && ! -L "$STATE_DIR/pid" ]]; then
        XPID="$(cat "$STATE_DIR/pid")"
        if [[ -f "$STATE_DIR/starttime" && ! -L "$STATE_DIR/starttime" ]]; then
            XSTARTTIME="$(cat "$STATE_DIR/starttime")"
        fi
        if running; then
            die "fixture already running (pid $XPID); run 'nested-x.sh down' first"
        fi
        XPID=""
        XSTARTTIME=""
    fi

    if [[ -n "$display" ]]; then
        display_in_use "$display" && die "display $display is already in use"
    else
        display="$(pick_display)"
    fi

    local xdpyinfo; xdpyinfo="$(find_tool xdpyinfo)" || true
    [[ -n "$xdpyinfo" ]] || die "xdpyinfo not found on PATH (needed to verify the fixture)"

    local logfile="$STATE_DIR/server.log"
    case "$server" in
        xephyr)
            local xephyr; xephyr="$(find_tool Xephyr)" || true
            [[ -n "$xephyr" ]] || die "Xephyr not found on PATH"
            "$xephyr" "$display" -screen "$geometry" -resizeable -noreset -no-host-grab -ac \
                >"$logfile" 2>&1 &
            XPID=$!
            OWNED_PID=$XPID
            ;;
        xvfb)
            local xvfb; xvfb="$(find_tool Xvfb)" || true
            [[ -n "$xvfb" ]] || die "Xvfb not found on PATH"
            "$xvfb" "$display" -screen 0 "${geometry}x24" -noreset -ac \
                >"$logfile" 2>&1 &
            XPID=$!
            OWNED_PID=$XPID
            ;;
    esac

    DISPLAY="$display"
    SERVER_KIND="$server"

    # Wait for the newly launched server to accept connections. Check the
    # child before probing so an occupied display cannot masquerade as ready.
    local ready=false
    local i
    for i in $(seq 1 100); do
        if ! kill -0 "$XPID" 2>/dev/null; then
            die "$server exited during startup; see $logfile"
        fi
        if "$xdpyinfo" -display "$DISPLAY" >/dev/null 2>&1; then
            ready=true
            break
        fi
        sleep 0.1
    done
    if ! $ready || ! kill -0 "$XPID" 2>/dev/null; then
        die "$server did not become ready or exited; see $logfile"
    fi
    if ! "$xdpyinfo" -display "$DISPLAY" >/dev/null 2>&1; then
        die "$DISPLAY is not accepting connections after $server startup"
    fi

    save_env
    release_startup_lock
    trap - EXIT INT TERM
    log "started $server on $DISPLAY (pid $XPID, state $STATE_DIR)"
}

cmd_env() {
    resolve_state_dir
    require_running
    printf 'export DISPLAY=%q\nexport NESTED_X_STATE_DIR=%q\n' "$DISPLAY" "$STATE_DIR"
}

cmd_run() {
    [[ "${1:-}" == "--" ]] && shift
    [[ $# -gt 0 ]] || die "run needs a command"
    resolve_state_dir
    require_running
    log "running under $DISPLAY: $*"
    # The child must talk to the nested X server, not an inherited host
    # Wayland compositor that winit would otherwise prefer.
    exec env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET \
        DISPLAY="$DISPLAY" NESTED_X_STATE_DIR="$STATE_DIR" "$@"
}

cmd_status() {
    resolve_state_dir
    load_state || return 1
    if running; then
        printf 'running: %s on %s (pid %s)\n' "$(cat "$STATE_DIR/server" 2>/dev/null)" "$DISPLAY" "$XPID"
    else
        printf 'stale: fixture recorded on %s but pid %s is gone\n' "$DISPLAY" "$XPID"
        return 1
    fi
}

cmd_down() {
    resolve_state_dir
    if [[ ! -e "$STATE_DIR" ]]; then
        log "nothing to stop"
        return 0
    fi
    validate_state_dir
    # Hold the startup lock across reading state, stopping the server and
    # removing the state files so a concurrent `up` cannot publish a new
    # fixture whose state this `down` then deletes.
    acquire_startup_lock_blocking
    trap 'release_startup_lock' EXIT
    if [[ -f "$STATE_DIR/display" && ! -L "$STATE_DIR/display" ]]; then
        IFS= read -r DISPLAY < "$STATE_DIR/display"
        if [[ -f "$STATE_DIR/pid" && ! -L "$STATE_DIR/pid" ]]; then
            XPID="$(cat "$STATE_DIR/pid")"
        else
            XPID=""
        fi
        if [[ -f "$STATE_DIR/starttime" && ! -L "$STATE_DIR/starttime" ]]; then
            XSTARTTIME="$(cat "$STATE_DIR/starttime")"
        else
            XSTARTTIME=""
        fi
    else
        log "nothing to stop"
        return 0
    fi
    if running; then
        kill "$XPID" 2>/dev/null || true
        local i
        for i in $(seq 1 50); do
            kill -0 "$XPID" 2>/dev/null || break
            sleep 0.1
        done
        kill -9 "$XPID" 2>/dev/null || true
        log "stopped $DISPLAY (pid $XPID)"
    fi
    rm -f "$STATE_DIR/env" "$STATE_DIR/display" "$STATE_DIR/server" "$STATE_DIR/pid" "$STATE_DIR/starttime"
    release_startup_lock
    trap - EXIT
}

sub="${1:-}"; shift || true
case "$sub" in
    up) cmd_up "$@" ;;
    env) cmd_env ;;
    run) cmd_run "$@" ;;
    status) cmd_status ;;
    down) cmd_down ;;
    -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
    *) sed -n '2,30p' "$0"; exit 2 ;;
esac
