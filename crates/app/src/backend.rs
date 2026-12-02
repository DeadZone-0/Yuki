#[derive(Debug, PartialEq, Eq)]
pub enum Backend {
    Hyprland,
    KdeWayland,
    X11,
}

pub fn detect() -> anyhow::Result<Backend> {
    select(|key| std::env::var(key).unwrap_or_default())
}

fn select(env: impl Fn(&str) -> String) -> anyhow::Result<Backend> {
    let session = env("XDG_SESSION_TYPE");
    if session == "x11" {
        return Ok(Backend::X11);
    }
    if session == "wayland"
        || !env("WAYLAND_DISPLAY").is_empty()
        || !env("WAYLAND_SOCKET").is_empty()
    {
        let desktop = env("XDG_CURRENT_DESKTOP");
        let desktop_is = |name: &str| {
            desktop
                .split(':')
                .any(|part| part.eq_ignore_ascii_case(name))
        };
        if !env("HYPRLAND_INSTANCE_SIGNATURE").is_empty() || desktop_is("Hyprland") {
            return Ok(Backend::Hyprland);
        }
        if desktop_is("KDE") || desktop_is("Plasma") || env("KDE_FULL_SESSION") == "true" {
            return Ok(Backend::KdeWayland);
        }
        anyhow::bail!("yuki supports Hyprland and KDE Plasma on Wayland (detected {desktop:?})");
    }
    if !env("DISPLAY").is_empty() {
        return Ok(Backend::X11);
    }
    anyhow::bail!("no Wayland or X11 session found")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_native_sessions_even_with_both_displays() {
        let backend = |session: &str, desktop: &str, hyprland: &str| {
            select(|key| {
                match key {
                    "XDG_SESSION_TYPE" => session,
                    "XDG_CURRENT_DESKTOP" => desktop,
                    "HYPRLAND_INSTANCE_SIGNATURE" => hyprland,
                    "WAYLAND_DISPLAY" => "wayland-0",
                    "DISPLAY" => ":0",
                    _ => "",
                }
                .into()
            })
        };
        assert_eq!(backend("x11", "KDE", "").unwrap(), Backend::X11);
        assert_eq!(backend("wayland", "KDE", "").unwrap(), Backend::KdeWayland);
        assert_eq!(
            backend("wayland", "", "instance").unwrap(),
            Backend::Hyprland
        );
        assert!(backend("wayland", "GNOME", "").is_err());
    }
}
