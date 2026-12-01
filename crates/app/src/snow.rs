use std::{cell::RefCell, collections::BTreeMap, rc::Rc, time::Instant};

use yuki_core::{
    BallPart, COLUMN_WIDTH, Config, Heightfield, PileConfig, Rect, STEPS_PER_SECOND, Surface, World,
};
use yuki_platform::{MonitorId, MonitorInfo, WindowId, WindowInfo};
use yuki_platform_hyprland::{FrameSource, SnowballAction};
use yuki_render::{FlakeInstance, Frame, PileInstance};

use crate::{Args, config::WindowRules};

const STEP: f64 = 1.0 / STEPS_PER_SECOND as f64;

pub type ParkedPiles = Rc<RefCell<BTreeMap<WindowId, (MonitorId, Heightfield)>>>;

pub struct Snow {
    monitor: MonitorId,
    count: u32,
    pile: PileConfig,
    world: Option<World>,
    surfaces: Vec<Surface>,
    occluders: Vec<Surface>,
    ground_inset: f32,
    rules: Rc<WindowRules>,
    surfaces_changed: bool,
    parked: ParkedPiles,
    snow_line_offset: f32,
    instances: Vec<FlakeInstance>,
    snowball_actions: Vec<(SnowballAction, [f32; 2])>,
    incoming_ball: Option<((f32, u64), [f32; 2])>,
    piles: Vec<PileInstance>,
    profile: Vec<f32>,
    sparkle_start: Option<Instant>,
    remainder: f64,
    last_frame: Option<Instant>,
    fps: Option<(Instant, u32)>,
}

impl Snow {
    pub fn new(
        monitor: MonitorId,
        args: &Args,
        rules: Rc<WindowRules>,
        parked: ParkedPiles,
    ) -> Self {
        Self {
            monitor,
            count: args.flakes,
            pile: PileConfig {
                repose_angle: args.repose_angle,
                max_depth: args.max_pile_depth,
            },
            world: None,
            surfaces: Vec::new(),
            occluders: Vec::new(),
            ground_inset: 0.0,
            rules,
            surfaces_changed: false,
            parked,
            snow_line_offset: args.snow_line_offset,
            instances: Vec::with_capacity(args.flakes as usize),
            snowball_actions: Vec::new(),
            incoming_ball: None,
            piles: Vec::new(),
            profile: Vec::new(),
            sparkle_start: (!args.no_sparkles).then(Instant::now),
            remainder: 0.0,
            last_frame: None,
            fps: args.debug.then(|| (Instant::now(), 0)),
        }
    }
}

impl FrameSource for Snow {
    fn set_windows(
        &mut self,
        windows: &[WindowInfo],
        monitor: Option<MonitorInfo>,
        ground_inset: f32,
    ) {
        self.ground_inset = ground_inset;
        self.surfaces.clear();
        self.occluders.clear();
        if let Some(monitor) = monitor {
            // Both IPC geometry and the layer surface use logical pixels.
            for window in windows.iter().filter(|window| window.visible) {
                let surface = Surface {
                    id: window.id,
                    rect: Rect {
                        x: (window.rect.x - monitor.rect.x) as f32,
                        y: (window.rect.y - monitor.rect.y) as f32 + self.snow_line_offset,
                        width: window.rect.width as f32,
                        height: window.rect.height as f32 - self.snow_line_offset,
                    },
                    z_index: window.z_index,
                };
                if surface.rect.valid_ledge() {
                    self.occluders.push(surface);
                    if window.monitor == monitor.id && self.rules.collects_snow(window) {
                        self.surfaces.push(surface);
                    }
                }
            }
        }
        self.surfaces_changed = true;
        if let Some(world) = &mut self.world {
            let exists = |id| windows.iter().any(|window| window.id == id);
            let mut parked = self.parked.borrow_mut();
            for (_, (_, pile)) in
                parked.extract_if(.., |&id, (owner, _)| *owner == self.monitor && !exists(id))
            {
                world.close_pile(pile);
            }
            let departed =
                world.take_surfaces(|id| !self.surfaces.iter().any(|surface| surface.id == id));
            for pile in departed {
                let id = pile.surface().id;
                if exists(id) {
                    parked.insert(id, (self.monitor, pile));
                } else {
                    world.close_pile(pile);
                }
            }
        }
    }

    fn paused(&mut self) {
        self.last_frame = None;
        self.snowball_actions.clear();
        if let Some((_, frames)) = &mut self.fps {
            *frames = 0;
        }
    }

