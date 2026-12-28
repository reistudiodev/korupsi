#!/usr/bin/env bash
# Kept for existing callers; builds the whole Rust workspace.
exec "$(dirname "$0")/build-rust.sh" "$@"