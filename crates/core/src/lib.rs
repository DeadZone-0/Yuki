//! Platform independent snow simulation.

mod noise;
mod surface;

pub use surface::{COLUMN_WIDTH, Heightfield, Rect, Surface};

use std::f32::consts::TAU;

use rand::{Rng, SeedableRng};
use rand_pcg::Pcg32;

/// The number of fixed simulation steps per second.
pub const STEPS_PER_SECOND: u32 = 120;

const MARGIN: f32 = 24.0;
const GRAVITY: f32 = 90.0;
const WIND: f32 = 14.0;
const LAYERS: [(f32, f32, f32); 3] = [(2.5, 0.30, 0.0), (4.0, 0.55, 0.5), (6.5, 0.75, 1.0)];

pub struct Config {
    /// Width and height in logical pixels.
    pub size: (u32, u32),
    pub flake_count: u32,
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
    pub fn terminal_velocity(&self) -> f32 {
        12.0 + 7.0 * self.size + 24.0 * self.depth
    }
}

struct Motion {
    previous_pos: [f32; 2],
    velocity: [f32; 2],
    swirl: [f32; 2],
}

pub struct World {
    size: (u32, u32),
    rng: Pcg32,
    noise_seed: u32,
    time: f64,
    flakes: Vec<Flake>,
    motion: Vec<Motion>,
    heightfields: Vec<Heightfield>,
}

impl World {
    pub fn new(config: Config, seed: u64) -> Self {
        let size = (config.size.0.max(1), config.size.1.max(1));
        let (width, height) = (size.0 as f32, size.1 as f32);
        let mut rng = Pcg32::seed_from_u64(seed);
        let noise_seed = rng.random();
        let count = config.flake_count as usize;
        let mut flakes = Vec::with_capacity(count);
        let mut motion = Vec::with_capacity(count);

        for &(size, opacity, depth) in LAYERS.iter().cycle().take(count) {
            let flake = Flake {
                pos: [rng.random::<f32>() * width, rng.random::<f32>() * height],
                size: size * rng.random_range(0.8..1.2),
                opacity,
                depth,
            };
            let (sin, cos) = rng.random_range(0.0..TAU).sin_cos();
            motion.push(Motion {
                previous_pos: flake.pos,
                velocity: [WIND, flake.terminal_velocity() * rng.random_range(0.6..1.0)],
                swirl: [cos, sin],
            });
            flakes.push(flake);
        }

        Self {
            size,
            rng,
            noise_seed,
            time: 0.0,
            flakes,
            motion,
            heightfields: Vec::new(),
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

    /// Synchronizes top edges by ID, preserving snow in window-local columns.
    pub fn set_surfaces(&mut self, surfaces: &[Surface]) {
        let valid = |surface: &&Surface| {
            let rect = surface.rect;
            rect.x.is_finite() && rect.y.is_finite() && rect.width.is_finite() && rect.width > 0.0
        };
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
                field.update(surface);
            } else {
                self.heightfields.push(Heightfield::new(surface));
            }
        }
    }

    pub fn resize(&mut self, size: (u32, u32)) {
        let size = (size.0.max(1), size.1.max(1));
        if size == self.size {
            return;
        }

        let (width, height) = (size.0 as f32, size.1 as f32);
        let (scale_x, scale_y) = (width / self.size.0 as f32, height / self.size.1 as f32);
        for (flake, motion) in self.flakes.iter_mut().zip(&mut self.motion) {
            for pos in [&mut flake.pos, &mut motion.previous_pos] {
                pos[0] = (pos[0] * scale_x).clamp(-MARGIN, width + MARGIN);
                pos[1] = (pos[1] * scale_y).clamp(-MARGIN, height + MARGIN);
            }
        }
        self.size = size;
    }

    /// Advances by a timestep in seconds.
    pub fn step(&mut self, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }

        self.time += f64::from(dt);
        let gust =
            WIND + 10.0 * (self.time * 0.31).sin() as f32 + 5.0 * (self.time * 0.67).sin() as f32;
        let (sin, cos) = (self.time * 1.8).sin_cos();
        let (sin, cos) = (sin as f32, cos as f32);
        let drift = (self.time * 0.12) as f32;
        let (width, height) = (self.size.0 as f32, self.size.1 as f32);