    fn snowball(&mut self, action: SnowballAction, pos: [f32; 2]) {
        self.snowball_actions.push((action, pos));
    }

    fn is_holding_snowball(&self) -> bool {
        self.incoming_ball.is_some()
            || self
                .world
                .as_ref()
                .is_some_and(|world| world.snowballs().is_holding())
    }

    fn take_held_snowball(&mut self) -> Option<(f32, u64)> {
        self.incoming_ball
            .take()
            .map(|(body, _)| body)
            .or_else(|| self.world.as_mut()?.snowballs_mut().take_held())
    }

    fn carry_snowball(&mut self, pos: [f32; 2], incoming: Option<(f32, u64)>) {
        if let Some(world) = &mut self.world {
            world.snowballs_mut().carry(pos, incoming);
        } else if let Some(body) = incoming.or(self.incoming_ball.map(|(body, _)| body)) {
            self.incoming_ball = Some((body, pos));
        }
    }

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
                    pile: self.pile,
                },
                self.monitor,
            )
        });
        world.resize(size);
        world.set_ground_inset(self.ground_inset);
        if self.surfaces_changed {
            let mut parked = self.parked.borrow_mut();
            for &surface in &self.surfaces {
                if let Some((_, pile)) = parked.remove(&surface.id) {
                    world.restore_surface(pile, surface);
                }
            }
            world.set_surfaces(&self.surfaces);
            world.set_occluders(&self.occluders);
            self.surfaces_changed = false;
        }
        if let Some((body, pos)) = self.incoming_ball.take() {
            world.snowballs_mut().carry(pos, Some(body));
        }
        for (action, pos) in self.snowball_actions.drain(..) {
            match action {
                SnowballAction::Use => world.use_snowball(pos),
                SnowballAction::Drop => world.drop_snowball(pos),
            }
        }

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
                |(flake, previous)| FlakeInstance {
                    pos: interpolate(previous, flake.pos, t),
                    size: flake.size,
                    opacity: flake.opacity,
                    depth: flake.depth,
                    aspect: 1.0,
                    style: 0,
                },
            ));
        self.instances
            .extend(world.clumps().iter().map(|grain| FlakeInstance {
                pos: interpolate(grain.previous_pos, grain.pos, t),
                size: grain.render_width().max(3.4),
                opacity: grain.opacity(),
                depth: 1.0,
                aspect: grain.aspect,
                style: 1,
            }));
        world
            .snowballs()
            .draw(world.ground(), t, |pos, radius, part| {
                self.instances.push(FlakeInstance {
                    pos,
                    size: radius * 2.0,
                    opacity: 1.0,
                    depth: 1.0,
                    aspect: 1.0,
                    style: match part {
                        BallPart::Plain => 2,
                        BallPart::Buttons => 3,
                        BallPart::Face => 4,
                    },
                });
            });
        self.piles.clear();
        self.profile.clear();
        let sparkle_time = self
            .sparkle_start
            .map_or(-1.0, |start| ((now - start).as_secs_f64() % 64.0) as f32);
        for field in std::iter::once(world.ground()).chain(world.heightfields()) {
            collect_pile(&mut self.piles, &mut self.profile, field, sparkle_time);
        }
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
                (*start, *frames) = (now, 1);
            }
        }
        Frame {
            flakes: &self.instances,
            piles: &self.piles,
            pile_heights: &self.profile,
        }
    }
}

fn interpolate(from: [f32; 2], to: [f32; 2], t: f32) -> [f32; 2] {
    [
        from[0] + (to[0] - from[0]) * t,
        from[1] + (to[1] - from[1]) * t,
    ]
}

fn collect_pile(
    piles: &mut Vec<PileInstance>,
    profile: &mut Vec<f32>,
    field: &Heightfield,
    sparkle_time: f32,
) {
    if field.visible_ranges().is_empty() {
        return;
    }
    let surface = field.surface();
    let Rect { x, y, width, .. } = surface.rect;
    let start = profile.len();
    profile.extend(field.profile());
    let max_height = profile[start..].iter().copied().fold(0.0, f32::max);
    if max_height == 0.0 {
        profile.truncate(start);
        return;
    }
    piles.extend(field.visible_ranges().iter().map(|range| PileInstance {
        origin: [x, y],
        size: [width, max_height],
        column_width: COLUMN_WIDTH,
        clip_x: [range.start, range.end],
        samples: [start as u32, (profile.len() - start) as u32],
        seed: (surface.id % 1021) as u32,
        sparkle_time,
    }));
}
