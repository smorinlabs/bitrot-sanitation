# brot task runner. `just all` is the local gate: format, lint, typecheck, test, bans.

default: all

all: fmt-check check-tool-drift lint typecheck test deny no-tokio

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

lint:
    cargo clippy --workspace --all-targets --locked -- -D warnings

typecheck:
    cargo check --workspace --all-targets --locked

[positional-arguments]
test *options:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "$(uname -s)" = "Darwin" ] && [ "$(command -v git 2>/dev/null || true)" = "/usr/bin/git" ]; then
        real_git=$(xcrun -f git 2>/dev/null || true)
        if [ -n "$real_git" ] && [ "$real_git" != "/usr/bin/git" ]; then
            export PATH="$(dirname "$real_git"):$PATH"
        fi
    fi
    cargo nextest run --workspace --locked "$@"
    cargo test --workspace --doc --locked

test-slow:
    cargo nextest run --workspace --locked --run-ignored only -E 'test(/(^|::)slow::/)'

# The `slow` class of the consolidated P05 integration binary (Linux CI runs
# it). Fails if zero tests match so a broken filter cannot silently pass.
test-slow-p05 *options:
    cargo nextest run --workspace --locked --run-ignored only --no-tests=fail {{options}} -E 'test(/(^|::)slow::/) & binary(=p05)'

test-live:
    cargo nextest run --workspace --locked --run-ignored only -E 'test(/(^|::)live::/)'

test-all:
    cargo nextest run --workspace --locked --run-ignored all
    cargo test --workspace --doc --locked

deny:
    cargo deny --all-features check bans

# mise.toml, the Flox environment, and the versions pinned in CI must agree.
check-tool-drift:
    python3 -B -m unittest discover -s scripts -p 'test_tool_drift.py'
    python3 -B scripts/check_tool_drift.py

# R05: no async executor in the normal dependency tree.
no-tokio:
    @if cargo tree --workspace -i tokio -e normal --locked >/dev/null 2>&1; then echo "tokio found in the normal tree (R05)"; exit 1; fi

msrv:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v rustc >/dev/null 2>&1 && rustc --version | grep -qE '^rustc 1\.96(\.| )'; then
        cargo check --workspace --all-targets --locked
    else
        command -v rustup >/dev/null 2>&1 || { echo "Missing prerequisite: rustup (https://rustup.rs)" >&2; exit 1; }
        tc=$(rustup toolchain list | awk '/^1\.96(\.0)?(-|$)/ {print $1; exit}')
        if [ -z "$tc" ]; then
            echo "Missing Rust 1.96 toolchain; run: rustup toolchain install 1.96" >&2
            exit 1
        fi
        rustup run "$tc" cargo check --workspace --all-targets --locked
    fi

# Run the OS-appropriate CI nextest + doctest suite (optional shard: integration|p05 on Linux; integration|p05|unit on macOS)
test-ci shard="":
    #!/usr/bin/env bash
    set -euo pipefail
    command -v cargo-nextest >/dev/null 2>&1 || cargo nextest --version >/dev/null 2>&1 || { echo "Missing prerequisite: cargo-nextest 0.9.146 (cargo install cargo-nextest --locked)" >&2; exit 1; }
    if [ "$(uname -s)" = "Darwin" ] && [ "$(command -v git 2>/dev/null || true)" = "/usr/bin/git" ]; then
        real_git=$(xcrun -f git 2>/dev/null || true)
        if [ -n "$real_git" ] && [ "$real_git" != "/usr/bin/git" ]; then
            export PATH="$(dirname "$real_git"):$PATH"
        fi
    fi
    shard="{{shard}}"
    case "$(uname -s)" in
        Linux)
            if [ "$shard" = "p05" ]; then
                cargo nextest run --workspace --locked --profile ci --run-ignored all --no-tests=fail --test p05 \
                    -E 'not test(/(^|::)live::/)'
            elif [ "$shard" = "integration" ]; then
                cargo nextest run --workspace --locked --profile ci --no-tests=fail --lib --bins --test integration --test hook_evals
                cargo test --workspace --doc --locked
            elif [ -z "$shard" ]; then
                cargo nextest run --workspace --locked --profile ci --run-ignored all --no-tests=fail \
                    -E 'not test(/(^|::)(slow|live)::/) | (test(/(^|::)slow::/) & binary(=p05))'
                cargo test --workspace --doc --locked
            else
                echo "Unknown Linux test shard: $shard (expected integration or p05)" >&2
                exit 2
            fi
            ;;
        Darwin)
            if [ "$shard" = "integration" ]; then
                cargo nextest run --workspace --locked --profile ci --test-threads 8 --no-tests=fail --test integration --test hook_evals \
                    -E 'not binary(=hook_evals) | not test(/^hook_evals::eval_layer_b_[a-d]/)'
                cargo test --workspace --doc --locked
            elif [ "$shard" = "p05" ]; then
                cargo nextest run --workspace --locked --profile ci --test-threads 8 --no-tests=fail --test p05
            elif [ "$shard" = "unit" ]; then
                cargo nextest run --workspace --locked --profile ci --test-threads 8 --no-tests=fail --lib --bins --test hook_evals \
                    -E 'not binary(=hook_evals) | test(/^hook_evals::eval_layer_b_[a-d]/)'
            elif [ -z "$shard" ]; then
                cargo nextest run --workspace --locked --profile ci --test-threads 8 --no-tests=fail --test integration --test hook_evals \
                    -E 'not binary(=hook_evals) | not test(/^hook_evals::eval_layer_b_[a-d]/)'
                cargo test --workspace --doc --locked
                cargo nextest run --workspace --locked --profile ci --test-threads 8 --no-tests=fail --test p05
                cargo nextest run --workspace --locked --profile ci --test-threads 8 --no-tests=fail --lib --bins --test hook_evals \
                    -E 'not binary(=hook_evals) | test(/^hook_evals::eval_layer_b_[a-d]/)'
            else
                echo "Unknown macOS test shard: $shard (expected integration, p05, or unit)" >&2
                exit 2
            fi
            ;;
        *)
            echo "Unsupported OS for test-ci: $(uname -s)" >&2
            exit 1
            ;;
    esac

