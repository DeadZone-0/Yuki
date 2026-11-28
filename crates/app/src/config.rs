use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, ensure};
use serde::Deserialize;
use yuki_platform::WindowInfo;

#[derive(Deserialize)]
#[serde(default)]
pub struct WindowRules {
    ignore_classes: Vec<String>,
    min_window_width: f64,
    min_window_height: f64,
}

impl Default for WindowRules {
    fn default() -> Self {
        Self {
            ignore_classes: Vec::new(),
            min_window_width: 120.0,
            min_window_height: 72.0,
        }
    }
}

impl WindowRules {
    pub fn load(path: Option<&Path>) -> anyhow::Result<Self> {
        let default_path = env::var_os("XDG_CONFIG_HOME")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .map(|dir| dir.join("yuki/config.toml"));
        let Some(file) = path.or(default_path.as_deref()) else {
            return Ok(Self::default());
        };
        let source = match fs::read_to_string(file) {
            Err(error) if path.is_none() && error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            result => result.with_context(|| format!("could not read {}", file.display()))?,
        };
        let rules: Self = toml::from_str(&source)
            .with_context(|| format!("could not parse {}", file.display()))?;
        ensure!(
            [rules.min_window_width, rules.min_window_height]
                .into_iter()
                .all(|size| size.is_finite() && size >= 0.0),
            "window size limits must be finite and nonnegative"
        );
        Ok(rules)
    }

    pub fn collects_snow(&self, window: &WindowInfo) -> bool {
        window.rect.width >= self.min_window_width
            && window.rect.height >= self.min_window_height
            && !self.ignore_classes.contains(&window.class)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yuki_platform::Rect;

    #[test]
    fn ignored_classes_and_tiny_windows_are_filtered() {
        let rules: WindowRules = toml::from_str(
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
}
