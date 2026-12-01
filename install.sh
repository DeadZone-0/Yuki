#!/bin/sh
set -eu

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

release_asset() {
    [ "$(uname -s)" = Linux ] || fail "yuki currently runs on Linux with Hyprland."
    arch=$(uname -m)
    case "$arch" in
        x86_64|aarch64) ;;
        *) fail "No yuki release for $arch." ;;
    esac
    case "$(getconf GNU_LIBC_VERSION 2>/dev/null || true)" in
        'glibc '*) ;;
        *) fail "yuki release binaries require glibc." ;;
    esac
    printf 'yuki-linux-%s\n' "$arch"
}

update_due() {
    [ ! -f "$store/last-check" ] || [ -n "$(find "$store/last-check" -mmin +1439 -print)" ]
}

update() (
    asset=${asset:-$(release_asset)}
    for tool in curl sha256sum flock; do
        command -v "$tool" >/dev/null 2>&1 || fail "Install $tool and try again."
    done

    exec 9>"$store/update.lock"
    if [ "$1" = auto ]; then
        flock -n 9 && update_due || exit 0
    else
        flock -w 30 9 || fail "Another yuki update is running."
    fi
    touch "$store/last-check"

    tmp=$(mktemp -d -- "$store/.download.XXXXXX")
    trap 'rm -rf -- "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM
    base=https://github.com/DeadZone-0/Yuki/releases/latest/download

    download() {
        curl --proto '=https' --proto-redir '=https' -fLsS --connect-timeout 5 --max-time 60 \
            -o "$tmp/$1" "$base/$1" || fail "Could not download $1 from the latest release."
    }

    download "$asset.sha256"
    read -r expected _ < "$tmp/$asset.sha256" || fail "Could not read the yuki checksum."
    if [ -x "$store/yuki" ]; then
        actual=$(cd "$store" && sha256sum yuki)
        if [ "$expected" = "${actual%% *}" ]; then
            if [ "$1" = manual ]; then printf '%s\n' 'yuki is up to date.'; fi
            exit 0
        fi
    fi

    download "$asset"
    actual=$(cd "$tmp" && sha256sum "$asset")
    [ "$expected" = "${actual%% *}" ] || fail "Checksum mismatch for $asset."
    chmod 755 "$tmp/$asset"
    version=$("$tmp/$asset" --version) || fail "This yuki build could not run on your system."
    mv -fT -- "$tmp/$asset" "$store/yuki"
    if [ "$1" = manual ]; then printf 'Installed %s\n' "$version"; fi
)

if [ "${0##*/}" = yuki ]; then
    bin_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
    store=$bin_dir/.yuki
    if [ "$#" -eq 1 ] && [ "$1" = update ]; then
        update manual
        exit
    fi
    if update_due; then
        update auto </dev/null >/dev/null 2>&1 &
    fi
    exec "$store/yuki" "$@"
fi

asset=$(release_asset)
bin_dir=${YUKI_INSTALL_DIR:-"${HOME:?Set HOME or YUKI_INSTALL_DIR}/.local/bin"}
mkdir -p -- "$bin_dir"
bin_dir=$(CDPATH= cd -- "$bin_dir" && pwd -P)
store=$bin_dir/.yuki
app_dir=${XDG_DATA_HOME:-"${HOME:?}/.local/share"}/applications
mkdir -p -- "$store" "$app_dir"
update install

tmp=$(mktemp -d -- "$store/.install.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
install -m 755 -- "$0" "$tmp/yuki"
mv -fT -- "$tmp/yuki" "$bin_dir/yuki"

exec_path=$(printf '%s' "$bin_dir/yuki" | sed -e 's/\\/\\\\\\\\/g' -e 's/["$`]/\\\\&/g' -e 's/%/%%/g')
cat > "$tmp/yuki.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=yuki
Exec="$exec_path"
Terminal=false
EOF
mv -fT -- "$tmp/yuki.desktop" "$store/yuki.desktop"
ln -sfnT -- "$store/yuki.desktop" "$app_dir/yuki.desktop"
printf 'Installed %s/yuki\n' "$bin_dir"

case ":${PATH:-}:" in
    *":$bin_dir:"*) ;;
    *)
        login_shell=${SHELL:-sh}
        case "${login_shell##*/}" in
            zsh) profile=${ZDOTDIR:-"$HOME"}/.zshrc ;;
            bash) profile=$HOME/.bashrc ;;
            fish) profile=${XDG_CONFIG_HOME:-"$HOME/.config"}/fish/conf.d/yuki.fish ;;
            *) profile=$HOME/.profile ;;
        esac
        if [ "${login_shell##*/}" = fish ]; then
            quoted=$(printf '%s' "$bin_dir" | sed -e 's/\\/\\\\/g' -e "s/'/\\\\'/g")
            line="fish_add_path '$quoted'"
        else
            quoted=$(printf '%s' "$bin_dir" | sed "s/'/'\\\\''/g")
            line="export PATH='$quoted':\"\$PATH\""
        fi
        if ! grep -Fqx -- "$line" "$profile" 2>/dev/null; then
            mkdir -p -- "$(dirname -- "$profile")"
            printf '\n%s\n' "$line" >> "$profile"
        fi
        printf '%s\n' 'Open a new terminal to run yuki by name.'
        ;;
esac

if [ -z "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]; then
    printf '%s\n' "Run yuki from a Hyprland session."
fi
