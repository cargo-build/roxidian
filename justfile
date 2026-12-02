default:
    @just --list

build:
    cargo build

build-release:
    cargo build --release

check:
    cargo check --workspace

test:
    cargo test

run *args:
    cargo run -p roxidian -- {{args}}

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all --check

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

package: build-release
    python3 scripts/package-release.py

install: build-release
    python3 scripts/package-release.py --install

gate: fmt-check clippy test
