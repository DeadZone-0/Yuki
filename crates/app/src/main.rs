//! yuki application entry point.

use clap::Parser;

#[cfg(all(target_os = "linux", feature = "hyprland"))]
mod config;
#[cfg(all(target_os = "linux", feature = "hyprland"))]
mod snow;

#[derive(Parser)]
#[command(version, about = "A desktop snow overlay")]
#[command(
    after_help = "Super+Shift+left click scoops snow or throws a held ball. Flick to throw farther. Super+Shift+right click drops it."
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

    /// Disable the snowball mouse shortcuts.
    #[arg(long)]
    no_mouse: bool,

    /// Snow-line offset in logical pixels. Positive values move it down.
    #[arg(long, default_value_t = -2.0, allow_negative_numbers = true)]
    snow_line_offset: f32,

    /// TOML file with window rules.
    #[arg(long)]
    config: Option<std::path::PathBuf>,
}

#[cfg(all(target_os = "linux", feature = "hyprland"))]
fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    anyhow::ensure!(
        (0.0..=89.0).contains(&args.repose_angle),
        "--repose-angle must be between 0 and 89"
    );
    anyhow::ensure!(
        args.max_pile_depth.is_finite() && args.max_pile_depth >= 0.0,
        "--max-pile-depth must be finite and nonnegative"
    );
    anyhow::ensure!(
        args.snow_line_offset.is_finite(),
        "--snow-line-offset must be finite"
    );
    let rules = std::rc::Rc::new(config::WindowRules::load(args.config.as_deref())?);
    let parked = snow::ParkedPiles::default();
    tracing_subscriber::fmt::init();
    yuki_platform_hyprland::run(
        args.flakes,
        args.flakes != 0 || args.debug,
        !args.no_mouse,
        move |monitor| {
            Box::new(snow::Snow::new(
                monitor,
                &args,
                rules.clone(),
                parked.clone(),
            ))
        },
    )?;
    Ok(())
}

#[cfg(not(all(target_os = "linux", feature = "hyprland")))]
fn main() {
    Args::parse();
}
