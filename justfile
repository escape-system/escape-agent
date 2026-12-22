# Canonical developer & agent verification gates for escape-agent.
# Preserves nightly toolchain, resolver = "3", and .cargo/config.toml x86-64-v2 pin.

set shell := ["bash", "-euo", "pipefail", "-c"]

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all --check

clippy:
    cargo clippy --locked --workspace --all-targets -- -D warnings

clippy-strict:
    cargo clippy --locked --workspace --lib --bins -- -D warnings -D clippy::unwrap_used

test:
    @if command -v cargo-nextest >/dev/null 2>&1; then \
        cargo nextest run --locked --workspace; \
        cargo test --locked --workspace --doc; \
    else \
        cargo test --locked --workspace --no-fail-fast; \
    fi

check: fmt-check clippy test

win-check:
    cargo check --target x86_64-pc-windows-gnu --workspace --all-targets
    cargo clippy --target x86_64-pc-windows-gnu --workspace --all-targets -- -D warnings

audit:
    @degraded=0; \
    if command -v cargo-deny >/dev/null 2>&1; then cargo deny check; else echo "DEGRADED: cargo-deny not installed"; degraded=1; fi; \
    if command -v cargo-audit >/dev/null 2>&1; then cargo audit; else echo "DEGRADED: cargo-audit not installed"; degraded=1; fi; \
    if command -v cargo-machete >/dev/null 2>&1; then cargo machete; else echo "DEGRADED: cargo-machete not installed"; degraded=1; fi; \
    exit $degraded

doctor:
    cargo run -p escape-cli -- doctor

clean-analyze:
    cargo run -p escape-cli -- clean --analyze

bench-rss:
    cargo build --release -p escape-cli -p escape-testkit --bin oc-bench
    ./target/release/oc-bench -- idle-rss
