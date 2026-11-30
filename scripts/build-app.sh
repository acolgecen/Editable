#!/usr/bin/env bash
set -euo pipefail

CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

cargo build --release -p editable
cargo run --release -p editable-build-tools -- icon
cargo run --release -p editable-build-tools -- bundle
