#!/bin/sh
# Installs the `matara` command from the latest GitHub release of arig-si/matara-cli.
#
#   curl -fsSL https://raw.githubusercontent.com/arig-si/matara-cli/main/install.sh | sh
#
# MATARA_INSTALL_DIR   where to put the binary (default: ~/.local/bin)
# MATARA_VERSION       a version to install instead of the latest, e.g. 0.1.0 (a leading v is fine)
#
# Downloads the tarball for this OS and CPU, checks it against the release's SHA256SUMS and copies the binary.
# Needs curl or wget, tar, and sha256sum or shasum. Never uses sudo.
set -eu

repo=arig-si/matara-cli
base=https://github.com/$repo/releases

say() { printf '%s\n' "$*" >&2; }
die() { say "install.sh: $*"; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

fetch() { # url dest
  if have curl; then curl -fsSL -o "$2" "$1"
  elif have wget; then wget -q -O "$2" "$1"
  else die "needs curl or wget"; fi
}

# --- platform
os=$(uname -s)
cpu=$(uname -m)
case "$os" in
  Linux) os_part=unknown-linux-musl ;;
  Darwin)
    os_part=apple-darwin
    # a shell running under Rosetta reports x86_64 on an Apple silicon Mac
    if [ "$cpu" = x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" = 1 ]; then cpu=arm64; fi
    ;;
  *) die "unsupported OS: $os (Linux and macOS only)" ;;
esac
case "$cpu" in
  x86_64 | amd64) cpu_part=x86_64 ;;
  aarch64 | arm64) cpu_part=aarch64 ;;
  *) die "unsupported CPU: $cpu" ;;
esac
target=$cpu_part-$os_part

# --- version
version=${MATARA_VERSION:-}
if [ -z "$version" ]; then
  if have curl; then
    url=$(curl -fsSL -o /dev/null -w '%{url_effective}' "$base/latest") || die "cannot reach $base/latest"
  else
    url=$(wget -q -O /dev/null --server-response "$base/latest" 2>&1 | sed -n 's/^ *Location: *//p' | tail -n 1)
  fi
  version=${url##*/}
fi
version=${version#v}
case "$version" in
  "" | latest | *[!0-9A-Za-z.+-]*) die "cannot work out the latest version (is the repository public and does it have a release?)" ;;
esac

name=matara-$version-$target
dir=${MATARA_INSTALL_DIR:-$HOME/.local/bin}

# --- download and verify
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
say "downloading $name.tar.gz"
fetch "$base/download/v$version/$name.tar.gz" "$tmp/$name.tar.gz" || die "no download for $target at v$version"
fetch "$base/download/v$version/SHA256SUMS" "$tmp/SHA256SUMS" || die "cannot download SHA256SUMS"

want=$(awk -v f="$name.tar.gz" '$2 == f || $2 == "*" f { print $1 }' "$tmp/SHA256SUMS")
[ -n "$want" ] || die "SHA256SUMS has no entry for $name.tar.gz"
if have sha256sum; then got=$(sha256sum "$tmp/$name.tar.gz" | awk '{ print $1 }')
elif have shasum; then got=$(shasum -a 256 "$tmp/$name.tar.gz" | awk '{ print $1 }')
else die "needs sha256sum or shasum to verify the download"; fi
[ "$got" = "$want" ] || die "checksum mismatch for $name.tar.gz (expected $want, got $got)"

# --- install
tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
[ -f "$tmp/$name/matara" ] || die "the tarball has no $name/matara"
mkdir -p "$dir"
cp "$tmp/$name/matara" "$dir/matara.new"
chmod 755 "$dir/matara.new"
mv -f "$dir/matara.new" "$dir/matara"
say "installed matara $version to $dir/matara"

case ":$PATH:" in
  *":$dir:"*) ;;
  *) say "$dir is not on your PATH. Add it, for example:"
     say "  export PATH=\"$dir:\$PATH\"" ;;
esac
