use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::Rc,
    sync::Arc,
    time::Instant,
};

use yuki_core::{
    BallPart, COLUMN_WIDTH, Config, Heightfield, Rect, STEPS_PER_SECOND, Surface, World,
};
use yuki_platform::{FrameSource, MonitorId, MonitorInfo, SnowPointer, WindowId, WindowInfo};
use yuki_render::{FlakeInstance, Frame, PileInstance};

use crate::{
    config::AppConfig,
    ipc::Control,
    sound::{Cue, Sound},
};

const STEP: f64 = 1.0 / STEPS_PER_SECOND as f64;

pub type ParkedPiles = Rc<RefCell<BTreeMap<WindowId, (MonitorId, Heightfield)>>>;

pub struct Snow {
    monitor: MonitorId,
    seed: u64,
    width: u32,
    height: u32,
    control: Arc<Control>,
    config: AppConfig,
    config_rev: u64,
    clear_gen: u64,
    world: Option<World>,
    surfaces: Vec<Surface>,
    occluders: Vec<Surface>,
    ground_inset: f32,
    last_windows: Option<(Vec<WindowInfo>, Option<MonitorInfo>, f32)>,
    surfaces_changed: bool,
    parked: ParkedPiles,
    instances: Vec<FlakeInstance>,
    drag: Option<Drag>,
    sound: Sound,
    piles: Vec<PileInstance>,
    profile: Vec<f32>,
    sparkle_start: Option<Instant>,
    remainder: f64,
    last_frame: Option<Instant>,
    fps: Option<(Instant, u32)>,
}

struct Drag(VecDeque<([f32; 2], u32)>);

impl Drag {
    fn new(position: [f32; 2], time: u32) -> Self {
        Self(VecDeque::from([(position, time)]))
    }

    fn moved(&mut self, position: [f32; 2], time: u32) {
        let samples = &mut self.0;
        let (last, last_time) = *samples.back().unwrap();
        let dist = (position[0] - last[0]).hypot(position[1] - last[1]);
        let dt = (time.wrapping_sub(last_time) as i32).max(0) as u32;
        // Ignore stationary jitter at any polling rate so it doesn't flush a flick.
        if position == last || (dist < 2.0 && dist * 1000.0 <= 35.0 * dt as f32) {
            return;
        }
        if dt == 0 && samples.len() > 1 {
            samples.pop_back();
        }
        samples.push_back((position, time));
        while samples.len() > 2
            && (samples.len() > 64 || (time.wrapping_sub(samples[0].1) as i32).max(0) > 64)
        {
            samples.pop_front();
        }
    }

    fn release(&self, time: u32) -> [f32; 2] {
        let &(last, last_time) = self.0.back().unwrap();
        let (start, start_time) = self.0[0];
        let elapsed = (last_time.wrapping_sub(start_time) as i32).max(8) as f32;
        // Clamp negative clock skew so an earlier release timestamp keeps full momentum.
        let age = (time.wrapping_sub(last_time) as i32).max(0) as u32;
        let momentum = (1.0 - age.saturating_sub(130) as f32 / 90.0).max(0.0);
        let delta = [last[0] - start[0], last[1] - start[1]];
        if delta[0].hypot(delta[1]) < 2.0 {
            return [0.0; 2];
        }
        delta.map(|distance| distance * 1000.0 / elapsed * momentum)
    }
}

impl Snow {
    pub fn new(
        monitor: MonitorId,
        seed: u64,
        debug: bool,
        control: Arc<Control>,
        parked: ParkedPiles,
        sound: Sound,
    ) -> Self {
        let mut config_rev = 0;
        let mut clear_gen = 0;
        let (_, synced) = control.sync(&mut config_rev, &mut clear_gen);
        let config = synced.unwrap_or_else(|| control.config());
        let active_flakes = config.active_flakes();
        let sparkle_start = config.sparkles.then(Instant::now);
        Self {
            monitor,
            seed,
            width: 0,
            height: 0,
            control,
            config,
            config_rev,
            clear_gen,
            world: None,
            surfaces: Vec::new(),
            occluders: Vec::new(),
            ground_inset: 0.0,
            last_windows: None,
            surfaces_changed: false,
            parked,
            instances: Vec::with_capacity(active_flakes as usize),
            drag: None,
            sound,
            piles: Vec::new(),
            profile: Vec::new(),
            sparkle_start,
            remainder: 0.0,
            last_frame: None,
            fps: debug.then(|| (Instant::now(), 0)),
        }
    }

