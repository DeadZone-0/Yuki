use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use anyhow::{Context, ensure};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Deserialize;
use yuki_core::PileConfig;
use yuki_platform::{MonitorId, WindowInfo};

const WATCH_DEBOUNCE: Duration = Duration::from_millis(60);

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct PauseRules {
    pub fullscreen: bool,
    pub locked: bool,
    pub idle_inhibited: bool,
}

impl Default for PauseRules {
    fn default() -> Self {
        Self {
            fullscreen: true,
            locked: true,
            idle_inhibited: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub flake_count: u32,
    pub wind: f32,
    pub intensity: f32,
    pub max_pile_depth: f32,
    pub repose_angle: f32,
    pub sparkles: bool,
    pub melting: bool,
    pub melt_rate: f32,
    pub piles: bool,
    pub monitors: BTreeMap<String, bool>,
    pub ignore_classes: Vec<String>,
    pub min_window_width: f64,
    pub min_window_height: f64,
    pub snow_line_offset: Option<f32>,
    pub pause: PauseRules,
}

impl Default for AppConfig {
    fn default() -> Self {
        let pile = PileConfig::default();
        Self {
            flake_count: 900,
            wind: 6.0,
            intensity: 1.0,
            max_pile_depth: pile.max_depth,
            repose_angle: pile.repose_angle,
            sparkles: true,
            melting: false,
            melt_rate: 0.15,
            piles: true,
            monitors: BTreeMap::new(),
            ignore_classes: Vec::new(),
            min_window_width: 120.0,
            min_window_height: 72.0,
            snow_line_offset: None,
            pause: PauseRules::default(),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct CliOverrides {
    pub flakes: Option<u32>,
    pub intensity: Option<f32>,
    pub wind: Option<f32>,
    pub repose_angle: Option<f32>,
    pub max_pile_depth: Option<f32>,
    pub no_sparkles: bool,
    pub no_piles: bool,
    pub snow_line_offset: Option<f32>,
    pub default_snow_line_offset: f32,
}

impl AppConfig {
    pub fn default_path() -> Option<PathBuf> {
        dirs::config_dir().map(|dir| dir.join("yuki/config.toml"))
    }

    pub fn load(path: Option<&Path>) -> anyhow::Result<Self> {
        let Some(file) = resolve_config_path(path) else {
            return Ok(Self::default());
        };
        let source = match fs::read_to_string(&file) {
            Err(error) if path.is_none() && error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            result => result.with_context(|| format!("could not read {}", file.display()))?,
        };
        let config: Self = toml::from_str(&source)
            .with_context(|| format!("could not parse {}", file.display()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(self.flake_count <= 100_000, "flake_count must be <= 100000");
        ensure!(self.wind.is_finite(), "wind must be finite");
        ensure!(
            self.intensity.is_finite() && self.intensity >= 0.0,
            "intensity must be finite and nonnegative"
        );
        ensure!(
            (0.0..=89.0).contains(&self.repose_angle),
            "repose_angle must be between 0 and 89"
        );
        ensure!(
            self.max_pile_depth.is_finite() && self.max_pile_depth >= 0.0,
            "max_pile_depth must be finite and nonnegative"
        );
        ensure!(
            self.melt_rate.is_finite() && self.melt_rate >= 0.0,
            "melt_rate must be finite and nonnegative"
        );
        ensure!(
            [self.min_window_width, self.min_window_height]
                .into_iter()
                .all(|size| size.is_finite() && size >= 0.0),
            "window size limits must be finite and nonnegative"
        );
        ensure!(
            self.snow_line_offset.is_none_or(f32::is_finite),
            "snow_line_offset must be finite"
        );
        Ok(())
    }

    pub fn resolve(mut self, cli: &CliOverrides, ipc_intensity: Option<f32>) -> Self {
        if let Some(flakes) = cli.flakes {
            self.flake_count = flakes;
        }
        if let Some(intensity) = ipc_intensity.or(cli.intensity) {
            self.intensity = intensity;
        }
        if let Some(wind) = cli.wind {
            self.wind = wind;
        }
        if let Some(angle) = cli.repose_angle {
            self.repose_angle = angle;
        }
        if let Some(depth) = cli.max_pile_depth {
            self.max_pile_depth = depth;
        }
        if cli.no_sparkles {
            self.sparkles = false;
        }
        if cli.no_piles {
            self.piles = false;
        }
        self.snow_line_offset = Some(
            cli.snow_line_offset
                .or(self.snow_line_offset)
                .unwrap_or(cli.default_snow_line_offset),
        );
        self
    }

    pub fn active_flakes(&self) -> u32 {
        (self.flake_count as f32 * self.intensity)
            .round()
            .clamp(0.0, 100_000.0) as u32
    }

    pub fn effective_melt_rate(&self) -> f32 {
        if self.melting { self.melt_rate } else { 0.0 }
    }

    pub fn pile_config(&self) -> PileConfig {
        PileConfig {
            repose_angle: self.repose_angle,
            max_depth: self.max_pile_depth,
        }
    }

    pub fn monitor_enabled(&self, monitor: MonitorId) -> bool {
        self.monitors
            .get(&monitor.to_string())
            .copied()
            .unwrap_or(true)
    }

    pub fn collects_snow(&self, window: &WindowInfo) -> bool {
        window.rect.width >= self.min_window_width
            && window.rect.height >= self.min_window_height
            && !self.ignore_classes.contains(&window.class)
    }
}

pub fn watch(
    explicit: Option<&Path>,
    on_reload: impl Fn(AppConfig) + Send + 'static,
) -> anyhow::Result<Option<RecommendedWatcher>> {
    let Some(file) = resolve_config_path(explicit) else {
        return Ok(None);
    };
    let Some(parent) = file.parent() else {
        return Ok(None);
    };
    if explicit.is_none() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create config directory {}", parent.display()))?;
    }

    let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
    let mut watcher = notify::recommended_watcher(move |event| {
        let _ = tx.send(event);
    })
    .context("could not initialize config file watcher")?;
    watcher
        .watch(parent, RecursiveMode::NonRecursive)
        .with_context(|| format!("could not watch config directory {}", parent.display()))?;

    let target_name = file.file_name().map(std::ffi::OsStr::to_os_string);
    let explicit_file = explicit.is_some();
    thread::Builder::new()
        .name("yuki-config".into())
        .spawn(move || {
            let matches_target = |event: &Event| {
                target_name
                    .as_ref()
                    .is_none_or(|name| event.paths.iter().any(|p| p.file_name() == Some(name)))
            };
            while let Ok(first) = rx.recv() {
                let mut relevant = first.as_ref().is_ok_and(matches_target);
                while let Ok(next) = rx.recv_timeout(WATCH_DEBOUNCE) {
                    if let Ok(event) = &next {
                        relevant |= matches_target(event);
                    }
                }
                if !relevant {
                    continue;
                }
                let path = explicit_file.then_some(file.as_path());
                match AppConfig::load(path) {
                    Ok(config) => on_reload(config),
                    Err(error) => tracing::warn!(%error, "ignoring invalid config reload"),
                }
            }
        })
        .context("could not start config watcher thread")?;

    Ok(Some(watcher))
}

fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(PathBuf::from).or_else(AppConfig::default_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yuki_platform::Rect;

    #[test]
    fn ignored_classes_and_tiny_windows_are_filtered() {
        let rules: AppConfig = toml::from_str(
            "ignore_classes = ['dropdown']\nmin_window_width = 150\nmin_window_height = 70",
        )
        .unwrap();
        let mut window = WindowInfo {
            id: 1,
            rect: Rect {
                x: 10.0,
                y: 20.0,
                width: 150.0,
                height: 70.0,
            },
            z_index: 0,
            monitor: 0,
            floating: false,
            fullscreen: false,
            visible: true,
            workspace: "1".into(),
            class: "terminal".into(),
        };
        assert!(rules.collects_snow(&window));
        window.rect.height = 69.0;
        assert!(!rules.collects_snow(&window));
        window.rect.height = 70.0;
        window.class = "dropdown".into();
        assert!(!rules.collects_snow(&window));
    }

    #[test]
    fn parses_full_config_monitors_and_pause_rules() {
        let cfg: AppConfig = toml::from_str(
            r#"
flake_count = 600
wind = -12.5
intensity = 0.5
max_pile_depth = 18.0
repose_angle = 40.0
sparkles = false
melting = true
melt_rate = 0.8
piles = false
snow_line_offset = 1.5
ignore_classes = ["Waybar"]

[monitors]
"1" = false

[pause]
fullscreen = false
locked = true
idle_inhibited = false
"#,
        )
        .unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.active_flakes(), 300);
        assert_eq!(cfg.effective_melt_rate(), 0.8);
        assert!(cfg.monitor_enabled(0));
        assert!(!cfg.monitor_enabled(1));
        assert!(!cfg.pause.fullscreen);
        assert!(cfg.pause.locked);
        assert!(!cfg.pause.idle_inhibited);
    }

    #[test]
    fn cli_and_ipc_intensity_override_config() {
        let cfg = AppConfig::default();
        let cli = CliOverrides {
            intensity: Some(0.5),
            wind: Some(-20.0),
            no_piles: true,
            default_snow_line_offset: -2.0,
            ..Default::default()
        };
        let resolved = cfg.clone().resolve(&cli, None);
        assert_eq!(resolved.intensity, 0.5);
        assert_eq!(resolved.active_flakes(), 450);
        assert_eq!(resolved.wind, -20.0);
        assert!(!resolved.piles);
        assert_eq!(resolved.snow_line_offset, Some(-2.0));

        let with_ipc = cfg.resolve(&cli, Some(0.25));
        assert_eq!(with_ipc.intensity, 0.25);
        assert_eq!(with_ipc.active_flakes(), 225);
    }
}
