# Justfile for the Fervid project
#
# Uses the system default shell.
# On Windows, prefer WSL or Git Bash for compatibility.

# Show available commands with descriptions
default:
    @just --list --unsorted

# --- Rust Workspace ---

# Build non-Farm Rust crates in dev mode
build:
    cargo build --workspace --exclude farm_plugin_vue_fervid

# Build non-Farm Rust crates in release mode
build-release:
    cargo build --workspace --exclude farm_plugin_vue_fervid --release

# Run non-Farm tests across workspace and targets
test:
    cargo test --workspace --all-targets --exclude farm_plugin_vue_fervid

# Run Clippy on all targets and deny warnings
lint:
    cargo clippy --workspace --all-targets --exclude farm_plugin_vue_fervid -- -D warnings

# Format all Rust code
fmt:
    cargo fmt --all

# Check formatting without modifying files
fmt-check:
    cargo fmt --all -- --check

# Remove target and build artifacts
clean:
    cargo clean

# Compile an arbitrary Vue SFC
run input *args:
    @cargo run --quiet -p fervid -- {{quote(input)}} {{args}}

# Run formatting, lint, tests and spell checks together
check-all: fmt-check lint test spell

# --- WASM Playground ---

# Build WebAssembly bindings and the playground
wasm-build:
    cd {{justfile_directory()}}/crates/fervid_napi && \
    pnpm build:wasm && \
    pnpm napi create-npm-dirs && \
    mkdir -p artifacts && \
    cp *.wasm artifacts/ && \
    pnpm artifacts
    pnpm --dir {{justfile_directory()}}/node/playground build

# Run the WASM playground with Farm's dev server
wasm-serve:
    pnpm --prefix node/playground dev

# Preview the built WASM playground
wasm-start:
    pnpm --prefix node/playground start

# --- NAPI (crates/fervid_napi) ---

# Dev build for NAPI bindings using PNPM
napi-build:
    cd {{justfile_directory()}}/crates/fervid_napi && pnpm build:debug

# Release build for NAPI bindings using PNPM
napi-build-release:
    cd {{justfile_directory()}}/crates/fervid_napi && pnpm build

# Run tests for the NAPI bindings
napi-test:
    cd {{justfile_directory()}}/crates/fervid_napi && pnpm test

# Bump `@fervid/napi` version and stage a commit. `new_version` is a parameter of `pnpm version`
napi-version new_version:
    cd {{justfile_directory()}}/crates/fervid_napi && \
    pnpm version {{new_version}} --no-git-tag-version && \
    git add package.json

# Commit staged NAPI changes from `napi-version` with a message which would trigger CI release
napi-publish-commit:
    cd {{justfile_directory()}}/crates/fervid_napi && \
    VERSION=$(node -p "require('./package.json').version") && \
    git commit -m "@fervid/napi@$VERSION"

# --- Crates ---

# Bump the Rust crates that share `fervid`'s version and stage the result, e.g. `just crates-version 0.3.0`
crates-version new_version:
    #!/usr/bin/env bash
    set -euo pipefail
    cd {{justfile_directory()}}
    new={{quote(new_version)}}
    old=$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/fervid/Cargo.toml)
    # Package versions, then requirements on sibling crates (`*` stays)
    sed -i -E \
        -e "s/^version = \"${old//./\\.}\"\$/version = \"$new\"/" \
        -e "s/^(fervid[a-z_]* *= *\{.*version *= *\")[0-9][^\"]*\"/\1$new\"/" \
        crates/*/Cargo.toml
    cargo update --workspace --quiet
    git add -- crates/*/Cargo.toml Cargo.lock

# --- Other ---

# Run spell check across the project using cspell
spell:
    npx --yes cspell "**" --gitignore
