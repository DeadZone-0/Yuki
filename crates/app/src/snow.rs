use std::time::Instant;

use yuki_core::{COLUMN_WIDTH, Config, Rect, STEPS_PER_SECOND, Surface, World};
use yuki_platform::MonitorId;
use yuki_platform_hyprland::FrameSource;
use yuki_render::{FlakeInstance, Frame, RectInstance, snow_strip};

const STEP: f64 = 1.0 / STEPS_PER_SECOND as f64;

pub struct Snow {
    monitor: MonitorId,
    count: u32,
    world: Option<World>,
    instances: Vec<FlakeInstance>,
    remainder: f64,
    last_frame: Option<Instant>,
    debug: Option<DebugScene>,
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
            debug: debug.then(|| DebugScene {
                size: (0, 0),
                time: 0.0,
                rects: Vec::new(),
                fps: (Instant::now(), 0),
            }),
        }
    }
}

impl FrameSource for Snow {
    fn frame(&mut self, size: (u32, u32)) -> Frame<'_> {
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
        if let Some(debug) = &mut self.debug
            && debug.size != size
        {
            debug.size = size;
            debug.place_windows(world);
        }

        // After an output wakes up, resume without replaying the missed frames.
        self.remainder += elapsed.min(0.1);
        while self.remainder >= STEP {
            if let Some(debug) = &mut self.debug {
                debug.time += STEP;
                debug.place_windows(world);
            }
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
        Frame {
            flakes: &self.instances,
            rects: if let Some(debug) = &mut self.debug {
                debug.draw(world, self.monitor, now)
            } else {
                &[]
            },
        }
    }
}

struct DebugScene {
    size: (u32, u32),
    time: f64,
    rects: Vec<RectInstance>,
    fps: (Instant, u32),
}

impl DebugScene {
    fn place_windows(&self, world: &mut World) {
        let (width, height) = (self.size.0 as f32, self.size.1 as f32);
        let layout = [
            (0.10, 0.25, 0.26, 0.22),
            (0.58, 0.40, 0.26, 0.23),
            (0.25, 0.69, 0.34, 0.19),
        ];
        let surfaces = std::array::from_fn::<_, 3, _>(|index| {
            let (x, y, w, h) = layout[index];
            let sway = (self.time * 0.45 + index as f64 * 2.0).sin() as f32 * 0.045;
            Surface {
                id: index as u64,
                rect: Rect {
                    x: (x + sway) * width,
                    y: y * height,
                    width: w * width,
                    height: h * height,
                },
                z_index: index as i32,
            }
        });
        world.set_surfaces(&surfaces);
    }

    fn draw(&mut self, world: &World, monitor: MonitorId, now: Instant) -> &[RectInstance] {
        self.rects.clear();
        for field in world.heightfields() {
            let Rect {
                x,
                y,
                width,
                height,
            } = field.surface().rect;
            let stroke = 1.0_f32.min(width * 0.25).min(height * 0.25);
            for (pos, size) in [
                ([x, y], [width, stroke]),
                ([x, y + height - stroke], [width, stroke]),
                ([x, y + stroke], [stroke, height - 2.0 * stroke]),
                (
                    [x + width - stroke, y + stroke],
                    [stroke, height - 2.0 * stroke],
                ),
            ] {
                self.rects.push(RectInstance::outline(pos, size, 0.45));
            }
            snow_strip(
                &mut self.rects,
                [x, y],
                width,
                COLUMN_WIDTH,
                field.heights(),
            );
        }

        let (start, frames) = &mut self.fps;
        if *frames == 0 {
            *start = now;
        }
        *frames += 1;
        let elapsed = (now - *start).as_secs_f64();
        if elapsed >= 1.0 {
            let fps = f64::from(*frames - 1) / elapsed;
            tracing::info!(monitor, fps = format_args!("{fps:.1}"), "snow frame rate");
            *start = now;
            *frames = 1;
        }
        &self.rects
    }
}
