//! Platform independent snow simulation.

mod clump;
mod noise;
mod snowball;
mod surface;

pub use clump::Clump;
pub use snowball::{BallImpact, BallPart, Snowballs};
pub use surface::{COLUMN_WIDTH, Heightfield, Rect, Surface};

use rand::{Rng, SeedableRng, seq::SliceRandom};
use rand_pcg::Pcg32;
use surface::{Mass, mass};

/// The number of fixed simulation steps per second.
pub const STEPS_PER_SECOND: u32 = 120;

const MARGIN: f32 = 24.0;
const GRAVITY: f32 = 90.0;
const WIND: f32 = 6.0;
const CLOSE_RELEASE_TIME: f64 = 0.3;
const LAYERS: [(f32, f32, f32); 3] = [(2.5, 0.30, 0.0), (4.0, 0.55, 0.5), (6.5, 0.75, 1.0)];

pub struct Config {
    /// Width and height in logical pixels.
    pub size: (u32, u32),
    pub flake_count: u32,
    pub wind: f32,
    pub piles: bool,
    pub melt_rate: f32,
    pub pile: PileConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            size: (1, 1),
            flake_count: 900,
            wind: WIND,
            piles: true,
            melt_rate: 0.0,
            pile: PileConfig::default(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct PileConfig {
    /// Slope at which moving snow settles, in degrees.
    pub repose_angle: f32,
    /// Maximum depth in logical pixels.
    pub max_depth: f32,
}

impl Default for PileConfig {
    fn default() -> Self {
        Self {
            repose_angle: 37.0,
            max_depth: 23.0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Flake {
    pub pos: [f32; 2],
    pub size: f32,
    pub opacity: f32,
    pub depth: f32,
}

impl Flake {
    /// Maximum fall speed for this flake.
    pub fn terminal_velocity(&self) -> f32 {
        12.0 + 7.0 * self.size + 24.0 * self.depth
    }
}

struct Motion {
    previous_pos: [f32; 2],
    velocity: [f32; 2],
    settling_speed: f32,
    glide_strength: f32,
    glide_rate: f32,
    glide_phase: f32,
}

pub struct World {
    size: (u32, u32),
    rng: Pcg32,
    noise_seed: u32,
    time: f64,
    flakes: Vec<Flake>,
    motion: Vec<Motion>,
    heightfields: Vec<Heightfield>,
    ground: Heightfield,
    ground_inset: f32,
    clumps: Vec<Clump>,
    pending_clumps: Vec<(f64, Clump)>,
    snowballs: Snowballs,
    wind: f32,
    piles: bool,
    melt_rate: f32,
    slope: f32,
    max_depth: f32,
    pile_ticks: u8,
}

fn spawn_flake(
    rng: &mut Pcg32,
    layer_index: usize,
    width: f32,
    height: f32,
    wind_base: f32,
    time: f32,
    noise_seed: u32,
) -> (Flake, Motion) {
    let (base_size, opacity, depth) = LAYERS[layer_index % LAYERS.len()];
    let size = base_size * rng.random_range(0.8..1.2);
    let flake = Flake {
        pos: [rng.random::<f32>() * width, rng.random::<f32>() * height],
        size,
        opacity,
        depth,
    };
    let settling_speed = flake.terminal_velocity() * rng.random_range(0.72..1.0);
    let glide_strength = 18.0 * rng.random::<f32>().powi(2);
    let glide_rate = rng.random_range(0.22..0.75);
    let glide_phase = rng.random_range(0.0..2048.0);
    let [wind_x, _] = airflow(flake.pos, wind_base, time, noise_seed);
    let motion = Motion {
        previous_pos: flake.pos,
        velocity: [wind_x, settling_speed],
        settling_speed,
        glide_strength,
        glide_rate,
        glide_phase,
    };
    (flake, motion)
}

fn sanitize_pile(pile: PileConfig) -> (f32, f32) {
    let defaults = PileConfig::default();
    let angle = if pile.repose_angle.is_finite() {
        pile.repose_angle.clamp(0.0, 89.0)
    } else {
        defaults.repose_angle
    };
    let max_depth = if pile.max_depth.is_finite() {
        pile.max_depth.max(0.0)
    } else {
        defaults.max_depth
    };
    (angle.to_radians().tan(), max_depth)
}

impl World {
    pub fn new(config: Config, seed: u64) -> Self {
        let size = (config.size.0.max(1), config.size.1.max(1));
        let (width, height) = (size.0 as f32, size.1 as f32);
        let mut rng = Pcg32::seed_from_u64(seed);
        let noise_seed = rng.random();
        let wind = if config.wind.is_finite() {
            config.wind
        } else {
            WIND
        };
        let melt_rate = if config.melt_rate.is_finite() {
            config.melt_rate.max(0.0)
        } else {
            0.0
        };
        let count = config.flake_count as usize;
        let mut flakes = Vec::with_capacity(count);
        let mut motion = Vec::with_capacity(count);

        for idx in 0..count {
            let (f, m) = spawn_flake(&mut rng, idx, width, height, wind, 0.0, noise_seed);
            flakes.push(f);
            motion.push(m);
        }

        let (slope, max_depth) = sanitize_pile(config.pile);

        Self {
            size,
            rng,
            noise_seed,
            time: 0.0,
            flakes,
            motion,
            heightfields: Vec::new(),
            ground: Heightfield::ground(size, max_depth),
            ground_inset: 0.0,
            clumps: Vec::new(),
            pending_clumps: Vec::new(),
            snowballs: Snowballs::default(),
            wind,
            piles: config.piles,
            melt_rate,
            slope,
            max_depth,
            pile_ticks: 0,
        }
    }

    pub fn set_wind(&mut self, wind: f32) {
        if wind.is_finite() {
            self.wind = wind;
        }
    }

    pub fn set_melt_rate(&mut self, rate: f32) {
        self.melt_rate = if rate.is_finite() { rate.max(0.0) } else { 0.0 };
    }

    pub fn set_flake_count(&mut self, count: u32) {
        let target = count as usize;
        let current = self.flakes.len();
        if target < current {
            self.flakes.truncate(target);
            self.motion.truncate(target);
        } else if target > current {
            let (width, height) = (self.size.0 as f32, self.size.1 as f32);
            let time = self.time as f32;
            let wind = self.wind + gust_velocity(self.wind, time, self.noise_seed);
            self.flakes.reserve(target - current);
            self.motion.reserve(target - current);
            for idx in current..target {
                let (f, m) = spawn_flake(
                    &mut self.rng,
                    idx,
                    width,
                    height,
                    wind,
                    time,
                    self.noise_seed,
                );
                self.flakes.push(f);
                self.motion.push(m);
            }
        }
    }

    pub fn set_pile_config(&mut self, pile: PileConfig) {
        let (slope, max_depth) = sanitize_pile(pile);
        self.slope = slope;
        if (self.max_depth - max_depth).abs() > f32::EPSILON {
            self.max_depth = max_depth;
            self.ground.set_max_depth(max_depth);
            for field in &mut self.heightfields {
                field.set_max_depth(max_depth);
            }
        }
    }

    pub fn set_piles(&mut self, enabled: bool) {
        self.piles = enabled;
        if !enabled {
            self.ground.clear();
            for field in &mut self.heightfields {
                field.clear();
            }
            self.pending_clumps.clear();
        }
    }

    pub fn flakes(&self) -> &[Flake] {
        &self.flakes
    }

    /// Positions from the previous tick, reset to the spawn point on respawn.
    pub fn previous_positions(&self) -> impl Iterator<Item = [f32; 2]> + '_ {
        self.motion.iter().map(|motion| motion.previous_pos)
    }

    pub fn heightfields(&self) -> &[Heightfield] {
        &self.heightfields
    }

    pub fn ground(&self) -> &Heightfield {
        &self.ground
    }

    pub fn set_ground_inset(&mut self, inset: f32) {
        let inset = if inset.is_finite() {
            inset.max(0.0)
        } else {
            0.0
        };
        if self.ground_inset != inset {
            self.ground_inset = inset;
            self.ground.resize_ground(self.size, inset);
        }
    }

    pub fn set_occluders(&mut self, surfaces: &[Surface]) {
        for field in &mut self.heightfields {
            field.set_occluders(surfaces);
        }
    }

    pub fn clumps(&self) -> &[Clump] {
        &self.clumps
    }

    pub fn snowballs(&self) -> &Snowballs {
        &self.snowballs
    }

    pub fn snowballs_mut(&mut self) -> &mut Snowballs {
        &mut self.snowballs
    }

    pub fn scoop_snowball(&mut self, pos: [f32; 2]) -> bool {
        if self.snowballs.is_holding() {
            return false;
        }
        let [x, y] = pos;
        let closest = self
            .heightfields
            .iter_mut()
            .rev()
            .chain(std::iter::once(&mut self.ground))
            .filter_map(|field| {
                let top = field.snow_y(x)?;
                (top <= y && y < field.surface().rect.y).then_some((top, field))
            })
            .min_by(|(a, _), (b, _)| (a - y).abs().total_cmp(&(b - y).abs()));
        if let Some((top, field)) = closest
            && let Some((radius, mass)) = field.scoop(x)
        {
            self.snowballs.hold([x, top - radius], (radius, mass));
            true
        } else {
            false
        }
    }

    pub fn release_snowball(&mut self, velocity: [f32; 2]) {
        self.snowballs
            .release(velocity, &self.ground, &self.heightfields);
    }

    /// Updates the visible ledges. Take hidden or closing piles before calling this.
    pub fn set_surfaces(&mut self, surfaces: &[Surface]) {
        let valid = |surface: &&Surface| surface.rect.valid_ledge();
        self.heightfields.retain(|field| {
            surfaces
                .iter()
                .filter(valid)
                .any(|surface| surface.id == field.surface.id)
        });
        for &surface in surfaces.iter().filter(valid) {
            if let Some(field) = self
                .heightfields
                .iter_mut()
                .find(|field| field.surface.id == surface.id)
            {
                field.move_to(surface, self.time, &mut self.clumps);
            } else {
                self.heightfields
                    .push(Heightfield::new(surface, self.max_depth));
            }
        }
        self.heightfields
            .sort_unstable_by_key(|field| (field.surface.z_index, field.surface.id));
    }

    pub fn take_surfaces(&mut self, mut take: impl FnMut(u64) -> bool) -> Vec<Heightfield> {
        self.heightfields
            .extract_if(.., |field| take(field.surface.id))
            .collect()
    }

    pub fn restore_surface(&mut self, mut field: Heightfield, surface: Surface) {
        if surface.rect.valid_ledge() {
            field.restore(surface, &mut self.clumps);
            self.heightfields.push(field);
        }
    }

    fn scatter_pile(
        field: &mut Heightfield,
        time: f64,
        clumps: &mut Vec<Clump>,
        pending_clumps: &mut Vec<(f64, Clump)>,
    ) {
        let first = clumps.len();
        field.release(1.0, clumps);
        let released = &mut clumps[first..];
        // Shuffle the release order so the fall travels across the whole ledge.
        released.shuffle(&mut Pcg32::seed_from_u64(field.surface.id));
        let interval = CLOSE_RELEASE_TIME / released.len().saturating_sub(1).max(1) as f64;
        pending_clumps.extend(
            clumps
                .drain(first..)
                .enumerate()
                .map(|(index, grain)| (time + index as f64 * interval, grain)),
        );
    }

    pub fn close_pile(&mut self, mut field: Heightfield) {
        Self::scatter_pile(
            &mut field,
            self.time,
            &mut self.clumps,
            &mut self.pending_clumps,
        );
    }

    pub fn clear_piles(&mut self) {
        self.ground.clear();
        for field in &mut self.heightfields {
            field.clear();
        }
        self.clumps.clear();
        self.pending_clumps.clear();
        self.snowballs.clear();
    }

    pub fn resize(&mut self, size: (u32, u32)) {
        let size = (size.0.max(1), size.1.max(1));
        if size == self.size {
            return;
        }

        let (width, height) = (size.0 as f32, size.1 as f32);
        let (scale_x, scale_y) = (width / self.size.0 as f32, height / self.size.1 as f32);
        let scale_position = |pos: &mut [f32; 2]| {
            pos[0] = (pos[0] * scale_x).clamp(-MARGIN, width + MARGIN);
            pos[1] = (pos[1] * scale_y).clamp(-MARGIN, height + MARGIN);
        };
        for (flake, motion) in self.flakes.iter_mut().zip(&mut self.motion) {
            scale_position(&mut flake.pos);
            scale_position(&mut motion.previous_pos);
        }
        self.clumps.retain(|clump| !clump.settling());
        for clump in self
            .clumps
            .iter_mut()
            .chain(self.pending_clumps.iter_mut().map(|(_, grain)| grain))
        {
            scale_position(&mut clump.pos);
            scale_position(&mut clump.previous_pos);
        }
        self.ground.resize_ground(size, self.ground_inset);
        self.size = size;
    }

    /// Advances by a timestep in seconds.
    pub fn step(&mut self, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }

        self.time += f64::from(dt);
        self.clumps.extend(
            self.pending_clumps
                .extract_if(.., |(due, _)| *due <= self.time)
                .map(|(_, grain)| grain),
        );
        let time = self.time as f32;
        let gust = gust_velocity(self.wind, time, self.noise_seed);
        let wind_base = self.wind + gust;
        let (width, height) = (self.size.0 as f32, self.size.1 as f32);
        let ground_y = self.ground.surface().rect.y;

        for (flake, motion) in self.flakes.iter_mut().zip(&mut self.motion) {
            motion.previous_pos = flake.pos;
            let [x, y] = flake.pos;
            let [wind_x, wind_y] = airflow(flake.pos, wind_base, time, self.noise_seed);
            let glide = noise::drift(
                time * motion.glide_rate + motion.glide_phase,
                self.noise_seed,
            ) * motion.glide_strength;
            let response = (GRAVITY / motion.settling_speed * dt).min(1.0);
            let fall = (motion.settling_speed + wind_y).clamp(0.0, flake.terminal_velocity());

            // Drag lets nearby flakes follow the same gust at different rates.
            motion.velocity[0] += (wind_x + glide - motion.velocity[0]) * response;
            motion.velocity[1] += (fall - motion.velocity[1]) * response;
            flake.pos = [x + motion.velocity[0] * dt, y + motion.velocity[1] * dt];

            let radius = flake.size * 0.5;
            let start = [x, y + radius];
            let end = [flake.pos[0], flake.pos[1] + radius];
            let mass = flake_mass(flake.size);
            let landed = self.piles
                && land(
                    self.heightfields
                        .iter_mut()
                        .chain(std::iter::once(&mut self.ground)),
                    start,
                    end,
                    mass,
                );
            let at_bottom = end[1] >= ground_y && (0.0..width).contains(&end[0]);
            if self.piles && !landed && at_bottom {
                self.ground.deposit((end[0] / COLUMN_WIDTH) as usize, mass);
            }
            if landed
                || at_bottom
                || flake.pos[0] < -radius
                || flake.pos[0] > width + radius
                || flake.pos[1] > height + radius
            {
                flake.pos = [
                    self.rng.random::<f32>() * width,
                    self.rng.random_range(-MARGIN..-radius),
                ];
                motion.previous_pos = flake.pos;
                let [wind_x, wind_y] = airflow(flake.pos, wind_base, time, self.noise_seed);
                motion.velocity = [
                    wind_x + glide,
                    (motion.settling_speed + wind_y).clamp(0.0, flake.terminal_velocity()),
                ];
            }
        }

        let fields = &mut self.heightfields;
        let ground = &mut self.ground;
        let collect_piles = self.piles;
        self.clumps.retain_mut(|clump| {
            let start = [clump.pos[0], clump.pos[1] + clump.vertical_radius()];
            let wind = airflow(clump.pos, wind_base, time, self.noise_seed);
            if !clump.step(dt, wind) {
                return false;
            }
            if clump.settling() {
                return true;
            }

            if !collect_piles {
                return clump.pos[1] - clump.vertical_radius() < height
                    && clump.pos[0] >= -MARGIN
                    && clump.pos[0] <= width + MARGIN;
            }

            let radius = clump.vertical_radius();
            let end = [clump.pos[0], clump.pos[1] + radius];
            let landing = first_landing(
                fields.iter_mut().chain(std::iter::once(&mut *ground)),
                start,
                end,
            );
            if let Some((t, column, field)) = landing {
                let point = [
                    start[0] + (end[0] - start[0]) * t,
                    start[1] + (end[1] - start[1]) * t,
                ];
                let spread = clump.impact(point);
                field.spread_impact(column, clump.mass, spread);
            } else if end[1] >= ground_y && (0.0..width).contains(&end[0]) {
                let spread = clump.impact([end[0], ground_y]);
                ground.spread_impact((end[0] / COLUMN_WIDTH) as usize, clump.mass, spread);
            } else {
                return clump.pos[1] - radius < height
                    && clump.pos[0] >= -MARGIN
                    && clump.pos[0] <= width + MARGIN;
            }
            clump.mass = 0;
            true
        });

        // Melt, blow, and relax every fourth tick to limit pile work.
        self.pile_ticks = (self.pile_ticks + 1) % 4;
        if self.pile_ticks == 0 {
            let step_dt = dt * 4.0;
            for field in std::iter::once(ground).chain(fields.iter_mut()) {
                field.melt(self.melt_rate, step_dt);
                field.blow(gust, time, step_dt, &mut self.clumps);
                field.relax(self.slope);
            }
        }
        for field in fields.iter_mut() {
            let window_speed = field.horizontal_speed(dt);
            field.slosh(dt);
            field.shed_edges(self.slope, dt, window_speed, &mut self.clumps);
        }
        self.snowballs
            .step(dt, &mut self.ground, fields, &mut self.clumps);
    }
}

fn gust_velocity(wind: f32, time: f32, seed: u32) -> f32 {
    let wave = noise::drift(time * 0.14, seed ^ 0x517c_c1b7);
    let excess = (wave.abs() - 0.58) / 0.42;
    if excess <= 0.0 {
        return 0.0;
    }
    let pulse = excess * excess * (3.0 - 2.0 * excess);
    let sign = if wind.abs() >= 1.0 {
        wind.signum()
    } else {
        wave.signum()
    };
    sign * pulse * (55.0 + wind.abs() * 0.8)
}

fn airflow([x, y]: [f32; 2], wind_base: f32, time: f32, seed: u32) -> [f32; 2] {
    let [broad_x, broad_y] = noise::curl(x / 180.0 - time * 0.045, y / 180.0, seed);
    let [eddy_x, eddy_y] = noise::curl(
        x / 68.0 + time * 0.055,
        y / 68.0 + time * 0.035,
        seed ^ 0xcc9e_2d51,
    );
    [
        wind_base + 15.0 * broad_x + 4.0 * eddy_x,
        3.5 * broad_y + 1.5 * eddy_y,
    ]
}

fn flake_mass(size: f32) -> Mass {
    mass(f64::from(size).powi(2) * 0.14)
}

fn land<'a>(
    fields: impl IntoIterator<Item = &'a mut Heightfield>,
    start: [f32; 2],
    end: [f32; 2],
    mass: Mass,
) -> bool {
    if let Some((_, column, field)) = first_landing(fields, start, end) {
        field.deposit(column, mass);
        true
    } else {
        false
    }
}

fn first_landing<'a>(
    fields: impl IntoIterator<Item = &'a mut Heightfield>,
    start: [f32; 2],
    end: [f32; 2],
) -> Option<(f32, usize, &'a mut Heightfield)> {
    if end[1] <= start[1] {
        return None;
    }

    let mut best = None;
    for field in fields {
        if let Some((t, column)) = field.landing(start, end) {
            let priority = (field.surface.z_index, field.surface.id);
            if best.as_ref().is_none_or(|(best_t, best_priority, _, _)| {
                t < *best_t || (t == *best_t && priority > *best_priority)
            }) {
                best = Some((t, priority, column, field));
            }
        }
    }
    best.map(|(t, _, column, field)| (t, column, field))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / STEPS_PER_SECOND as f32;

    fn world(size: (u32, u32), flake_count: u32) -> World {
        World::new(
            Config {
                size,
                flake_count,
                ..Config::default()
            },
            17,
        )
    }

    #[test]
    fn simulation_runs_at_120_hz() {
        assert_eq!(STEPS_PER_SECOND, 120);
    }

    #[test]
    fn same_seed_and_steps_produce_identical_bits() {
        let (mut a, mut b) = (world((160, 90), 24), world((160, 90), 24));
        for _ in 0..600 {
            a.step(DT);
            b.step(DT);
        }
        for (a, b) in a.flakes().iter().zip(b.flakes()) {
            let bits =
                |f: &Flake| [f.pos[0], f.pos[1], f.size, f.opacity, f.depth].map(f32::to_bits);
            assert_eq!(bits(a), bits(b));
        }
        for (a, b) in a.motion.iter().zip(&b.motion) {
            assert_eq!(
                a.previous_pos.map(f32::to_bits),
                b.previous_pos.map(f32::to_bits)
            );
            assert_eq!(a.velocity.map(f32::to_bits), b.velocity.map(f32::to_bits));
            let params = |m: &Motion| {
                [
                    m.settling_speed,
                    m.glide_strength,
                    m.glide_rate,
                    m.glide_phase,
                ]
                .map(f32::to_bits)
            };
            assert_eq!(params(a), params(b));
        }
        assert_eq!(a.time.to_bits(), b.time.to_bits());
        assert_eq!(a.rng.random::<u64>(), b.rng.random::<u64>());
    }

    #[test]
    fn flakes_respawn_above_the_screen_and_stay_inside_the_margin() {
        let mut world = world((64, 48), 24);
        for (flake, pos) in world
            .flakes
            .iter_mut()
            .zip([[-10.0, 10.0], [74.0, 10.0], [10.0, 58.0]])
        {
            flake.pos = pos;
        }
        world.step(DT);
        for (flake, previous) in world
            .flakes()
            .iter()
            .zip(world.previous_positions())
            .take(3)
        {
            assert!((-MARGIN..=-flake.size * 0.5).contains(&flake.pos[1]));
            assert_eq!(flake.pos, previous);
        }

        for _ in 0..600 {
            world.step(DT);
            for flake in world.flakes() {
                assert!((-MARGIN..=64.0 + MARGIN).contains(&flake.pos[0]));
                assert!((-MARGIN..=48.0 + MARGIN).contains(&flake.pos[1]));
            }
        }
    }

    fn surface(id: u64, x: f32, y: f32, z_index: i32) -> Surface {
        Surface {
            id,
            rect: Rect {
                x,
                y,
                width: 9.0,
                height: 30.0,
            },
            z_index,
        }
    }

    #[test]
    fn flakes_land_on_the_pile_and_pass_through_the_interior() {
        let mut world = world((100, 100), 1);
        world.set_surfaces(&[surface(1, 10.0, 30.0, 0)]);
        world.flakes[0].pos = [13.0, 28.0];
        world.flakes[0].size = 4.0;
        world.step(DT);

        let field = &mut world.heightfields[0];
        assert_eq!(field.heights(), &[0.28, 0.56, 0.28, 0.0, 0.0]);
        assert!(world.flakes[0].pos[1] < 0.0);
        assert!(!land(
            std::slice::from_mut(field),
            [13.0, 31.0],
            [13.0, 32.0],
            flake_mass(4.0)
        ));
        assert!(land(
            std::slice::from_mut(field),
            [11.5, 28.0],
            [13.5, 29.99],
            flake_mass(4.0)
        ));
    }

    #[test]
    fn overlapping_top_edges_choose_the_first_contact_then_z_index() {
        let mut world = world((100, 100), 0);
        world.set_surfaces(&[
            surface(1, 10.0, 25.0, 10),
            surface(2, 10.0, 20.0, 0),
            surface(3, 10.0, 20.0, 1),
        ]);
        assert!(land(
            &mut world.heightfields,
            [13.0, 19.0],
            [13.0, 27.0],
            flake_mass(4.0)
        ));
        for field in world.heightfields() {
            assert_eq!(field.total_mass() > 0, field.surface().id == 3);
        }
    }

    #[test]
    fn gentle_motion_keeps_the_pile_and_hiding_does_not_drop_it() {
        let mut world = world((100, 100), 0);
        world.set_surfaces(&[surface(1, 10.0, 30.0, 0)]);
        assert!(land(
            &mut world.heightfields,
            [18.5, 29.0],
            [18.5, 30.0],
            flake_mass(4.0)
        ));
        let original = world.heightfields()[0].heights().to_vec();
        assert_eq!(original[3..], [0.28, 1.12]);
        world.set_surfaces(&[surface(1, 50.0, 40.0, 0)]);
        assert_eq!(world.heightfields()[0].heights(), &original);
        assert!(world.clumps().is_empty());
        assert!(!land(
            &mut world.heightfields,
            [18.5, 29.0],
            [18.5, 40.0],
            flake_mass(4.0)
        ));
        assert!(land(
            &mut world.heightfields,
            [58.5, 29.0],
            [58.5, 40.0],
            flake_mass(4.0)
        ));
        let saved = world.take_surfaces(|id| id == 1).pop().unwrap();
        let mass = saved.total_mass();
        world.set_surfaces(&[]);
        assert!(world.heightfields().is_empty());
        assert!(world.clumps().is_empty());
        let moved = surface(1, 20.0, 60.0, 0);
        world.restore_surface(saved, moved);
        world.set_surfaces(&[moved, surface(2, 20.0, 70.0, 0)]);
        assert_eq!(world.heightfields()[0].total_mass(), mass);
        assert_eq!(world.heightfields()[0].surface().rect.y, 60.0);
        assert_eq!(world.heightfields()[1].total_mass(), 0);
    }

    #[test]
    fn a_quick_move_sheds_from_the_old_ledge_and_closing_drops_the_rest() {
        let mut world = world((400, 320), 0);
        let mut shelf = surface(1, 30.0, 55.0, 0);
        shelf.rect.width = 100.0;
        world.set_surfaces(&[shelf]);
        for column in 2..48 {
            world.heightfields[0].deposit(column, mass(8.0));
        }
        let total = world.heightfields[0].total_mass();

        shelf.rect.x = 145.0;
        world.set_surfaces(&[shelf]);
        let remaining = world.heightfields[0].total_mass();
        assert!(remaining > 0 && remaining < total);
        assert!(world.clumps().iter().all(|grain| grain.pos[0] < 130.0));
        let shed = world.clumps().len();
        assert!(shed > 0);

        let closed = world.take_surfaces(|id| id == 1).pop().unwrap();
        world.close_pile(closed);
        assert!(world.heightfields().is_empty());
        assert_eq!(world.clumps().len(), shed);
        assert!(
            world
                .pending_clumps
                .iter()
                .all(|(_, grain)| grain.pos[0] >= 145.0)
        );
        assert_eq!(
            world
                .pending_clumps
                .iter()
                .map(|(_, grain)| grain.mass)
                .sum::<Mass>(),
            remaining
        );
        let pending = world.pending_clumps.len();
        for _ in 0..18 {
            world.step(DT);
        }
        assert!((1..pending).contains(&world.pending_clumps.len()));
        for _ in 0..19 {
            world.step(DT);
        }
        assert!(world.pending_clumps.is_empty());
        for _ in 0..600 {
            world.step(DT);
        }
        assert!(world.clumps().is_empty());
        assert_eq!(world.ground().total_mass(), total);
    }

    #[test]
    fn closing_snow_lands_on_lower_windows() {
        let mut world = world((300, 300), 0);
        let mut upper = surface(1, 90.0, 30.0, 0);
        upper.rect.width = 60.0;
        let mut lower = surface(2, 10.0, 100.0, 0);
        lower.rect.width = 220.0;
        world.set_surfaces(&[upper, lower]);
        for column in 2..28 {
            world.heightfields[0].deposit(column, mass(4.0));
        }
        let closed = world.take_surfaces(|id| id == 1).pop().unwrap();
        let input = closed.total_mass();
        world.close_pile(closed);
        for _ in 0..360 {
            world.step(DT);
        }
        assert_eq!(world.heightfields()[0].total_mass(), input);
        assert_eq!(world.ground().total_mass(), 0);
    }

    #[test]
    fn edge_spill_carries_mass_to_a_lower_window() {
        let mut world = World::new(
            Config {
                size: (300, 300),
                flake_count: 0,
                pile: PileConfig {
                    max_depth: 40.0,
                    ..PileConfig::default()
                },
                ..Config::default()
            },
            17,
        );
        let mut upper = surface(1, 90.0, 20.0, 0);
        upper.rect.width = 4.0;
        let mut lower = surface(2, 10.0, 100.0, 0);
        lower.rect.width = 220.0;
        world.set_surfaces(&[upper, lower]);
        let input = mass(158.0);
        world.heightfields[0].deposit(0, input / 2);
        world.heightfields[0].deposit(1, input / 2);

        for _ in 0..180 {
            world.step(DT);
            if !world.clumps().is_empty() {
                break;
            }
        }
        assert!(!world.clumps().is_empty());

        for _ in 0..160 {
            world.step(DT);
        }
        let on_windows = world
            .heightfields()
            .iter()
            .map(|field| field.total_mass())
            .sum::<Mass>();
        let in_flight = world.clumps().iter().map(|clump| clump.mass).sum::<Mass>();
        assert!(world.heightfields()[1].total_mass() > 0);
        assert_eq!(on_windows + in_flight, input);
    }

    #[test]
    fn ordinary_snow_collects_at_the_bottom_without_windows() {
        let mut world = world((160, 90), 1);
        let flake = &mut world.flakes[0];
        flake.pos = [60.0, 90.0 - flake.size * 0.5];
        let expected = flake_mass(flake.size);
        world.step(DT);
        assert_eq!(world.ground().total_mass(), expected);
        assert!(world.flakes[0].pos[1] < 0.0);
        world.resize((200, 110));
        assert_eq!(world.ground().total_mass(), expected);
        assert_eq!(world.ground().surface().rect.y, 110.0);
    }

    #[test]
    fn a_reserved_bottom_edge_raises_the_same_ground_pile() {
        let mut world = world((160, 100), 1);
        world.set_ground_inset(25.0);
        let flake = &mut world.flakes[0];
        flake.pos = [60.0, 75.0 - flake.size * 0.5];
        let expected = flake_mass(flake.size);
        world.step(DT);
        assert_eq!(world.ground().surface().rect.y, 75.0);
        assert_eq!(world.ground().total_mass(), expected);
        world.set_ground_inset(0.0);
        assert_eq!(world.ground().surface().rect.y, 100.0);
        assert_eq!(world.ground().total_mass(), expected);
    }

    #[test]
    fn a_high_clump_reaches_the_floor_and_squashes_into_a_wide_deposit() {
        let mut world = world((160, 480), 0);
        let input = mass(24.0);
        let clump = Clump::detach([75.0, 20.0], 19.6, 0.0, input);
        let initial_aspect = clump.aspect;
        world.clumps.push(clump);

        for _ in 0..220 {
            world.step(DT);
        }
        assert_eq!(world.ground().total_mass(), 0);
        assert!(world.clumps[0].aspect < initial_aspect);

        for _ in 0..200 {
            world.step(DT);
            if world.clumps[0].settling() {
                break;
            }
        }
        assert!(world.clumps[0].settling());
        assert_eq!(world.ground().total_mass(), input);
        for _ in 0..10 {
            world.step(DT);
        }
        assert!(world.clumps[0].aspect < 0.36);
        assert!(
            world
                .ground()
                .heights()
                .iter()
                .filter(|&&height| height > 0.0)
                .count()
                > 10
        );
        for _ in 0..30 {
            world.step(DT);
        }
        assert!(world.clumps().is_empty());
        assert_eq!(world.ground().total_mass(), input);
    }

    #[test]
    fn similar_flakes_include_quiet_gliders_and_different_settling_speeds() {
        let world = world((1280, 720), 96);
        let near = world
            .flakes
            .iter()
            .zip(&world.motion)
            .filter(|(flake, _)| flake.depth == 1.0);
        let (mut slowest, mut fastest) = (1.0_f32, 0.0_f32);
        let (mut least_glide, mut most_glide) = (18.0_f32, 0.0_f32);
        for (flake, motion) in near {
            let ratio = motion.settling_speed / flake.terminal_velocity();
            slowest = slowest.min(ratio);
            fastest = fastest.max(ratio);
            least_glide = least_glide.min(motion.glide_strength);
            most_glide = most_glide.max(motion.glide_strength);
        }
        assert!(fastest - slowest > 0.18);
        assert!(least_glide < 1.0 && most_glide > 12.0);
    }

    #[test]
    fn nearby_flakes_sample_a_smooth_shared_gust() {
        let [x, y] = airflow([240.0, 170.0], WIND, 1.0, 17);
        let [neighbor_x, neighbor_y] = airflow([244.0, 174.0], WIND, 1.0, 17);
        let [next_x, next_y] = airflow([240.0, 170.0], WIND, 1.0 + DT, 17);
        assert!((neighbor_x - x).abs() < 3.0 && (neighbor_y - y).abs() < 1.0);
        assert!((next_x - x).abs() < 0.1 && (next_y - y).abs() < 0.1);
    }

    #[test]
    fn melting_decays_pile_height_according_to_rate() {
        let mut slow = world((100, 100), 0);
        slow.set_melt_rate(0.2);
        slow.ground.deposit(20, mass(40.0));
        let mut fast = world((100, 100), 0);
        fast.set_melt_rate(1.0);
        fast.ground.deposit(20, mass(40.0));
        let initial = slow.ground().total_mass();
        for _ in 0..240 {
            slow.step(DT);
            fast.step(DT);
        }
        assert!(slow.ground().total_mass() < initial);
        assert!(fast.ground().total_mass() < slow.ground().total_mass());
    }

    #[test]
    fn gust_blows_pile_mass_downwind_and_lifts_flurries() {
        let mut world = world((200, 200), 0);
        world.set_surfaces(&[Surface {
            id: 1,
            rect: Rect {
                x: 20.0,
                y: 80.0,
                width: 120.0,
                height: 40.0,
            },
            z_index: 0,
        }]);
        for col in 10..40 {
            world.heightfields[0].deposit(col, mass(16.0));
        }
        let before = world.heightfields[0].total_mass();
        let mut grains = Vec::new();
        for step in 0..60 {
            world.heightfields[0].blow(70.0, step as f32 * DT, DT, &mut grains);
        }
        assert!(!grains.is_empty());
        assert_eq!(
            world.heightfields[0].total_mass() + grains.iter().map(|g| g.mass).sum::<Mass>(),
            before
        );
    }

    #[test]
    fn clear_piles_discards_all_accumulated_snow() {
        let mut world = world((200, 200), 0);
        world.set_surfaces(&[surface(1, 20.0, 50.0, 0)]);
        world.heightfields[0].deposit(2, mass(10.0));
        world.ground.deposit(10, mass(10.0));
        world
            .snowballs_mut()
            .hold([100.0, 100.0], (9.0, mass(40.0)));
        world.clear_piles();
        assert_eq!(world.heightfields()[0].total_mass(), 0);
        assert_eq!(world.ground().total_mass(), 0);
        assert!(world.clumps().is_empty());
        assert!(world.pending_clumps.is_empty());
        assert!(!world.snowballs().is_holding());
        for _ in 0..240 {
            world.step(DT);
        }
        assert_eq!(world.heightfields()[0].total_mass(), 0);
        assert_eq!(world.ground().total_mass(), 0);
    }

    #[test]
    fn gravity_approaches_but_never_exceeds_terminal_velocity() {
        let mut world = world((1600, 1200), 3);
        for (flake, motion) in world.flakes.iter_mut().zip(&mut world.motion) {
            flake.pos = [800.0, 0.0];
            motion.velocity = [0.0, 0.0];
        }
        for _ in 0..480 {
            world.step(DT);
            for (flake, motion) in world.flakes.iter().zip(&world.motion) {
                assert!((0.0..=flake.terminal_velocity()).contains(&motion.velocity[1]));
            }
        }
        for motion in &world.motion {
            assert!(motion.velocity[1] > motion.settling_speed * 0.8);
        }
    }
}
