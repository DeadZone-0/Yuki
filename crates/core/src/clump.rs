use crate::{
    noise,
    surface::{Mass, area},
};

const SETTLE_TIME: f32 = 0.22;
const CLUMP_ASPECT: f32 = 0.82;
pub(crate) const CLUMP_GRAVITY: f32 = 346.5;

struct Impact {
    point: [f32; 2],
    aspect: f32,
    elapsed: f32,
}

pub struct Clump {
    pub pos: [f32; 2],
    pub previous_pos: [f32; 2],
    pub size: f32,
    pub aspect: f32,
    pub(crate) mass: Mass,
    velocity: [f32; 2],
    flight_time: f32,
    impact: Option<Impact>,
}

impl Clump {
    pub(crate) fn burst(
        pos: [f32; 2],
        velocity: [f32; 2],
        mass: Mass,
    ) -> impl Iterator<Item = Self> {
        let count = mass.min(20);
        let spray = (velocity[0].hypot(velocity[1]) * 0.14).clamp(36.0, 150.0);
        (0..count).map(move |i| {
            let angle = i as f32 * 2.399_963_1;
            let (sin, cos) = angle.sin_cos();
            let speed = spray * (0.45 + 0.12 * (i % 6) as f32);
            let portion = mass / count + Mass::from(i < mass % count);
            let mut grain = Self::detach(
                [pos[0] + 3.0 * cos, pos[1] - 4.0 - 3.0 * sin.abs()],
                1.8 + 0.35 * (i % 6) as f32,
                velocity[0] * 0.22 + speed * cos,
                portion,
            );
            grain.velocity[1] = -12.0 - speed * sin.abs();
            grain
        })
    }

    pub(crate) fn shed_layer(
        corner: [f32; 2],
        settled_top: f32,
        direction: f32,
        window_speed: f32,
        mass: Mass,
    ) -> impl Iterator<Item = Self> {
        let count = mass.min((area(mass) / 0.85).ceil().clamp(1.0, 16.0) as Mass);
        let total_weight = u128::from(count * (count + 1) / 2);
        let cumulative =
            move |n: u64| (u128::from(mass) * u128::from(n * (n + 1) / 2) / total_weight) as Mass;
        let seed = corner[0].to_bits() ^ corner[1].to_bits().rotate_left(13) ^ mass as u32;
        (0..count).map(move |i| {
            // Interleave fine and coarse grains through the released layer.
            let rank = if i % 2 == 0 { i / 2 } else { count - 1 - i / 2 };
            let grain_mass = cumulative(rank + 1) - cumulative(rank);
            let size = (area(grain_mass) as f32 * 5.5).sqrt().clamp(1.1, 4.2);
            let fraction = (i as f32 + 0.5) / count as f32;
            let y = corner[1] + (settled_top - corner[1]) * fraction;
            let spacing = 0.8 + 0.60 * noise::drift(i as f32 * 2.31, seed);
            Self::detach(
                [
                    corner[0] + direction * (size * 0.5 + spacing),
                    y - size * 0.35,
                ],
                size,
                window_speed,
                grain_mass,
            )
        })
    }

    pub(crate) fn detach(pos: [f32; 2], size: f32, window_speed: f32, mass: Mass) -> Self {
        Self::lift(pos, size, [window_speed, 0.0], mass)
    }

    pub(crate) fn lift(pos: [f32; 2], size: f32, velocity: [f32; 2], mass: Mass) -> Self {
        Self {
            pos,
            previous_pos: pos,
            size,
            aspect: CLUMP_ASPECT,
            mass,
            velocity,
            flight_time: 0.0,
            impact: None,
        }
    }

    pub fn opacity(&self) -> f32 {
        let compact = (self.size / 4.2).clamp(0.0, 1.0);
        let spread = (self.flight_time / (0.55 + compact * 0.65)).min(1.0);
        let airborne = (0.72 + 0.20 * compact) * (1.0 - 0.24 * spread * spread);
        self.impact.as_ref().map_or(airborne, |impact| {
            let t = (impact.elapsed / SETTLE_TIME).clamp(0.0, 1.0);
            airborne * (1.0 - t * t)
        })
    }

