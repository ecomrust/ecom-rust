#!/usr/bin/env bash
# Install the pinned cargo-nextest binary after checking the published SHA-256.
set -euo pipefail

version="0.9.154"
archive="cargo-nextest-${version}-x86_64-unknown-linux-gnu.tar.gz"
digest="4168dffaa1d41dd9490c7027e4f59fe654d0a139cebcc96bf418d42c7c4b0e31"
url="https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-${version}/${archive}"

tmpdir="$(mktemp -d)"
trap 'rm -rf "$tmpdir"' EXIT

curl -fsSL "$url" -o "$tmpdir/$archive"
printf '%s  %s\n' "$digest" "$tmpdir/$archive" | sha256sum -c -

mkdir -p "${HOME}/.cargo/bin"
tar zxf "$tmpdir/$archive" -C "${HOME}/.cargo/bin"
echo "${HOME}/.cargo/bin" >> "${GITHUB_PATH:-/dev/null}"
"${HOME}/.cargo/bin/cargo-nextest" nextest --version
