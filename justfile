help:
    @just --list

update-rust-deps:
    cargo upgrade
    cargo update
    nix fmt

update-rust-deps-full:
    cargo upgrade --incompatible
    cargo update
    nix fmt

test:
    cargo nextest run --all-features --no-tests=pass

format:
    nix fmt -- -c

lint:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

lint-fix:
    cargo clippy --workspace --all-targets --all-features --fix -- -D warnings

check: format lint test
