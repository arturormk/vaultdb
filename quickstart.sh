#!/usr/bin/env bash
# Build the `vaultdb` binary and, for a release build, offer to install it,
# or build a Linux package of it.
#
#   ./quickstart.sh debug     # target/debug/vaultdb, for development
#   ./quickstart.sh release   # target/release/vaultdb, then offer to install it
#   ./quickstart.sh deb       # target/debian/vaultdb_<version>-1_<arch>.deb
#   ./quickstart.sh rpm       # target/generate-rpm/vaultdb-<version>-1.<arch>.rpm
#
# The install copies the binary into $INSTALL_DIR: by default ~/.cargo/bin if
# it exists, otherwise ~/.local/bin. Override it with INSTALL_DIR=/some/dir.
#
# The packages need cargo-deb or cargo-generate-rpm; the script offers to
# install the one that is missing. A package requires the glibc of the machine
# that built it, or newer.
set -euo pipefail

usage() {
    echo "usage: $0 debug|release|deb|rpm" >&2
    exit 2
}

[[ $# -eq 1 ]] || usage
mode=$1
case $mode in
    debug) profile=debug flags=() ;;
    release) profile=release flags=(--release) ;;
    # The packages hold a release build without symbols (the `dist` profile).
    deb | rpm) profile=dist flags=(--profile dist) ;;
    -h | --help)
        sed -n '2,16s/^# \{0,1\}//p' "$0"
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

# The packaging tool, before the long build.
case $mode in
    deb) tool=cargo-deb ;;
    rpm) tool=cargo-generate-rpm ;;
    *) tool= ;;
esac
if [[ -n $tool ]] && ! command -v "$tool" >/dev/null; then
    if [[ ! -t 0 ]]; then
        echo "error: $tool not found. Install it with: cargo install --locked $tool" >&2
        exit 1
    fi
    read -r -p "$tool is needed to build the package. Install it with cargo? [y/N] " answer
    case $answer in
        [yY] | [yY][eE][sS]) cargo install --locked "$tool" ;;
        *)
            echo "Not building. Install it with: cargo install --locked $tool" >&2
            exit 1
            ;;
    esac
fi

echo "==> Building vaultdb ($profile)"
cargo build "${flags[@]}" -p vaultdb-cli
bin=$PWD/target/$profile/vaultdb
echo "==> Built $("$bin" --version): $bin"

if [[ $mode == deb ]]; then
    echo "==> Packaging"
    pkg=$(cargo deb -p vaultdb-cli --profile dist --no-build | tail -n1)
    echo "==> Built $pkg"
    echo
    echo "Install it:  sudo apt install $pkg"
    exit 0
fi
if [[ $mode == rpm ]]; then
    echo "==> Packaging"
    version=$("$bin" --version | awk '{print $2}')
    cargo generate-rpm -p crates/vaultdb-cli --profile dist
    pkg=$PWD/target/generate-rpm/vaultdb-$version-1.$(uname -m).rpm
    echo "==> Built $pkg"
    echo
    echo "Install it:  sudo dnf install $pkg"
    exit 0
fi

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
