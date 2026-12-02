//! yuki application entry point.

use clap::Parser;

#[cfg(all(target_os = "linux", any(feature = "hyprland", feature = "kde")))]
mod backend;
#[cfg(any(
    all(target_os = "linux", any(feature = "hyprland", feature = "kde")),
    all(target_os = "macos", feature = "macos"),
))]
mod config;
#[cfg(any(
    all(target_os = "linux", any(feature = "hyprland", feature = "kde")),
    all(target_os = "macos", feature = "macos"),
))]
mod snow;
#[cfg(any(
    all(target_os = "linux", any(feature = "hyprland", feature = "kde")),
    all(target_os = "macos", feature = "macos"),
))]
mod sound;

#[derive(Parser)]
#[command(version, about = "A desktop snow overlay")]
#[command(
    after_help = "Left-click a snow pile and hold to scoop. Drag, then release to drop or flick the snowball."
)]
struct Args {
    /// Number of snowflakes per output.
    #[arg(long, default_value_t = 900, value_parser = clap::value_parser!(u32).range(0..=100_000))]
    flakes: u32,

    /// Log the frame rate.
    #[arg(long)]
    debug: bool,

    /// Settling angle for sliding snow, in degrees.
    #[arg(long, default_value_t = yuki_core::PileConfig::default().repose_angle)]
    repose_angle: f32,

    /// Maximum snow depth on windows and at the screen bottom, in logical pixels.
    #[arg(long, default_value_t = yuki_core::PileConfig::default().max_depth)]
    max_pile_depth: f32,

    /// Turn off pile sparkles.
    #[arg(long)]
    no_sparkles: bool,

    /// Keep snow piles click-through.
    #[arg(long)]
    no_mouse: bool,

    /// Mute snowball sounds.
    #[arg(long)]
    no_sound: bool,

    /// Snow-line offset in logical pixels. Positive values move it down.
    #[arg(long, allow_negative_numbers = true)]
    snow_line_offset: Option<f32>,

    /// TOML file with window rules.
    #[arg(long)]
    config: Option<std::path::PathBuf>,
}

#[cfg(any(
    all(target_os = "linux", any(feature = "hyprland", feature = "kde")),
    all(target_os = "macos", feature = "macos"),
))]
fn main() -> anyhow::Result<()> {
    use yuki_platform::{FrameSource, MonitorId};

    let mut args = Args::parse();
    #[cfg(target_os = "linux")]
    let backend = backend::detect()?;
    #[cfg(target_os = "linux")]
    args.snow_line_offset
        .get_or_insert(if backend == backend::Backend::Hyprland {
            -2.0
        } else {
            0.0
        });
    args.snow_line_offset.get_or_insert(0.0);
    anyhow::ensure!(
        (0.0..=89.0).contains(&args.repose_angle),
        "--repose-angle must be between 0 and 89"
    );
    anyhow::ensure!(
        args.max_pile_depth.is_finite() && args.max_pile_depth >= 0.0,
        "--max-pile-depth must be finite and nonnegative"
    );
    anyhow::ensure!(
        args.snow_line_offset.is_none_or(f32::is_finite),
        "--snow-line-offset must be finite"
    );
    let rules = std::rc::Rc::new(config::WindowRules::load(args.config.as_deref())?);
    let parked = snow::ParkedPiles::default();
    tracing_subscriber::fmt::init();
    let flake_count = args.flakes;
    let animate = flake_count != 0 || args.debug;
    let mouse = !args.no_mouse;
    let sound = sound::Sound::new(args.no_sound || args.no_mouse || !animate);
    let new_snow = move |monitor: MonitorId| -> Box<dyn FrameSource> {
        Box::new(snow::Snow::new(
            monitor,
            &args,
            rules.clone(),
            parked.clone(),
            sound.clone(),
        ))
    };

    #[cfg(target_os = "linux")]
    {
        tracing::debug!(?backend, "selected desktop backend");
        match backend {
            #[cfg(feature = "hyprland")]
            backend::Backend::Hyprland => {
                yuki_platform_hyprland::run(flake_count, animate, mouse, new_snow)?
            }
            #[cfg(feature = "kde")]
            backend::Backend::KdeWayland => {
                yuki_platform_kde::run_wayland(flake_count, animate, mouse, new_snow)?
            }
            #[cfg(feature = "kde")]
            backend::Backend::X11 => {
                yuki_platform_kde::run_x11(flake_count, animate, mouse, new_snow)?
            }
            #[allow(unreachable_patterns)]
            _ => anyhow::bail!("yuki was built without the {backend:?} backend"),
        }
    }
    #[cfg(target_os = "macos")]
    {
        tracing::debug!("selected macOS backend");
        yuki_platform_macos::run(flake_count, animate, mouse, new_snow)?;
    }
    Ok(())
}

#[cfg(not(any(
    all(target_os = "linux", any(feature = "hyprland", feature = "kde")),
    all(target_os = "macos", feature = "macos"),
)))]
fn main() {
    Args::parse();
}
