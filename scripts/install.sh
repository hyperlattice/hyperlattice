#!/bin/sh
set -eu

repo=${HYPERLATTICE_REPO:-hyperlattice/hyperlattice-cli}
version=${HYPERLATTICE_VERSION:-latest}
install_dir=${HYPERLATTICE_INSTALL_DIR:-"$HOME/.local/bin"}
release_base=${HYPERLATTICE_RELEASE_BASE:-}

system=$(uname -s)
machine=$(uname -m)

case "$system" in
    Linux) os=unknown-linux-gnu ;;
    Darwin) os=apple-darwin ;;
    *)
        echo "Unsupported system: $system. On Windows, run scripts/install.ps1 in PowerShell." >&2
        exit 1
        ;;
esac

case "$machine" in
    x86_64|amd64) arch=x86_64 ;;
    arm64|aarch64) arch=aarch64 ;;
    *)
        echo "Unsupported architecture: $machine" >&2
        exit 1
        ;;
esac

if [ "$system" = Linux ] && [ "$arch" = x86_64 ]; then
    target="x86_64-unknown-linux-musl"
else
    target="$arch-$os"
fi
asset="hyperlattice-$target.tar.gz"
checksum="$asset.sha256"

if [ -n "$release_base" ]; then
    base_url=${release_base%/}
    tag=
elif [ "$version" = latest ]; then
    base_url="https://github.com/$repo/releases/latest/download"
    tag=
else
    case "$version" in
        v*) tag=$version ;;
        *) tag="v$version" ;;
    esac
    base_url="https://github.com/$repo/releases/download/$tag"
fi

if command -v curl >/dev/null 2>&1; then
    download() { curl -fsSL --retry 3 --connect-timeout 15 -o "$2" "$1"; }
elif command -v wget >/dev/null 2>&1; then
    download() { wget -q -O "$2" "$1"; }
else
    download() { return 1; }
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

download_with_gh() {
    [ -z "$release_base" ] || return 1
    command -v gh >/dev/null 2>&1 || return 1
    if [ -n "$tag" ]; then
        gh release download "$tag" --repo "$repo" --pattern "$asset" --pattern "$checksum" --dir "$tmp" --clobber >/dev/null 2>&1
    else
        gh release download --repo "$repo" --pattern "$asset" --pattern "$checksum" --dir "$tmp" --clobber >/dev/null 2>&1
    fi
}

echo "Installing Hyperlattice for $target..."
if download_with_gh || { download "$base_url/$asset" "$tmp/$asset" && download "$base_url/$checksum" "$tmp/$checksum"; }; then
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum "$tmp/$asset" | awk '{print $1}')
    elif command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')
    else
        echo "Install sha256sum or shasum to verify the download." >&2
        exit 1
    fi
    expected=$(awk 'NR == 1 {print $1}' "$tmp/$checksum")
    if [ "$actual" != "$expected" ]; then
        echo "Checksum verification failed for $asset." >&2
        exit 1
    fi
    tar -xzf "$tmp/$asset" -C "$tmp"
    mkdir -p "$install_dir"
    cp "$tmp/hyperlattice" "$install_dir/hyperlattice"
    chmod 755 "$install_dir/hyperlattice"
else
    echo "The release download failed. For this private repository, sign in with GitHub CLI first: gh auth login. Direct downloads need curl or wget." >&2
    if ! command -v cargo >/dev/null 2>&1; then
        echo "No prebuilt release was available, and Cargo is not installed." >&2
        echo "Install Rust from https://rustup.rs/ and rerun this installer." >&2
        exit 1
    fi
    echo "No prebuilt release was available; building with Cargo instead..."
    echo "If Cargo cannot read the private repository, run: gh auth setup-git" >&2
    if [ -n "$tag" ]; then
        CARGO_NET_GIT_FETCH_WITH_CLI=true cargo install --locked --git "https://github.com/$repo.git" --tag "$tag" hyperlattice
    else
        CARGO_NET_GIT_FETCH_WITH_CLI=true cargo install --locked --git "https://github.com/$repo.git" hyperlattice
    fi
    install_dir="${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin"
fi

if ! "$install_dir/hyperlattice" --version >/dev/null 2>&1; then
    echo "The installed Hyperlattice binary could not run on this machine." >&2
    exit 1
fi

echo "Hyperlattice is installed at $install_dir/hyperlattice"
case ":$PATH:" in
    *":$install_dir:"*) ;;
    *)
        echo "Add Hyperlattice to PATH with:"
        echo "  export PATH=\"$install_dir:\$PATH\""
        echo "To keep it for new terminals, add that line to your shell profile."
        ;;
esac
echo "Run: hyperlattice"
