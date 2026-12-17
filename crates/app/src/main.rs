//! yuki application entry point.

use clap::{Parser, Subcommand};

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
mod ipc;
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

#[derive(Subcommand)]
enum Command {
    /// Pause or resume snowfall.
    Toggle,
    /// Set snowfall intensity.
    Intensity { value: f32 },
    /// Clear all accumulated snow.
    Clear,
}

#[derive(Parser)]
#[command(version, about = "A desktop snow overlay")]
#[command(
    after_help = "Left-click a snow pile and hold to scoop. Drag, then release to drop or flick the snowball."
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Number of snowflakes per output.
    #[arg(long, value_parser = clap::value_parser!(u32).range(0..=100_000))]
    flakes: Option<u32>,

    /// Snowfall intensity multiplier.
    #[arg(long)]
    intensity: Option<f32>,

    /// Base wind speed in logical pixels per second.
    #[arg(long, allow_negative_numbers = true)]
    wind: Option<f32>,

    /// Log the frame rate.
    #[arg(long)]
    debug: bool,

    /// Settling angle for sliding snow, in degrees.
    #[arg(long)]
    repose_angle: Option<f32>,

    /// Maximum snow depth on windows and at the screen bottom, in logical pixels.
    #[arg(long)]
    max_pile_depth: Option<f32>,

    /// Turn off pile sparkles.
    #[arg(long)]
    no_sparkles: bool,

    /// Turn off snow piles.
    #[arg(long)]
    no_piles: bool,

    /// Keep snow piles click-through.
    #[arg(long)]
    no_mouse: bool,

    /// Mute snowball sounds.
    #[arg(long)]
    no_sound: bool,

    /// Seed for deterministic snow motion.
    #[arg(long)]
    seed: Option<u64>,

    /// Snow-line offset in logical pixels. Positive values move it down.
    #[arg(long, allow_negative_numbers = true)]
    snow_line_offset: Option<f32>,

    /// TOML config file.
    #[arg(long)]
    config: Option<std::path::PathBuf>,
}

#[cfg(any(
    all(target_os = "linux", any(feature = "hyprland", feature = "kde")),
    all(target_os = "macos", feature = "macos"),
))]
fn main() -> anyhow::Result<()> {
    use yuki_platform::{FrameSource, MonitorId, WakeFn};

    let args = Args::parse();
    if let Some(command) = &args.command {
        return match command {
            Command::Toggle => ipc::send_command("toggle"),
            Command::Intensity { value } => {
                anyhow::ensure!(
                    value.is_finite() && *value >= 0.0,
                    "intensity must be finite and nonnegative"
                );
                ipc::send_command(&format!("intensity {value}"))
            }
            Command::Clear => ipc::send_command("clear"),
        };
    }

    #[cfg(target_os = "linux")]
    let backend = backend::detect()?;
    #[cfg(target_os = "linux")]
    let default_offset = if backend == backend::Backend::Hyprland {
        -2.0
    } else {
        0.0
    };
    #[cfg(not(target_os = "linux"))]
    let default_offset = 0.0;

    let overrides = config::CliOverrides {
        flakes: args.flakes,
        intensity: args.intensity,
        wind: args.wind,
        repose_angle: args.repose_angle,
        max_pile_depth: args.max_pile_depth,
        no_sparkles: args.no_sparkles,
        no_piles: args.no_piles,
        snow_line_offset: args.snow_line_offset,
        default_snow_line_offset: default_offset,
    };
    let initial = config::AppConfig::load(args.config.as_deref())?;
    let control = std::sync::Arc::new(ipc::Control::new(initial, overrides));
    let effective = control.config();
    effective.validate()?;
    tracing_subscriber::fmt::init();

    let _ipc = ipc::IpcServer::bind(control.clone())?;
    let _watcher = config::watch(args.config.as_deref(), {
        let control = control.clone();
        move |cfg| control.reload(cfg)
    })?;
    let flake_count = effective.active_flakes();
    let animate = true;
    let mouse = !args.no_mouse;
    let seed = args.seed.unwrap_or(0);
    let debug = args.debug;
    let sound = sound::Sound::new(args.no_sound || args.no_mouse);
    let parked = snow::ParkedPiles::default();
    let new_snow = {
        let control = control.clone();
        move |monitor: MonitorId| -> Box<dyn FrameSource> {
            Box::new(snow::Snow::new(
                monitor,
                seed,
                debug,
                control.clone(),
                parked.clone(),
                sound.clone(),
            ))
        }
    };
    let on_wake = {
        let control = control.clone();
        move |wake: WakeFn| control.set_wake(wake)
    };

    #[cfg(target_os = "linux")]
    {
        tracing::debug!(?backend, "selected desktop backend");
        match backend {
            #[cfg(feature = "hyprland")]
            backend::Backend::Hyprland => {
                yuki_platform_hyprland::run(flake_count, animate, mouse, on_wake, new_snow)?
            }
            #[cfg(feature = "kde")]
            backend::Backend::KdeWayland => {
                yuki_platform_kde::run_wayland(flake_count, animate, mouse, on_wake, new_snow)?
            }
            #[cfg(feature = "kde")]
            backend::Backend::X11 => {
                yuki_platform_kde::run_x11(flake_count, animate, mouse, on_wake, new_snow)?
            }
            #[allow(unreachable_patterns)]
            _ => anyhow::bail!("yuki was built without the {backend:?} backend"),
        }
    }
    #[cfg(target_os = "macos")]
    {
        tracing::debug!("selected macOS backend");
        yuki_platform_macos::run(flake_count, animate, mouse, on_wake, new_snow)?;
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
