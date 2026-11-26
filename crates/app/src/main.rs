//! yuki application entry point.

#[cfg(all(target_os = "linux", feature = "hyprland"))]
fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    yuki_platform_hyprland::run()?;
    Ok(())
}

#[cfg(not(all(target_os = "linux", feature = "hyprland")))]
fn main() {}