        for (flake, motion) in self.flakes.iter_mut().zip(&mut self.motion) {
            motion.previous_pos = flake.pos;
            let [x, y] = flake.pos;
            let [curl_x, curl_y] = noise::curl(x * 0.014 - drift, y * 0.014, self.noise_seed);
            let [phase_x, phase_y] = motion.swirl;
            let swirl_x = phase_x * cos - phase_y * sin;
            let swirl_y = phase_x * sin + phase_y * cos;

            let terminal = flake.terminal_velocity();
            let response = (GRAVITY / terminal * dt).min(1.0);
            let wind = gust + 22.0 * curl_x + 5.0 * swirl_x;
            let fall = terminal + 8.0 * curl_y + 3.0 * swirl_y;

            // Linear drag makes velocity approach the local air flow.
            motion.velocity[0] += (wind - motion.velocity[0]) * response;
            motion.velocity[1] =
                (motion.velocity[1] + (fall - motion.velocity[1]) * response).clamp(0.0, terminal);
            flake.pos = [x + motion.velocity[0] * dt, y + motion.velocity[1] * dt];

            let radius = flake.size * 0.5;
            let landed = land(
                &mut self.heightfields,
                [x, y + radius],
                [flake.pos[0], flake.pos[1] + radius],
                flake.size,
            );
            if landed
                || flake.pos[0] < -radius
                || flake.pos[0] > width + radius
                || flake.pos[1] > height + radius
            {
                flake.pos = [
                    self.rng.random::<f32>() * width,
                    self.rng.random_range(-MARGIN..-radius),
                ];
                motion.previous_pos = flake.pos;
                motion.velocity = [gust, terminal * 0.5];
            }
        }
    }
}

fn land(fields: &mut [Heightfield], start: [f32; 2], end: [f32; 2], size: f32) -> bool {
    if end[1] <= start[1] {
        return false;
    }

    let mut best = None;
    for (index, field) in fields.iter().enumerate() {
        if let Some((t, column)) = field.landing(start, end) {
            let priority = (field.surface.z_index, field.surface.id);
            if best.is_none_or(|(best_t, best_priority, _, _)| {
                t < best_t || (t == best_t && priority > best_priority)
            }) {
                best = Some((t, priority, index, column));
            }
        }
    }
    if let Some((_, _, index, column)) = best {
        fields[index].deposit(column, size * size * 0.4);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / STEPS_PER_SECOND as f32;

    fn world(size: (u32, u32), flake_count: u32) -> World {
        World::new(Config { size, flake_count }, 17)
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
            assert_eq!(a.swirl.map(f32::to_bits), b.swirl.map(f32::to_bits));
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
        assert_eq!(field.heights(), &[0.8, 1.6, 0.8, 0.0, 0.0]);
        assert!(world.flakes[0].pos[1] < 0.0);
        assert!(!land(
            std::slice::from_mut(field),
            [13.0, 31.0],
            [13.0, 32.0],
            4.0
        ));
        assert!(land(
            std::slice::from_mut(field),
            [11.5, 28.0],
            [13.5, 29.0],
            4.0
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
            4.0
        ));
        assert!(
            world.heightfields()[0]
                .heights()
                .iter()
                .all(|&height| height == 0.0)
        );
        assert!(
            world.heightfields()[1]
                .heights()
                .iter()
                .all(|&height| height == 0.0)
        );
        assert!(world.heightfields()[2].heights()[1] > 0.0);
    }

    #[test]
    fn piles_follow_their_window_and_clear_when_it_closes() {
        let mut world = world((100, 100), 0);
        world.set_surfaces(&[surface(1, 10.0, 30.0, 0)]);
        assert!(land(
            &mut world.heightfields,
            [18.5, 29.0],
            [18.5, 30.0],
            4.0
        ));
        let original = world.heightfields()[0].heights().to_vec();
        assert_eq!(original[3..], [0.8, 4.8]);
        world.set_surfaces(&[surface(1, 50.0, 40.0, 0)]);
        assert_eq!(world.heightfields()[0].heights(), &original);
        assert!(!land(
            &mut world.heightfields,
            [18.5, 29.0],
            [18.5, 40.0],
            4.0
        ));
        assert!(land(
            &mut world.heightfields,
            [58.5, 29.0],
            [58.5, 40.0],
            4.0
        ));
        world.set_surfaces(&[]);
        assert!(world.heightfields().is_empty());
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
        for (flake, motion) in world.flakes.iter().zip(&world.motion) {
            assert!(motion.velocity[1] > flake.terminal_velocity() * 0.8);
        }
    }
}
