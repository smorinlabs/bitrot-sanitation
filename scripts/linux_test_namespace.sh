#!/usr/bin/env bash
# GitHub's runner can have unrelated same-UID processes that deny /proc
# access. Give tests a private process list, retaining real kernel probes.
# Only namespace setup runs as root. Drop privileges before running any
# repository code, and keep the runner's secrets out of the test environment.
set -euo pipefail
exec sudo -n /usr/bin/unshare --pid --fork --kill-child --mount-proc --propagation private \
    /usr/bin/setpriv --reuid="$(id -u)" --regid="$(id -g)" --clear-groups --no-new-privs \
    /usr/bin/env -i HOME="$HOME" USER="$(id -un)" PATH="$PATH" LANG=C.UTF-8 CI=true \
    RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" \
    CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-line-tables-only}" \
    /bin/bash -c '/usr/bin/setsid --fork --wait "$@"; exit $?' init "$@"
# Bash is PID 1 and reaps orphaned test children. setsid gives the test
# runner a process group in this namespace (the inherited group is invisible).
