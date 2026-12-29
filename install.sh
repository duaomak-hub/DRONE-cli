#!/bin/sh
# Installs DRONE on Linux:
#   curl -fsSL https://raw.githubusercontent.com/duaomak-hub/DRONE-cli/main/install.sh | sh
#
# DRONE_INSTALL_DIR  where to put the program (default: ~/.local/bin)
# DRONE_VERSION      a release tag such as v0.1.0 (default: the latest)
set -eu

repo="https://github.com/duaomak-hub/DRONE-cli"
dir="${DRONE_INSTALL_DIR:-$HOME/.local/bin}"

fail() {
    echo "error: $*" >&2
    exit 1
}

main() {
    [ "$(uname -s)" = Linux ] || fail "this installer is for Linux. On Windows, use install.ps1"
    command -v curl >/dev/null || fail "curl is needed"
    case "$(uname -m)" in
        x86_64 | amd64) target=x86_64-unknown-linux-musl ;;
        aarch64 | arm64) target=aarch64-unknown-linux-musl ;;
        *) target="" ;;
    esac
    if [ -n "${DRONE_DOWNLOAD_URL:-}" ]; then
        url="$DRONE_DOWNLOAD_URL"
    elif [ -n "${DRONE_VERSION:-}" ]; then
        url="$repo/releases/download/$DRONE_VERSION"
    else
        url="$repo/releases/latest/download"
    fi

    temp="$(mktemp -d)"
    trap 'rm -rf "$temp"' EXIT
    file="drone-$target.tar.gz"
    mkdir -p "$dir"

    if [ -n "$target" ] && curl -fsSL "$url/SHA256SUMS" -o "$temp/SHA256SUMS" 2>/dev/null; then
        echo "Downloading $file"
        curl -fsSL "$url/$file" -o "$temp/$file" || fail "could not download $url/$file"
        want="$(awk -v f="$file" '$2 == f || $2 == "*" f { print $1 }' "$temp/SHA256SUMS")"
        have="$(sha256sum "$temp/$file" | cut -d ' ' -f 1)"
        [ -n "$want" ] && [ "$want" = "$have" ] || fail "the checksum of $file is wrong; nothing was installed"
        tar -xzf "$temp/$file" -C "$temp"
        # Renaming works even while an older version is running.
        cp "$temp/drone" "$dir/.drone.new"
        chmod 755 "$dir/.drone.new"
        mv -f "$dir/.drone.new" "$dir/drone"
    elif command -v cargo >/dev/null; then
        echo "There is no ready-made release for this system, so DRONE is being built from source."
        cargo install --locked --git "$repo" ${DRONE_VERSION:+--tag "$DRONE_VERSION"} --root "$temp/root" drone-cli
        cp "$temp/root/bin/drone" "$dir/.drone.new"
        mv -f "$dir/.drone.new" "$dir/drone"
    else
        fail "no release was found for this system. Install Rust from https://rustup.rs and run this again to build from source"
    fi

    echo "Installed $("$dir/drone" --version) to $dir/drone"
    case ":$PATH:" in
        *":$dir:"*) echo "Run 'drone' in a project to start." ;;
        *)
            echo "$dir is not on your PATH. Add this line to your shell profile (such as ~/.bashrc):"
            echo "  export PATH=\"$dir:\$PATH\""
            ;;
    esac
}

main
