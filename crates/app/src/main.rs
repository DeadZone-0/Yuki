//! yuki application entry point.

use clap::Parser;

#[cfg(all(target_os = "linux", feature = "hyprland"))]
mod snow;

#[derive(Parser)]
#[command(version, about = "A desktop snow overlay")]
struct Args {
    /// Number of snowflakes per output.
    #[arg(long, default_value_t = 2000, value_parser = clap::value_parser!(u32).range(0..=100_000))]
    flakes: u32,

    /// Log the frame rate for each output.
    #[arg(long)]
    debug: bool,
}

#[cfg(all(target_os = "linux", feature = "hyprland"))]
fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    tracing_subscriber::fmt::init();
    yuki_platform_hyprland::run(args.flakes, move |monitor| {
        Box::new(snow::Snow::new(monitor, args.flakes, args.debug))
    })?;
    Ok(())
}

#[cfg(not(all(target_os = "linux", feature = "hyprland")))]
fn main() {
    Args::parse();
}
