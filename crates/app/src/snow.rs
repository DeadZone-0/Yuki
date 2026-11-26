use std::time::Instant;

use yuki_core::{Config, STEPS_PER_SECOND, World};
use yuki_platform::MonitorId;
use yuki_platform_hyprland::FlakeSource;
use yuki_render::FlakeInstance;

const STEP: f64 = 1.0 / STEPS_PER_SECOND as f64;

pub struct Snow {
    monitor: MonitorId,
    count: u32,
    world: Option<World>,
    instances: Vec<FlakeInstance>,
    remainder: f64,
    last_frame: Option<Instant>,
    fps: Option<(Instant, u32)>,
}

impl Snow {
    pub fn new(monitor: MonitorId, count: u32, debug: bool) -> Self {
        Self {
            monitor,
            count,
            world: None,
            instances: Vec::with_capacity(count as usize),
            remainder: 0.0,
            last_frame: None,
            fps: debug.then(Instant::now).map(|now| (now, 0)),
        }
    }
}

impl FlakeSource for Snow {
    fn frame(&mut self, size: (u32, u32)) -> &[FlakeInstance] {
        let now = Instant::now();
        let elapsed = self
            .last_frame
            .replace(now)
            .map_or(0.0, |last| (now - last).as_secs_f64());
        let world = self.world.get_or_insert_with(|| {
            World::new(
                Config {
                    size,
                    flake_count: self.count,
                },
                self.monitor,
            )
        });
        world.resize(size);

        // After an output wakes up, resume without replaying the missed frames.
        self.remainder += elapsed.min(0.1);
        while self.remainder >= STEP {
            world.step(STEP as f32);
            self.remainder -= STEP;
        }

        let t = (self.remainder / STEP) as f32;
        self.instances.clear();
        self.instances
            .extend(world.flakes().iter().zip(world.previous_positions()).map(
                |(flake, previous)| {
                    let [x, y] = flake.pos;
                    FlakeInstance {
                        pos: [
                            previous[0] + (x - previous[0]) * t,
                            previous[1] + (y - previous[1]) * t,
                        ],
                        size: flake.size,
                        opacity: flake.opacity,
                        depth: flake.depth,
                    }
                },
            ));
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
