#!/bin/sh
set -eu

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

release_asset() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os" in
        Linux)
            case "$arch" in
                x86_64|aarch64) ;;
                *) fail "No yuki release for $arch." ;;
            esac
            case "$(getconf GNU_LIBC_VERSION 2>/dev/null || true)" in
                'glibc '*) ;;
                *) fail "yuki release binaries require glibc." ;;
            esac
            printf 'yuki-linux-%s\n' "$arch"
            ;;
        Darwin)
            case "$arch" in
                arm64|x86_64) ;;
                *) fail "No yuki release for $arch." ;;
            esac
            printf 'yuki-macos-%s\n' "$arch"
            ;;
        *) fail "yuki requires Linux or macOS." ;;
    esac
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1"
    else
        shasum -a 256 "$1"
    fi
}

update_due() {
    [ ! -f "$store/last-check" ] || [ -n "$(find "$store/last-check" -mmin +1439 -print)" ]
}

update() (
    asset=${asset:-$(release_asset)}
    command -v curl >/dev/null 2>&1 || fail "Install curl and try again."
    command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 \
        || fail "Install sha256sum or shasum and try again."

    tmp=
    lockdir=
    trap 'rm -rf -- ${tmp:+"$tmp"} ${lockdir:+"$lockdir"}' EXIT
    trap 'exit 1' HUP INT TERM

    if command -v flock >/dev/null 2>&1; then
        exec 9>"$store/update.lock"
        if [ "$1" = auto ]; then
            flock -n 9 && update_due || exit 0
        else
            flock -w 30 9 || fail "Another yuki update is running."
        fi
    else
        candidate=$store/update.lock.d
        if [ -d "$candidate" ] && [ -n "$(find "$candidate" -prune -mmin +5 -print 2>/dev/null)" ]; then
            rmdir "$candidate" 2>/dev/null || true
        fi
        if [ "$1" = auto ]; then
            update_due && mkdir "$candidate" 2>/dev/null || exit 0
        else
            i=0
            while ! mkdir "$candidate" 2>/dev/null; do
                i=$((i + 1))
                [ "$i" -lt 30 ] || fail "Another yuki update is running."
                sleep 1
            done
        fi
        lockdir=$candidate
    fi
    touch "$store/last-check"

    tmp=$(mktemp -d -- "$store/.download.XXXXXX")
    base=https://github.com/DeadZone-0/Yuki/releases/latest/download

    download() {
        curl --proto '=https' --proto-redir '=https' -fLsS --connect-timeout 5 --max-time 60 \
            -o "$tmp/$1" "$base/$1" || fail "Could not download $1 from the latest release."
    }

    download "$asset.sha256"
    read -r expected _ < "$tmp/$asset.sha256" || fail "Could not read the yuki checksum."
    if [ -x "$store/yuki" ]; then
        actual=$(cd "$store" && sha256_of yuki)
        if [ "$expected" = "${actual%% *}" ]; then
            if [ "$1" = manual ]; then printf '%s\n' 'yuki is up to date.'; fi
            exit 0
        fi
    fi

    download "$asset"
    actual=$(cd "$tmp" && sha256_of "$asset")
    [ "$expected" = "${actual%% *}" ] || fail "Checksum mismatch for $asset."
    chmod 755 "$tmp/$asset"
    if [ "$(uname -s)" = Darwin ] && command -v xattr >/dev/null 2>&1; then
        xattr -d com.apple.quarantine "$tmp/$asset" 2>/dev/null || true
    fi
    version=$("$tmp/$asset" --version) || fail "This yuki build could not run on your system."
    mv -f -- "$tmp/$asset" "$store/yuki"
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

os=$(uname -s)
asset=$(release_asset)
bin_dir=${YUKI_INSTALL_DIR:-"${HOME:?Set HOME or YUKI_INSTALL_DIR}/.local/bin"}
mkdir -p -- "$bin_dir"
bin_dir=$(CDPATH= cd -- "$bin_dir" && pwd -P)
store=$bin_dir/.yuki
mkdir -p -- "$store"
update install

tmp=$(mktemp -d -- "$store/.install.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
install -m 755 -- "$0" "$tmp/yuki"
mv -f -- "$tmp/yuki" "$bin_dir/yuki"

case "$os" in
    Linux)
        app_dir=${XDG_DATA_HOME:-"${HOME:?}/.local/share"}/applications
        mkdir -p -- "$app_dir"
        exec_path=$(printf '%s' "$bin_dir/yuki" | sed -e 's/\\/\\\\\\\\/g' -e 's/["$`]/\\\\&/g' -e 's/%/%%/g')
        cat > "$tmp/yuki.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=yuki
Exec="$exec_path"
Terminal=false
EOF
        mv -f -- "$tmp/yuki.desktop" "$store/yuki.desktop"
        ln -sfnT -- "$store/yuki.desktop" "$app_dir/yuki.desktop"
        ;;
    Darwin)
        app_dir=${YUKI_APP_DIR:-"${HOME:?}/Applications"}
        mkdir -p -- "$app_dir"
        mkdir -p -- "$tmp/yuki.app/Contents/MacOS"
        quoted_bin=$(printf '%s' "$bin_dir/yuki" | sed "s/'/'\\\\''/g")
        cat > "$tmp/yuki.app/Contents/MacOS/yuki" <<EOF
#!/bin/sh
exec '$quoted_bin' "\$@"
EOF
        chmod 755 "$tmp/yuki.app/Contents/MacOS/yuki"
        cat > "$tmp/yuki.app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleExecutable</key>
	<string>yuki</string>
	<key>CFBundleIdentifier</key>
	<string>io.github.DeadZone-0.yuki</string>
	<key>CFBundleName</key>
	<string>yuki</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
</dict>
</plist>
EOF
        rm -rf -- "$app_dir/yuki.app"
        mv -f -- "$tmp/yuki.app" "$app_dir/yuki.app"
        ;;
esac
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
