# brot task runner. `just all` is the local gate: format, lint, typecheck, test, bans.

default: all

all: fmt-check lint typecheck test deny no-tokio

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

lint:
    cargo clippy --workspace --all-targets --locked -- -D warnings

typecheck:
    cargo check --workspace --all-targets --locked

test *options:
    cargo nextest run --workspace --locked {{options}}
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

# R05: no async executor in the normal dependency tree.
no-tokio:
    @if cargo tree --workspace -i tokio -e normal --locked >/dev/null 2>&1; then echo "tokio found in the normal tree (R05)"; exit 1; fi

msrv:
    rustup run 1.96 cargo check --workspace --all-targets --locked

release:
    cargo build --release --locked --bin brot