    pub fn render_width(&self) -> f32 {
        self.size * (CLUMP_ASPECT / self.aspect).sqrt()
    }

    pub(crate) fn vertical_radius(&self) -> f32 {
        self.render_width() * 0.46 * self.aspect
    }

    pub(crate) fn settling(&self) -> bool {
        self.impact.is_some()
    }

    pub(crate) fn impact(&mut self, point: [f32; 2]) -> usize {
        self.pos = [point[0], point[1] - self.vertical_radius()];
        self.impact = Some(Impact {
            point,
            aspect: self.aspect,
            elapsed: 0.0,
        });
        (self.size * 0.25 + self.velocity[1] * 0.025).clamp(2.0, 12.0) as usize
    }

    pub(crate) fn step(&mut self, dt: f32, [wind_x, wind_y]: [f32; 2]) -> bool {
        self.previous_pos = self.pos;
        if let Some(impact) = &mut self.impact {
            impact.elapsed += dt;
            let point = impact.point;
            let alive = impact.elapsed < SETTLE_TIME;
            let compression = 1.0 - (1.0 - (impact.elapsed / 0.08).min(1.0)).powi(2);
            self.aspect = impact.aspect + (0.30 - impact.aspect) * compression;
            self.pos = [point[0], point[1] - self.vertical_radius()];
            return alive;
        }

        self.flight_time += dt;
        let suspended = (1.0 - 0.12 * self.size).clamp(0.2, 0.9);
        let exposure = (self.flight_time / 0.24).min(1.0);
        let air_x = wind_x * suspended * exposure;
        self.velocity[0] += (air_x - self.velocity[0]) * ((0.8 + 2.2 * suspended) * dt).min(1.0);
        let terminal = (48.0 + 23.0 * self.size).min(210.0);
        let drag = CLUMP_GRAVITY / terminal;
        let fall = terminal + wind_y * suspended * exposure;
        self.velocity[1] += (fall - self.velocity[1]) * (drag * dt).min(1.0);
        self.pos[0] += self.velocity[0] * dt;
        self.pos[1] += self.velocity[1] * dt;
        let airflow = (self.velocity[1] / terminal).clamp(0.0, 1.0);
        let projected = CLUMP_ASPECT - 0.16 * airflow;
        self.aspect += (projected - self.aspect) * (9.0 * dt).min(1.0);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{STEPS_PER_SECOND, surface::mass};

    #[test]
    fn a_grain_falls_from_the_corner_without_a_sideways_kick() {
        let dt = 1.0 / STEPS_PER_SECOND as f32;
        for direction in [-1.0, 1.0] {
            let edge = [120.0, 150.0];
            let mut clump = Clump::shed_layer(edge, 151.0, direction, 0.0, mass(4.0))
                .next()
                .unwrap();
            let start = clump.pos;
            assert_eq!(clump.previous_pos, start);
            assert!((start[0] - edge[0]) * direction > 0.0);
            assert!(clump.size <= 4.2);

            for _ in 0..48 {
                assert!(clump.step(dt, [0.0; 2]));
                assert_eq!(clump.pos[0], start[0]);
                assert!(clump.pos[1] > clump.previous_pos[1]);
            }
            assert!(clump.pos[1] > edge[1] + 15.0);
        }
    }

    #[test]
    fn finer_powder_drifts_further_and_dilutes_without_losing_mass() {
        let dt = 1.0 / STEPS_PER_SECOND as f32;
        let grain = |size| Clump::detach([0.0; 2], size, 0.0, mass(2.0));
        let (mut fine, mut coarse) = (grain(1.3), grain(4.0));
        let start_opacity = fine.opacity();
        for _ in 0..120 {
            assert!(fine.step(dt, [14.0, 0.0]));
            assert!(coarse.step(dt, [14.0, 0.0]));
        }
        assert!(fine.pos[0] > coarse.pos[0] + 2.0);
        assert!(fine.pos[1] + 15.0 < coarse.pos[1]);
        assert!(fine.opacity() < start_opacity * 0.8);
        assert!(fine.opacity() > 0.55);
        assert_eq!(fine.mass + coarse.mass, mass(4.0));
    }
}
