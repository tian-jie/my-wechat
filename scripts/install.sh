#!/bin/sh

set -eu

repository="tian-jie/my-wechat"
asset="wxarchive-macos-arm64"
version="${WXARCHIVE_VERSION:-latest}"
install_dir="${WXARCHIVE_INSTALL_DIR:-/usr/local/bin}"

if [ "$(uname -s)" != "Darwin" ] || [ "$(uname -m)" != "arm64" ]; then
  echo "wxarchive currently supports macOS on Apple Silicon (arm64) only." >&2
  exit 1
fi

for command_name in curl shasum; do
  if ! command -v "$command_name" >/dev/null 2>&1; then
    echo "Required command not found: $command_name" >&2
    exit 1
  fi
done

if [ "$version" = "latest" ]; then
  download_base="https://github.com/$repository/releases/latest/download"
else
  download_base="https://github.com/$repository/releases/download/$version"
fi

tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/wxarchive-install.XXXXXX")"
trap 'rm -rf "$tmp_dir"' EXIT HUP INT TERM

echo "Downloading wxarchive ($version)..."
curl --http1.1 --retry 3 --retry-delay 1 --fail --location --silent --show-error \
  "$download_base/$asset" --output "$tmp_dir/$asset"
curl --http1.1 --retry 3 --retry-delay 1 --fail --location --silent --show-error \
  "$download_base/$asset.sha256" --output "$tmp_dir/$asset.sha256"

echo "Verifying checksum..."
expected_checksum="$(awk 'NR == 1 { print $1 }' "$tmp_dir/$asset.sha256")"
actual_checksum="$(shasum -a 256 "$tmp_dir/$asset" | awk '{ print $1 }')"
if [ -z "$expected_checksum" ] || [ "$actual_checksum" != "$expected_checksum" ]; then
  echo "Checksum verification failed; the downloaded executable was not installed." >&2
  exit 1
fi

chmod 755 "$tmp_dir/$asset"

target="$install_dir/wxarchive"
if mkdir -p "$install_dir" 2>/dev/null &&
  { [ ! -e "$target" ] || [ -w "$target" ]; }; then
  install -m 755 "$tmp_dir/$asset" "$target"
else
  if ! command -v sudo >/dev/null 2>&1; then
    echo "Cannot install to $install_dir. Set WXARCHIVE_INSTALL_DIR to a writable directory." >&2
    exit 1
  fi
  sudo mkdir -p "$install_dir"
  sudo install -m 755 "$tmp_dir/$asset" "$target"
fi

"$target" --version
echo "Installed wxarchive to $target"
