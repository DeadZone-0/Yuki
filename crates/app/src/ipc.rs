use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    thread,
};

use anyhow::{Context, bail};
use yuki_platform::{MonitorId, WakeFn};

use crate::config::{AppConfig, CliOverrides};

struct State {
    raw_config: AppConfig,
    overrides: CliOverrides,
    ipc_intensity: Option<f32>,
    effective: AppConfig,
    config_rev: u64,
    clear_gen: u64,
    enabled: bool,
}

impl State {
    fn recompute(&mut self) {
        self.effective = self
            .raw_config
            .clone()
            .resolve(&self.overrides, self.ipc_intensity);
    }
}

pub struct Control {
    state: Mutex<State>,
    wake: OnceLock<WakeFn>,
}

impl Control {
    pub fn new(config: AppConfig, overrides: CliOverrides) -> Self {
        let effective = config.clone().resolve(&overrides, None);
        Self {
            state: Mutex::new(State {
                raw_config: config,
                overrides,
                ipc_intensity: None,
                effective,
                config_rev: 0,
                clear_gen: 0,
                enabled: true,
            }),
            wake: OnceLock::new(),
        }
    }

    pub fn set_wake(&self, wake: WakeFn) {
        let _ = self.wake.set(wake);
    }

    fn wake(&self) {
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }

    pub fn reload(&self, config: AppConfig) {
        {
            let mut state = self.state.lock().unwrap();
            if state.raw_config == config && state.ipc_intensity.is_none() {
                return;
            }
            state.raw_config = config;
            state.ipc_intensity = None;
            state.recompute();
            state.config_rev += 1;
        }
        self.wake();
    }

    pub fn toggle(&self) {
        {
            let mut state = self.state.lock().unwrap();
            state.enabled = !state.enabled;
        }
        self.wake();
    }

    pub fn set_intensity(&self, value: f32) {
        {
            let mut state = self.state.lock().unwrap();
            state.ipc_intensity = Some(value);
            state.recompute();
            state.config_rev += 1;
        }
        self.wake();
    }

    pub fn clear(&self) {
        {
            let mut state = self.state.lock().unwrap();
            state.clear_gen += 1;
        }
        self.wake();
    }

    pub fn config(&self) -> AppConfig {
        self.state.lock().unwrap().effective.clone()
    }

    pub fn sync(&self, config_rev: &mut u64, clear_gen: &mut u64) -> (bool, Option<AppConfig>) {
        let state = self.state.lock().unwrap();
        let cleared = state.clear_gen != *clear_gen;
        *clear_gen = state.clear_gen;
        let updated = if state.config_rev != *config_rev {
            *config_rev = state.config_rev;
            Some(state.effective.clone())
        } else {
            None
        };
        (cleared, updated)
    }

    pub fn active(
        &self,
        monitor: MonitorId,
        fullscreen: bool,
        locked: bool,
        idle_inhibited: bool,
    ) -> bool {
        let state = self.state.lock().unwrap();
        let pause = &state.effective.pause;
        let paused = (fullscreen && pause.fullscreen)
            || (locked && pause.locked)
            || (idle_inhibited && pause.idle_inhibited);
        state.enabled && state.effective.monitor_enabled(monitor) && !paused
    }

    pub fn handle_line(&self, line: &str) -> String {
        let cmd = line.trim();
        if cmd == "toggle" {
            self.toggle();
            return "ok".into();
        }
        if cmd == "clear" {
            self.clear();
            return "ok".into();
        }
        if let Some(arg) = cmd.strip_prefix("intensity ") {
            if let Ok(value) = arg.trim().parse::<f32>()
                && value.is_finite()
                && value >= 0.0
            {
                self.set_intensity(value);
                return "ok".into();
            }
            return "err invalid intensity".into();
        }
        "err unknown command".into()
    }
}

pub fn socket_path() -> PathBuf {
    dirs::runtime_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("yuki.sock")
}

pub fn send_command(command: &str) -> anyhow::Result<()> {
    send_to(&socket_path(), command)
}

fn send_to(path: &Path, command: &str) -> anyhow::Result<()> {
    let mut stream = UnixStream::connect(path)
        .with_context(|| format!("could not connect to yuki at {}", path.display()))?;
    writeln!(stream, "{command}")?;
    stream.flush()?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    let reply = reply.trim();
    if let Some(err) = reply.strip_prefix("err ") {
        bail!("{err}");
    }
    Ok(())
}

pub struct IpcServer {
    path: PathBuf,
}

impl IpcServer {
    pub fn bind(control: Arc<Control>) -> anyhow::Result<Self> {
        Self::bind_at(socket_path(), control)
    }

    fn bind_at(path: PathBuf, control: Arc<Control>) -> anyhow::Result<Self> {
        if UnixStream::connect(&path).is_ok() {
            bail!("yuki is already running");
        }
        let _ = fs::remove_file(&path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let listener = UnixListener::bind(&path)
            .with_context(|| format!("could not bind control socket {}", path.display()))?;

        thread::Builder::new()
            .name("yuki-ipc".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    let Ok(mut stream) = incoming else {
                        break;
                    };
                    let mut line = String::new();
                    if BufReader::new(&stream).read_line(&mut line).is_ok() {
                        let response = control.handle_line(&line);
                        let _ = writeln!(stream, "{response}");
                    }
                }
            })
            .context("could not start IPC listener thread")?;

        Ok(Self { path })
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_handles_toggle_intensity_clear_and_rejects_bad_input() {
        let dir = std::env::temp_dir().join(format!("yuki-ipc-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("yuki.sock");

        let control = Arc::new(Control::new(AppConfig::default(), CliOverrides::default()));
        let _server = IpcServer::bind_at(sock.clone(), control.clone()).unwrap();

        send_to(&sock, "toggle").unwrap();
        assert!(!control.state.lock().unwrap().enabled);

        send_to(&sock, "intensity 0.5").unwrap();
        assert_eq!(control.config().intensity, 0.5);

        send_to(&sock, "clear").unwrap();
        assert_eq!(control.state.lock().unwrap().clear_gen, 1);

        assert!(send_to(&sock, "intensity -1").is_err());
        assert!(send_to(&sock, "bogus").is_err());

        drop(_server);
        let _ = fs::remove_dir_all(&dir);
    }
}
