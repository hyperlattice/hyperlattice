#!/bin/sh
set -eu

repo=${HYPERLATTICE_REPO:-hyperlattice/hyperlattice-cli}
version=${HYPERLATTICE_VERSION:-latest}
install_dir=${HYPERLATTICE_INSTALL_DIR:-"$HOME/.local/bin"}
release_base=${HYPERLATTICE_RELEASE_BASE:-}
update_path=1
if [ "${HYPERLATTICE_NO_PATH:-0}" != 0 ]; then
    update_path=0
fi

usage() {
    cat <<'EOF'
Usage: install.sh [OPTIONS]

Options:
  --version VERSION       Install a release tag or version (default: latest)
  --install-dir DIR       Install into DIR (default: ~/.local/bin)
  --repo OWNER/REPO       Download releases from another repository
  --release-base URL      Download release assets directly from URL
  --no-path               Do not change shell PATH configuration
  -h, --help              Show this help

Environment variables with the same names as in README.md are also supported.
EOF
}

need_value() {
    if [ "$#" -lt 2 ]; then
        echo "$1 requires a value" >&2
        exit 2
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version)
            need_value "$@"
            version=$2
            shift 2
            ;;
        --version=*)
            version=${1#*=}
            shift
            ;;
        --install-dir)
            need_value "$@"
            install_dir=$2
            shift 2
            ;;
        --install-dir=*)
            install_dir=${1#*=}
            shift
            ;;
        --repo)
            need_value "$@"
            repo=$2
            shift 2
            ;;
        --repo=*)
            repo=${1#*=}
            shift
            ;;
        --release-base)
            need_value "$@"
            release_base=$2
            shift 2
            ;;
        --release-base=*)
            release_base=${1#*=}
            shift
            ;;
        --no-path)
            update_path=0
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ -z "$version" ] || [ -z "$install_dir" ] || [ -z "$repo" ]; then
    echo "Version, install directory, and repository must not be empty." >&2
    exit 2
fi

system=$(uname -s)
machine=$(uname -m)

case "$system" in
    Linux) os=unknown-linux-musl ;;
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

target="$arch-$os"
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


pick_profile() {
    case "$system:${SHELL:-}" in
        Darwin:*/zsh) printf '%s\n' "$HOME/.zprofile" ;;
        Darwin:*/bash)
            for profile in "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile"; do
                if [ -e "$profile" ]; then
                    printf '%s\n' "$profile"
                    return
                fi
            done
            printf '%s\n' "$HOME/.bash_profile"
            ;;
        Linux:*/zsh) printf '%s\n' "$HOME/.zshrc" ;;
        Linux:*/bash) printf '%s\n' "$HOME/.bashrc" ;;
        *) printf '%s\n' "$HOME/.profile" ;;
    esac
}

append_path_block() {
    {
        printf '\n%s\n' "$1"
        printf '%s\n' "$3"
        printf '%s\n' "$2"
    } >>"$4"
}

rewrite_path_block() {
    tmp_profile="$tmp/profile.$$.tmp"
    HYPERLATTICE_PATH_LINE="$3" awk -v begin="$1" -v end="$2" '
        BEGIN { in_block = 0; replaced = 0 }
        $0 == begin {
            if (!replaced) {
                print begin
                print ENVIRON["HYPERLATTICE_PATH_LINE"]
                print end
                replaced = 1
            }
            in_block = 1
            next
        }
        in_block {
            if ($0 == end) in_block = 0
            next
        }
        { print }
        END { if (in_block != 0) exit 1 }
    ' "$4" >"$tmp_profile"
    cat "$tmp_profile" >"$4"
    rm -f "$tmp_profile"
}

configure_path() {
    path_action=already
    path_profile=
    case ":$PATH:" in
        *":$install_dir:"*) return ;;
    esac

    case "${SHELL:-}" in
        */fish)
            config_home=${XDG_CONFIG_HOME:-$HOME/.config}
            path_profile="$config_home/fish/conf.d/hyperlattice.fish"
            mkdir -p "${path_profile%/*}"
            escaped=$(printf '%s' "$install_dir" | sed 's/\\/\\\\/g; s/"/\\"/g; s/\$/\\$/g')
            path_line="set -gx PATH \"$escaped\" \$PATH"
            begin_marker="# >>> Hyperlattice installer >>>"
            end_marker="# <<< Hyperlattice installer <<<"
            if [ -f "$path_profile" ] && grep -Fx "$path_line" "$path_profile" >/dev/null 2>&1; then
                path_action=configured
            elif [ -f "$path_profile" ] && grep -F "$begin_marker" "$path_profile" >/dev/null 2>&1 && grep -F "$end_marker" "$path_profile" >/dev/null 2>&1; then
                rewrite_path_block "$begin_marker" "$end_marker" "$path_line" "$path_profile"
                path_action=updated
            else
                if [ -f "$path_profile" ]; then
                    path_action=updated
                else
                    path_action=added
                fi
                append_path_block "$begin_marker" "$end_marker" "$path_line" "$path_profile"
            fi
            return
            ;;
    esac

    path_profile=$(pick_profile)
    begin_marker="# >>> Hyperlattice installer >>>"
    end_marker="# <<< Hyperlattice installer <<<"
    escaped=$(printf '%s:\n' "$install_dir" | LC_ALL=C sed 's/[\\"$`]/\\&/g; s/!/"\\!"/g')
    path_line="export PATH=\"$escaped\$PATH\""

    if [ -f "$path_profile" ] && grep -F "$begin_marker" "$path_profile" >/dev/null 2>&1; then
        if grep -Fx "$path_line" "$path_profile" >/dev/null 2>&1; then
            path_action=configured
            return
        fi
        if grep -F "$end_marker" "$path_profile" >/dev/null 2>&1; then
            rewrite_path_block "$begin_marker" "$end_marker" "$path_line" "$path_profile"
            path_action=updated
            return
        fi
    fi
    append_path_block "$begin_marker" "$end_marker" "$path_line" "$path_profile"
    path_action=added
}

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
    if [ -f "$tmp/hyperlattice-mux-server" ]; then
        cp "$tmp/hyperlattice-mux-server" "$install_dir/hyperlattice-mux-server"
    fi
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

if [ ! -d "$install_dir" ]; then
    echo "Install directory does not exist: $install_dir" >&2
    exit 1
fi
install_dir=$(CDPATH= cd -- "$install_dir" && pwd)

if ! "$install_dir/hyperlattice" --version >/dev/null 2>&1; then
    echo "The installed Hyperlattice binary could not run on this machine." >&2
    exit 1
fi

if [ "$update_path" != 0 ]; then
    configure_path
else
    path_action=skipped
fi

echo "Hyperlattice is installed at $install_dir/hyperlattice"
case "$path_action" in
    added) echo "Added Hyperlattice to PATH in $path_profile. Open a new terminal or source that file." ;;
    updated) echo "Updated the Hyperlattice PATH entry in $path_profile. Open a new terminal or source that file." ;;
esac
echo "Run: hyperlattice"
