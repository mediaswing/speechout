#!/bin/bash
# Makes the macOS installer package for a release, in dist. Run it on a Mac with
# Apple Silicon, with the release's tag checked out:
#
#   src/scripts/package-macos.sh
#
# `speechout --package-macos` does the packaging. This builds the app for it so
# that it runs on the oldest macOS the package allows, and without the paths of
# this Mac's folders, which have your username in them and which Rust and C
# compilers otherwise put in the program.
set -euo pipefail
cd "$(dirname "$0")/../.."

if [ "$(uname -sm)" != "Darwin arm64" ]; then
  echo "This needs a Mac with Apple Silicon." >&2
  exit 1
fi
if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
  echo "There are changes that aren't committed, so this wouldn't match the release." >&2
  exit 1
fi
version=$(awk -F'"' '/^\[/ { section = $0 } section == "[package]" && /^version *=/ { print $2; exit }' Cargo.toml)
if ! git tag --points-at HEAD | grep -qxF "v$version"; then
  echo "This isn't the commit tagged v$version. Check it out first with: git checkout v$version" >&2
  exit 1
fi

export MACOSX_DEPLOYMENT_TARGET=11.0
export RUSTFLAGS="--remap-path-prefix=$HOME=/home"
export CFLAGS="-ffile-prefix-map=$HOME=/home"
export CXXFLAGS="$CFLAGS"
# Apart from other builds, which these settings would make start again.
export CARGO_TARGET_DIR="$PWD/target/macos-package"
cargo build --release --locked

pkg="dist/speechout-$version-macos-aarch64.pkg"
"$CARGO_TARGET_DIR/release/speechout" --package-macos dist

# The package is compressed, so look in the bundle it was made from.
if grep -rqaF "$HOME" dist/root; then
  rm -f "$pkg"
  echo "The app has the path of your home folder in it, so the package was deleted." >&2
  exit 1
fi

echo
shasum -a 256 "$pkg"
echo "Once the release is published, add the package to it with:"
echo "  gh release upload v$version $pkg"
