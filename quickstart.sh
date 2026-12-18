#!/usr/bin/env bash
# Build the `vaultdb` binary and, for a release build, offer to install it.
#
#   ./quickstart.sh debug     # target/debug/vaultdb, for development
#   ./quickstart.sh release   # target/release/vaultdb, then offer to install it
#
# The install copies the binary into $INSTALL_DIR: by default ~/.cargo/bin if
# it exists, otherwise ~/.local/bin. Override it with INSTALL_DIR=/some/dir.
set -euo pipefail

usage() {
    echo "usage: $0 debug|release" >&2
    exit 2
}

[[ $# -eq 1 ]] || usage
profile=$1
case $profile in
    debug) flags=() ;;
    release) flags=(--release) ;;
    -h | --help)
        sed -n '2,8s/^# \{0,1\}//p' "$0"
        exit 0
        ;;
    *) usage ;;
esac

# Run from the repository root, wherever the script is called from.
cd "$(dirname "$(readlink -f "$0")")"

# Rust 1.91 or newer (the workspace's rust-version).
if ! command -v cargo >/dev/null; then
    echo "error: cargo not found. Install Rust from https://rustup.rs" >&2
    exit 1
fi
need=1.91
have=$(rustc --version | awk '{print $2}')
if [[ $(printf '%s\n%s\n' "$need" "$have" | sort -V | head -n1) != "$need" ]]; then
    echo "error: Rust $need or newer is needed, found $have (try: rustup update)" >&2
    exit 1
fi

echo "==> Building vaultdb ($profile)"
cargo build "${flags[@]}" -p vaultdb-cli
bin=$PWD/target/$profile/vaultdb
echo "==> Built $("$bin" --version): $bin"

if [[ $profile != release ]]; then
    echo
    echo "Try it:  $bin -C /path/to/vault info"
    exit 0
fi

# Offer to install.
if [[ -n ${INSTALL_DIR:-} ]]; then
    dir=$INSTALL_DIR
elif [[ -d $HOME/.cargo/bin ]]; then
    dir=$HOME/.cargo/bin
else
    dir=$HOME/.local/bin
fi

if [[ ! -t 0 ]]; then
    echo "Not installing (no terminal to ask). To install: install -m 755 $bin $dir/vaultdb"
    exit 0
fi

echo
current=$(command -v vaultdb || true)
if [[ -n $current ]]; then
    echo "Installed now: $current ($("$current" --version 2>/dev/null || echo 'version unknown'))"
fi
read -r -p "Install vaultdb into $dir? [y/N] " answer
case $answer in
    [yY] | [yY][eE][sS]) ;;
    *)
        echo "Not installed. Run it as: $bin"
        exit 0
        ;;
esac

mkdir -p "$dir"
# Copy to a temp name and rename, so a running `vaultdb serve` keeps its old
# binary and never sees a half-written file.
install -m 755 "$bin" "$dir/.vaultdb.new"
mv -f "$dir/.vaultdb.new" "$dir/vaultdb"
echo "==> Installed $dir/vaultdb"

case ":$PATH:" in
    *":$dir:"*)
        found=$(command -v vaultdb)
        if [[ $found != "$dir/vaultdb" ]]; then
            echo "warning: 'vaultdb' on your PATH is $found, which comes before $dir" >&2
        fi
        ;;
    *) echo "note: $dir is not on your PATH. Add it, e.g.: export PATH=\"$dir:\$PATH\"" ;;
esac
echo "A running 'vaultdb serve' keeps the old version until you restart it."
echo
echo "Try it:  vaultdb -C /path/to/vault info"
