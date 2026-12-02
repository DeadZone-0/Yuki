use std::{
    io::{self, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError, SyncSender},
    thread,
    time::Duration,
};

#[derive(Clone, Copy)]
pub enum Cue {
    Scoop,
    Land,
    Break,
}

impl Cue {
    fn samples(self) -> &'static [u8] {
        match self {
            Self::Scoop => include_bytes!("../assets/sounds/scoop.pcm"),
            Self::Land => include_bytes!("../assets/sounds/land.pcm"),
            Self::Break => include_bytes!("../assets/sounds/break.pcm"),
        }
    }
}

#[derive(Clone, Default)]
pub struct Sound(Option<SyncSender<(Cue, f32, f32)>>);

impl Sound {
    pub fn new(muted: bool) -> Self {
        if muted || !cfg!(target_os = "linux") {
            return Self::default();
        }
        let (sender, receiver) = mpsc::sync_channel::<(Cue, f32, f32)>(8);
        let worker = thread::Builder::new()
            .name("yuki-sound".into())
            .spawn(move || {
                let mut playing: Vec<Child> = Vec::new();
                let mut pipewire = true;
                let mut stereo = Vec::new();
                loop {
                    playing.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
                    let result = if playing.is_empty() {
                        receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
                    } else {
                        receiver.recv_timeout(Duration::from_millis(100))
                    };
                    let (cue, volume, pan) = match result {
                        Ok(cue) if playing.len() < 4 => cue,
                        Ok(_) | Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    };

                    let result = player(pipewire, volume).or_else(|error| {
                        if pipewire && error.kind() == io::ErrorKind::NotFound {
                            pipewire = false;
                            player(false, volume)
                        } else {
                            Err(error)
                        }
                    });
                    let mut child = match result {
                        Ok(child) => child,
                        Err(error) => {
                            tracing::warn!(%error, "could not start snow sound playback");
                            break;
                        }
                    };
                    if let Some(mut input) = child.stdin.take() {
                        pan_clip(cue.samples(), pan, &mut stereo);
                        let _ = input.write_all(&stereo);
                    }
                    playing.push(child);
                }
                for mut child in playing {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            });
        match worker {
            Ok(_) => Self(Some(sender)),
            Err(error) => {
                tracing::warn!(%error, "could not start the sound worker");
                Self::default()
            }
        }
    }

    pub fn play(&self, cue: Cue, volume: f32, pan: f32) {
        if let Some(sender) = &self.0 {
            let _ = sender.try_send((cue, volume.clamp(0.0, 1.0), pan));
        }
    }
}

fn player(pipewire: bool, volume: f32) -> io::Result<Child> {
    let mut command = Command::new(if pipewire { "pw-play" } else { "paplay" });
    command.args(["--raw", "--rate=24000", "--channels=2"]);
    if pipewire {
        command
            .args(["--format=s16", "--latency=20ms", "--media-role=Game"])
            .arg(format!("--volume={volume:.3}"))
            .arg("-");
    } else {
        command
            .args(["--format=s16le", "--latency-msec=20", "--client-name=yuki"])
            .arg(format!("--volume={}", (volume * 65536.0) as u32));
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn pan_clip(mono: &[u8], pan: f32, stereo: &mut Vec<u8>) {
    stereo.clear();
    let gains = [(1.0 - pan).min(1.0), (1.0 + pan).min(1.0)];
    for &bytes in mono.as_chunks::<2>().0 {
        let sample = f32::from(i16::from_le_bytes(bytes));
        for gain in gains {
            stereo.extend_from_slice(&((sample * gain).round() as i16).to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positive_pan_keeps_the_right_channel_louder() {
        let mut stereo = Vec::new();
        pan_clip(&1000_i16.to_le_bytes(), 0.6, &mut stereo);
        assert_eq!(
            stereo,
            [400_i16.to_le_bytes(), 1000_i16.to_le_bytes()].concat()
        );
    }
}
