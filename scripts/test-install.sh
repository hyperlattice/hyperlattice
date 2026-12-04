#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

system=$(uname -s)
machine=$(uname -m)
case "$system" in
    Linux) os=unknown-linux-musl ;;
    Darwin) os=apple-darwin ;;
    *) echo "unsupported test system: $system" >&2; exit 1 ;;
esac
case "$machine" in
    x86_64|amd64) arch=x86_64 ;;
    arm64|aarch64) arch=aarch64 ;;
    *) echo "unsupported test architecture: $machine" >&2; exit 1 ;;
esac
asset="hyperlattice-$arch-$os.tar.gz"

printf '#!/bin/sh\necho hyperlattice-test\n' >"$tmp/hyperlattice"
chmod +x "$tmp/hyperlattice"
tar -czf "$tmp/$asset" -C "$tmp" hyperlattice
(
    cd "$tmp"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$asset" >"$asset.sha256"
    else
        shasum -a 256 "$asset" >"$asset.sha256"
    fi
)

home="$tmp/home"
if [ "$system" = Darwin ]; then
    profile=.bash_profile
else
    profile=.bashrc
fi
mkdir -p "$home"
HOME="$home" SHELL=/bin/bash sh "$root/scripts/install.sh" \
    --release-base "file://$tmp" \
    --install-dir "$home/bin" \
    --version 1.2.3 \
    --no-path >"$tmp/no-path.log"
[ -x "$home/bin/hyperlattice" ]
[ ! -e "$home/$profile" ]
[ "$("$home/bin/hyperlattice")" = hyperlattice-test ]

env_home="$tmp/env-home"
mkdir -p "$env_home"
HOME="$env_home" SHELL=/bin/bash HYPERLATTICE_NO_PATH=1 sh "$root/scripts/install.sh" \
    --release-base "file://$tmp" \
    --install-dir "$env_home/bin" >"$tmp/env-no-path.log"
[ -x "$env_home/bin/hyperlattice" ]
[ ! -e "$env_home/$profile" ]

HOME="$home" SHELL=/bin/bash sh "$root/scripts/install.sh" \
    --release-base "file://$tmp" \
    --install-dir "$home/bin" >"$tmp/path.log"
grep -F '# >>> Hyperlattice installer >>>' "$home/$profile" >/dev/null
first_count=$(grep -Fc '# >>> Hyperlattice installer >>>' "$home/$profile")
[ "$first_count" -eq 1 ]

HOME="$home" SHELL=/bin/bash sh "$root/scripts/install.sh" \
    --release-base "file://$tmp" \
    --install-dir "$home/bin" >"$tmp/rerun.log"
second_count=$(grep -Fc '# >>> Hyperlattice installer >>>' "$home/$profile")
[ "$second_count" -eq 1 ]

relative_home="$tmp/relative-home"
relative_work="$tmp/relative-work"
mkdir -p "$relative_home" "$relative_work"
(
    cd "$relative_work"
    HOME="$relative_home" SHELL=/bin/bash sh "$root/scripts/install.sh" \
        --release-base "file://$tmp" \
        --install-dir bin >"$tmp/relative.log"
)
[ -x "$relative_work/bin/hyperlattice" ]
grep -F "export PATH=\"$relative_work/bin:" "$relative_home/$profile" >/dev/null

printf '%s\n' 'installer tests passed'
