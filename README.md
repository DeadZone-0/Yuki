<div align="center">

<img src="./assets/yuki-banner.svg" alt="yuki — desktop snow overlay for linux and macos" width="100%" />

<p>
  <a href="https://github.com/DeadZone-0/Yuki/releases"><img src="https://img.shields.io/github/v/release/DeadZone-0/Yuki?style=flat-square&color=b52626&labelColor=0d1117" alt="Release" /></a>
  <img src="https://img.shields.io/badge/rust-stable-eceef2?style=flat-square&logo=rust&logoColor=eceef2&labelColor=0d1117" alt="Rust" />
  <img src="https://img.shields.io/badge/wayland-hyprland_%7C_plasma_6-cbd5e1?style=flat-square&logo=wayland&logoColor=cbd5e1&labelColor=0d1117" alt="Wayland" />
  <img src="https://img.shields.io/badge/platform-linux_%26_macos-94a3b8?style=flat-square&labelColor=0d1117" alt="Platform" />
</p>

Desktop snow overlay written in Rust for Linux and macOS *(win too soon if i figure it out or have enough time)*.<br/>
Flakes drift around open windows, pile along top borders and the bottom edge of your monitor, shift in wind gusts or dragged windows, sparkle, and let you scoop and flick snowballs.

**ITSSS CHRISTMASSS TIMEEEE**
<img src="./assets/yuki-footer.svg" alt="" width="100%" />
</div>

---

## Install

Supports **Hyprland**, **KDE Plasma 6 (Wayland)**, **X11** with a compositor, and **macOS**:

```sh
curl -fL https://raw.githubusercontent.com/DeadZone-0/Yuki/main/install.sh -o install.sh && sh install.sh
```

Open **yuki** from your app launcher (Applications or Spotlight on macOS), or run `yuki` in a terminal. Release installs check for updates once a day on startup; run `yuki update` to check manually.

Left-click and hold on accumulated snow to pack a snowball, then drag and release to throw or drop it.

## Platform notes

 **Hyprland & KDE Plasma 6 (Wayland)** - Uses layer-shell overlays and compositor events for window bounds, workspace changes, fullscreen detection, lock state, and idle inhibition. 
 
 **X11** - Requires a running compositor for transparency and overlays, and pauses on monitors with a focused fullscreen window. 
 
 **macOS** - Adds a menu bar icon to toggle snow or quit and isolates piles per Space. Screen Recording permission isn't needed for window bounds, though window owner classes stay empty unless macOS grants it. *(idk a shi about mac cuz i dont have i made it based on the documentation i found online so any bug pls report in issues)* 

## Commands

Control a running instance over its Unix socket (`$XDG_RUNTIME_DIR/yuki.sock`, or `$TMPDIR/yuki.sock` / `/tmp/yuki.sock`):

```sh
yuki toggle          # pause or resume snowfall
yuki intensity 0.5   # multiply flake count live (until next config reload)
yuki clear           # release all piles in a falling animation
```
<img src="./assets/yuki-footer.svg" alt="" width="100%" />
## Configuration

Config reloads live when you save `$XDG_CONFIG_HOME/yuki/config.toml` (`~/.config/yuki/config.toml` on Linux) or `~/Library/Application Support/yuki/config.toml` on macOS. Defaults apply to any omitted key:

```toml
flake_count = 900
wind = 6.0
intensity = 1.0
max_pile_depth = 23.0
repose_angle = 37.0
sparkles = true
melting = false
melt_rate = 0.15
piles = true
ignore_classes = []
min_window_width = 120.0
min_window_height = 72.0
# snow_line_offset defaults to -2.0 on Hyprland, 0.0 elsewhere
# snow_line_offset = 0.0

[monitors]
# Keyed by platform monitor ID; unset or true keeps snow active.
# "1" = false

[pause]
fullscreen = true
locked = true
# Snow stays active when apps inhibit idle by default.
idle_inhibited = false

```

Notes on specific keys:

- `wind` sets base horizontal drift (in logical px/s) and feeds occasional stronger gusts that push settled piles sideways and kick up small piece of shit.
- `melting` is off by default; turning it on wears settled piles down slowly over time at `melt_rate`.
- `ignore_classes` and `min_window_width` / `min_window_height` prevent snow from collecting on small popups or matching apps while keeping them as foreground occluders so flakes fall behind them.
- `snow_line_offset` shifts where snow settles relative to the window top in pixels (positive moves down).
<img src="./assets/yuki-footer.svg" alt="" width="100%" />
## CLI options

Flags override `config.toml` for the current run:

 `--flakes <N>` - Flake count per monitor (`0..=100000`)
 
 `--intensity <VALUE>` - Flake count multiplier 
 
 `--wind <SPEED>`-  Base wind in logical px/s (allows negative values) 
 
 `--repose-angle <DEG>` - Max settled slope before sliding (`0..=89`) 
 
 `--max-pile-depth <PX>` - Max pile thickness in logical pixels 
 
 `--snow-line-offset <PX>`  Vertical resting offset on windows (allows negative values) 
 
 `--no-sparkles` - Turn off glints
 
 `--no-piles` - Turn off window and screen-bottom accumulation 
 
 `--no-mouse` - Make piles click-through (disables snowballs)
 
 `--no-sound` - Mute sound effects 
 
 `--seed <U64>` - Seed for reproducible runs 
 
 `--config <PATH>` - Watch and load an alternate TOML file 
 
 `--debug` - Log frame rate 


## Hyprland

Example `~/.config/hypr/hyprland.conf` setup:

```ini
exec-once = yuki

bind = SUPER SHIFT, S, exec, yuki toggle
bind = SUPER SHIFT, C, exec, yuki clear
bind = SUPER SHIFT, F, exec, yuki intensity 0.5
```

<br/>

<img src="./assets/yuki-footer.svg" alt="" width="100%" />