    fn rebuild_surfaces(
        &mut self,
        windows: &[WindowInfo],
        monitor: Option<MonitorInfo>,
        ground_inset: f32,
    ) {
        self.ground_inset = ground_inset;
        self.surfaces.clear();
        self.occluders.clear();
        let offset = self.config.snow_line_offset.unwrap_or_default();
        if let Some(monitor) = monitor {
            for window in windows.iter().filter(|window| window.visible) {
                let surface = Surface {
                    id: window.id,
                    rect: Rect {
                        x: (window.rect.x - monitor.rect.x) as f32,
                        y: (window.rect.y - monitor.rect.y) as f32 + offset,
                        width: window.rect.width as f32,
                        height: window.rect.height as f32 - offset,
                    },
                    z_index: window.z_index,
                };
                if surface.rect.valid_ledge() {
                    self.occluders.push(surface);
                    if window.monitor == monitor.id && self.config.collects_snow(window) {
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

    fn sync_control(&mut self) {
        let (cleared, updated) = self.control.sync(&mut self.config_rev, &mut self.clear_gen);
        if cleared {
            self.parked
                .borrow_mut()
                .retain(|_, (owner, _)| *owner != self.monitor);
            if let Some(world) = &mut self.world {
                world.clear_piles();
            }
        }
        if let Some(config) = updated {
            let flakes = config.active_flakes();
            let melt_rate = config.effective_melt_rate();
            let pile = config.pile_config();
            self.sparkle_start = config
                .sparkles
                .then(|| self.sparkle_start.unwrap_or_else(Instant::now));
            if let Some(world) = &mut self.world {
                world.set_wind(config.wind);
                world.set_flake_count(flakes);
                world.set_pile_config(pile);
                world.set_piles(config.piles);
                world.set_melt_rate(melt_rate);
            }
            self.config = config;
            if let Some((windows, monitor, ground_inset)) = self.last_windows.take() {
                self.rebuild_surfaces(&windows, monitor, ground_inset);
                self.last_windows = Some((windows, monitor, ground_inset));
            }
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
        self.last_windows = Some((windows.to_vec(), monitor, ground_inset));
        self.rebuild_surfaces(windows, monitor, ground_inset);
    }

    fn active(&self, fullscreen: bool, locked: bool, idle_inhibited: bool) -> bool {
        self.control
            .active(self.monitor, fullscreen, locked, idle_inhibited)
    }

    fn paused(&mut self) {
        self.last_frame = None;
        self.pointer(SnowPointer::Cancel, [0.0; 2], 0);
        if let Some((_, frames)) = &mut self.fps {
            *frames = 0;
        }
    }

    fn pointer(&mut self, event: SnowPointer, pos: [f32; 2], time: u32) {
        let Some(world) = &mut self.world else {
            return;
        };
        match event {
            SnowPointer::Press => {
                if self.drag.is_none() && world.scoop_snowball(pos) {
                    self.drag = Some(Drag::new(pos, time));
                    self.sound
                        .play(Cue::Scoop, 0.44, sound_pan(pos[0], self.width));
                }
            }
            SnowPointer::Move => {
                if let Some(drag) = &mut self.drag {
                    drag.moved(pos, time);
                    world.snowballs_mut().carry(pos);
                }
            }
            SnowPointer::Release => {
                if let Some(mut drag) = self.drag.take() {
                    let (last, _) = *drag.0.back().unwrap();
                    if (pos[0] - last[0]).hypot(pos[1] - last[1]) >= 2.0 {
                        drag.moved(pos, time);
                        world.snowballs_mut().carry(pos);
                    }
                    world.release_snowball(drag.release(time));
                }
            }
            SnowPointer::Cancel => {
                if self.drag.take().is_some() {
                    world.release_snowball([0.0; 2]);
                }
            }
        }
    }

    fn snow_input(&self, rectangles: &mut Vec<[i32; 4]>) {
        // Keep the whole overlay clickable while dragging so Wayland doesn't send Leave off the pile.
        if self.drag.is_some() && self.width > 0 && self.height > 0 {
            rectangles.push([0, 0, self.width as i32, self.height as i32]);
            return;
        }
        for pile in &self.piles {
            let [start, len] = pile.samples.map(|index| index as usize);
            let samples = &self.profile[start..start + len];
            let [x, y] = pile.origin;
            let bottom = y.floor() as i32;
            for (column, pair) in samples.windows(2).enumerate() {
                let left = column as f32 * pile.column_width;
                let right = (left + pile.column_width).min(pile.clip_x[1]);
                let x0 = (x + left.max(pile.clip_x[0])).ceil() as i32;
                let x1 = if right == pile.clip_x[1] {
                    (x + right).floor()
                } else {
                    (x + right).ceil()
                } as i32;
                let top = (y - pair[0].min(pair[1])).ceil() as i32;
                if x1 <= x0 || bottom - top < 2 {
                    continue;
                }
                if let Some(last) = rectangles.last_mut()
                    && last[0] + last[2] == x0
                    && last[1] == top
                    && last[3] == bottom - top
                {
                    last[2] = x1 - last[0];
                } else {
                    rectangles.push([x0, top, x1 - x0, bottom - top]);
                }
            }
        }
    }

    fn frame(&mut self, size: (u32, u32)) -> Frame<'_> {
        self.width = size.0;
        self.height = size.1;
        self.sync_control();
        let now = Instant::now();
        let elapsed = self
            .last_frame
            .replace(now)
            .map_or(0.0, |last| (now - last).as_secs_f64());
        let config = &self.config;
        let world = self.world.get_or_insert_with(|| {
            World::new(
                Config {
                    size,
                    flake_count: config.active_flakes(),
                    wind: config.wind,
                    piles: config.piles,
                    melt_rate: config.effective_melt_rate(),
                    pile: config.pile_config(),
                },
                self.monitor ^ self.seed,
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
        // After an output wakes up, resume without replaying the missed frames.
        self.remainder += elapsed.min(0.1);
        while self.remainder >= STEP {
            world.step(STEP as f32);
            self.remainder -= STEP;
        }

        if let Some(impact) = world.snowballs_mut().take_impact() {
            let (cue, volume) = if impact.broke {
                (Cue::Break, (impact.speed / 1000.0).clamp(0.24, 0.62))
            } else {
                (Cue::Land, (impact.speed / 700.0).clamp(0.15, 0.35))
            };
            self.sound
                .play(cue, volume, sound_pan(impact.x, self.width));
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

fn sound_pan(x: f32, width: u32) -> f32 {
    (2.0 * x / width.max(1) as f32 - 1.0).clamp(-1.0, 1.0) * 0.65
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

#[cfg(test)]
mod tests {
    use super::Drag;

    #[test]
    fn flick_survives_release_delay_and_timestamp_wrap() {
        let mut drag = Drag::new([5.0, 30.0], u32::MAX - 59);
        for (pos, time) in [
            ([17.0, 22.0], u32::MAX - 39),
            ([29.0, 14.0], u32::MAX - 19),
            ([30.0, 14.0], 0),
        ] {
            drag.moved(pos, time);
        }
        let velocity = drag.release(100);
        assert!(velocity[0] > 400.0 && velocity[1] < -250.0);
        assert_eq!(drag.release(300), [0.0; 2]);
    }

    #[test]
    fn a_short_flick_after_a_pause_keeps_its_speed_despite_tail_jitter() {
        let mut drag = Drag::new([0.0, 100.0], 0);
        drag.moved([0.0, 70.0], 140);
        drag.moved([18.0, 70.0], 300);
        drag.moved([33.0, 71.0], 316);
        drag.moved([47.0, 71.0], 332);
        drag.moved([46.4, 71.4], 380);
        let [x, y] = drag.release(427);
        assert!(x > 390.0 && y.abs() < 100.0, "{x} {y}");
    }

    #[test]
    fn continuous_small_movements_keep_their_velocity_at_release() {
        let mut drag = Drag::new([0.0, 50.0], 0);
        for frame in 1..=80 {
            drag.moved([frame as f32 * 0.6, 50.0], frame * 4);
        }
        assert!((drag.release(322)[0] - 150.0).abs() < 1.0);
    }

    #[test]
    fn slow_drag_and_click_without_movement_stay_soft() {
        let mut drag = Drag::new([5.0, 30.0], 0);
        assert_eq!(drag.release(10), [0.0; 2]);
        drag.moved([7.0, 28.0], 300);
        assert!(drag.release(320)[0] < 30.0);
    }

    #[test]
    fn high_rate_tail_jitter_does_not_erase_a_flick() {
        let mut drag = Drag::new([0.0, 200.0], 0);
        drag.moved([30.0, 170.0], 20);
        drag.moved([65.0, 140.0], 40);
        for step in 1..=6 {
            drag.moved([65.0 + step as f32 * 0.2, 140.0], 40 + step * 12);
        }
        let [vx, vy] = drag.release(120);
        assert!(vx > 400.0 && vy < -400.0, "{vx} {vy}");
    }
}
