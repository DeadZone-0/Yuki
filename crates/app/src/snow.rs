use std::{f32::consts::TAU, time::Instant};

use rand::{Rng, SeedableRng};
use rand_pcg::Pcg32;
use yuki_core::STEPS_PER_SECOND;
use yuki_platform::MonitorId;
use yuki_platform_hyprland::FlakeSource;
use yuki_render::FlakeInstance;

const STEP: f64 = 1.0 / STEPS_PER_SECOND as f64;

struct Layer {
    size: f32,
    opacity: f32,
    speed: f32,
    sway: f32,
    depth: f32,
}

const LAYERS: [Layer; 3] = [
    Layer {
        size: 2.5,
        opacity: 0.30,
        speed: 28.0,
        sway: 5.0,
        depth: 0.0,
    },
    Layer {
        size: 4.0,
        opacity: 0.55,
        speed: 52.0,
        sway: 9.0,
        depth: 0.5,
    },
    Layer {
        size: 6.5,
        opacity: 0.75,
        speed: 84.0,
        sway: 14.0,
        depth: 1.0,
    },
];

struct Flake {
    x: f32,
    y: f32,
    phase: f32,
}

impl Flake {
    fn new(rng: &mut Pcg32, y: f32) -> Self {
        Self {
            x: rng.random(),
            y,
            phase: rng.random_range(0.0..TAU),
        }
    }
}

pub struct Snow {
    monitor: MonitorId,
    rng: Pcg32,
    flakes: Vec<Flake>,
    instances: Vec<FlakeInstance>,
    height: f32,
    ticks: u64,
    remainder: f64,
    last_frame: Option<Instant>,
    fps: Option<(Instant, u32)>,
}

impl Snow {
    pub fn new(monitor: MonitorId, count: u32, debug: bool) -> Self {
        let mut rng = Pcg32::seed_from_u64(monitor);
        let flakes = (0..count)
            .map(|_| {
                let y = rng.random();
                Flake::new(&mut rng, y)
            })
            .collect();
        Self {
            monitor,
            rng,
            flakes,
            instances: Vec::with_capacity(count as usize),
            height: 1.0,
            ticks: 0,
            remainder: 0.0,
            last_frame: None,
            fps: debug.then(Instant::now).map(|now| (now, 0)),
        }
    }

    fn advance(&mut self, width: f32, height: f32, elapsed: f64) {
        if height != self.height {
            let ratio = height / self.height;
            for flake in &mut self.flakes {
                flake.y *= ratio;
            }
            self.height = height;
        }

        // After an output wakes up, resume without replaying the missed frames.
        self.remainder += elapsed.min(0.1);
        while self.remainder >= STEP {
            for (flake, layer) in self.flakes.iter_mut().zip(LAYERS.iter().cycle()) {
                flake.y += layer.speed * STEP as f32;
                if flake.y > height + layer.size * 0.5 {
                    let y = -layer.size * 0.5 - self.rng.random_range(0.0..20.0);
                    *flake = Flake::new(&mut self.rng, y);
                }
            }
            self.ticks += 1;
            self.remainder -= STEP;
        }

        // Use the fractional tick to keep motion smooth above 120 Hz.
        let phase =
            ((self.ticks as f64 * STEP + self.remainder) * 0.9).rem_euclid(f64::from(TAU)) as f32;
        self.instances.clear();
        self.instances
            .extend(
                self.flakes
                    .iter()
                    .zip(LAYERS.iter().cycle())
                    .map(|(flake, layer)| FlakeInstance {
                        pos: [
                            flake.x * width + layer.sway * (phase + flake.phase).sin(),
                            flake.y + layer.speed * self.remainder as f32,
                        ],
                        size: layer.size,
                        opacity: layer.opacity,
                        depth: layer.depth,
                    }),
            );
    }
}

impl FlakeSource for Snow {
    fn frame(&mut self, (width, height): (u32, u32)) -> &[FlakeInstance] {
        let now = Instant::now();
        let elapsed = self
            .last_frame
            .replace(now)
            .map_or(0.0, |last| (now - last).as_secs_f64());
        self.advance(width as f32, height as f32, elapsed);
        if let Some((start, frames)) = &mut self.fps {
            if *frames == 0 {
                *start = now;
            }
            *frames += 1;
            let elapsed = (now - *start).as_secs_f64();
            if elapsed >= 1.0 {
                let fps = f64::from(*frames - 1) / elapsed;
                tracing::info!(
                    monitor = self.monitor,
                    fps = format_args!("{fps:.1}"),
                    "snow frame rate"
                );
                *start = now;
                *frames = 1;
            }
        }
        &self.instances
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_flakes_respawn_above_the_output() {
        let mut snow = Snow::new(1, 3, false);
        let mut repeat = Snow::new(1, 3, false);
        for scene in [&mut snow, &mut repeat] {
            scene.flakes[0].y = 2.0;
            scene.advance(800.0, 600.0, STEP);
        }
        assert_eq!(snow.instances, repeat.instances);
        assert!(snow.instances[0].pos[1] < 0.0);
    }
}