# V7: verify binary links no system libsqlite3.
check-no-sqlite bin="target/debug/brot":
    #!/usr/bin/env bash
    set -euo pipefail
    bin_path="{{bin}}"
    if [ ! -x "$bin_path" ]; then
        echo "Missing binary: $bin_path (run 'just test' or 'cargo build --locked --bin brot' first)" >&2
        exit 1
    fi
    case "$(uname -s)" in
        Darwin)
            command -v otool >/dev/null 2>&1 || { echo "Missing prerequisite: otool" >&2; exit 1; }
            links=$(otool -L "$bin_path")
            ;;
        Linux)
            command -v ldd >/dev/null 2>&1 || { echo "Missing prerequisite: ldd" >&2; exit 1; }
            links=$(ldd "$bin_path")
            ;;
        *)
            echo "Unsupported OS for check-no-sqlite: $(uname -s)" >&2
            exit 1
            ;;
    esac
    echo "$links"
    if grep -q libsqlite3 <<< "$links"; then
        echo "brot links a system libsqlite3 (V7)" >&2
        exit 1
    fi
    "$bin_path" --version

# Run local CI parity checks for the current OS (override via LOCAL_CI_OS_OVERRIDE=Linux|Darwin; pass --dry-run to preview)
[group('workflow')]
[positional-arguments]
ci-local *args:
    #!/usr/bin/env bash
    set -euo pipefail
    dry_run=0
    for arg in "$@"; do
        case "$arg" in
            --dry-run) dry_run=1 ;;
            *) echo "Unknown option for ci-local: $arg (supported: --dry-run)" >&2; exit 2 ;;
        esac
    done
    raw_os="${LOCAL_CI_OS_OVERRIDE:-$(uname -s)}"
    case "$raw_os" in
        Darwin|darwin|macOS|macos) target_os="macos" ;;
        Linux|linux)               target_os="linux" ;;
        *) echo "Unsupported OS for ci-local: ${raw_os}" >&2; exit 1 ;;
    esac
    if [ "$dry_run" -eq 0 ]; then
        command -v cargo >/dev/null 2>&1 || { echo "Missing prerequisite: cargo (https://rustup.rs)" >&2; exit 1; }
        cargo nextest --version >/dev/null 2>&1 || { echo "Missing prerequisite: cargo-nextest 0.9.146 (cargo install cargo-nextest --locked)" >&2; exit 1; }
        if [ "$target_os" = "linux" ]; then
            cargo deny --version >/dev/null 2>&1 || { echo "Missing prerequisite: cargo-deny (cargo install cargo-deny --locked)" >&2; exit 1; }
            if ! (command -v rustc >/dev/null 2>&1 && rustc --version | grep -qE '^rustc 1\.96(\.| )'); then
                command -v rustup >/dev/null 2>&1 || { echo "Missing prerequisite: rustup (https://rustup.rs)" >&2; exit 1; }
                rustup toolchain list | grep -qE '^1\.96(\.0)?(-|$)' || { echo "Missing Rust 1.96 toolchain; run: rustup toolchain install 1.96" >&2; exit 1; }
            fi
        fi
    fi
    echo "[ci-local] target_os=${target_os}"
    if [ "$target_os" = "macos" ]; then
        echo "[ci-local] SKIP (Linux-only): fmt-check, check-tool-drift, deny, msrv (1.96)"
        steps=(
            "just lint"
            "just no-tokio"
            "just test-ci"
            "just check-no-sqlite"
        )
    else
        steps=(
            "just fmt-check"
            "just check-tool-drift"
            "just lint"
            "just deny"
            "just no-tokio"
            "just test-ci"
            "just check-no-sqlite"
            "just msrv"
        )
    fi
    for cmd in "${steps[@]}"; do
        if [ "$dry_run" -eq 1 ]; then
            echo "[dry-run] $cmd"
        else
            echo "==> $cmd"
            $cmd
        fi
    done

release:
    cargo build --release --locked --bin brot
