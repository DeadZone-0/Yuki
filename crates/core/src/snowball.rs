use crate::{
    Clump, Heightfield, first_landing,
    surface::{Mass, area, mass},
};

const GRAVITY: f32 = 740.0;

#[derive(Clone, Copy)]
pub enum BallPart {
    Plain,
    Buttons,
    Face,
}

#[derive(Clone, Copy)]
pub struct BallImpact {
    pub speed: f32,
    pub x: f32,
    pub broke: bool,
}

struct Ball {
    pos: [f32; 2],
    previous: [f32; 2],
    velocity: [f32; 2],
    radius: f32,
    mass: Mass,
    landed: bool,
}

struct Stack {
    x: f32,
    parts: Vec<(f32, Mass)>,
}

impl Stack {
    fn centers(&self, mut y: f32) -> impl Iterator<Item = ([f32; 2], f32, Mass)> + '_ {
        self.parts.iter().map(move |&(radius, mass)| {
            let center = [self.x, y - radius];
            y -= 2.0 * radius - 1.0;
            (center, radius, mass)
        })
    }
}

#[derive(Default)]
pub struct Snowballs {
    held: Option<Ball>,
    flying: Vec<Ball>,
    stacks: Vec<Stack>,
    impact: Option<BallImpact>,
}

impl Snowballs {
    pub fn take_impact(&mut self) -> Option<BallImpact> {
        self.impact.take()
    }

    pub fn is_holding(&self) -> bool {
        self.held.is_some()
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn carry(&mut self, [x, y]: [f32; 2]) {
        if let Some(ball) = &mut self.held {
            ball.pos = [x, (y - ball.radius).max(ball.radius)];
            ball.previous = ball.pos;
        }
    }

    pub(crate) fn hold(&mut self, pos: [f32; 2], (radius, mass): (f32, Mass)) {
        self.held = Some(Ball {
            pos,
            previous: pos,
            velocity: [0.0; 2],
            radius,
            mass,
            landed: false,
        });
    }

    pub(crate) fn release(
        &mut self,
        velocity: [f32; 2],
        ground: &Heightfield,
        ledges: &[Heightfield],
    ) {
        let Some(mut ball) = self.held.take() else {
            return;
        };
        let [x, y] = ball.pos;
        let width = ground.surface().rect.width;
        let edge = ball.radius.min(width * 0.5);
        ball.pos[0] = x.clamp(edge, width - edge);
        let x = ball.pos[0];
        let bottom = y + ball.radius;
        // A ball held at the cursor can overlap a pile. Launch from above its surface.
        let clearance = ledges
            .iter()
            .filter_map(|field| {
                let top = field.snow_y(x)?;
                (y < field.surface().rect.y && bottom > top).then_some(top)
            })
            .fold(ground_y(ground, x), f32::min);
        ball.pos[1] = y.min(clearance - ball.radius - 0.02);
        ball.previous = ball.pos;
        let speed = velocity[0].hypot(velocity[1]);
        ball.velocity = velocity.map(|component| component * (1250.0 / speed.max(1250.0)));
        self.flying.push(ball);
    }

    pub(crate) fn step(
        &mut self,
        dt: f32,
        ground: &mut Heightfield,
        ledges: &mut [Heightfield],
        grains: &mut Vec<Clump>,
    ) {
        let stacks = &mut self.stacks;
        let impact = &mut self.impact;
        self.flying.retain_mut(|ball| {
            ball.previous = ball.pos;
            ball.pos[0] += ball.velocity[0] * dt;
            ball.pos[1] += (ball.velocity[1] + GRAVITY * dt * 0.5) * dt;
            ball.velocity[1] += GRAVITY * dt;
            step_ball(ball, stacks, ground, ledges, grains, impact, dt)
        });
    }

    pub fn draw(
        &self,
        ground: &Heightfield,
        t: f32,
        mut ball_sprite: impl FnMut([f32; 2], f32, BallPart),
    ) {
        for stack in &self.stacks {
            for (index, (pos, radius, _)) in stack.centers(ground_y(ground, stack.x)).enumerate() {
                let part = match (stack.parts.len(), index) {
                    (3, 2) => BallPart::Face,
                    (3, 1) => BallPart::Buttons,
                    _ => BallPart::Plain,
                };
                ball_sprite(pos, radius, part);
            }
        }
        for ball in self.flying.iter().chain(&self.held) {
            let [x, y] = ball.previous;
            ball_sprite(
                [x + (ball.pos[0] - x) * t, y + (ball.pos[1] - y) * t],
                ball.radius,
                BallPart::Plain,
            );
        }
    }
}

fn step_ball(
    ball: &mut Ball,
    stacks: &mut Vec<Stack>,
    ground: &mut Heightfield,
    ledges: &mut [Heightfield],
    grains: &mut Vec<Clump>,
    impact: &mut Option<BallImpact>,
    dt: f32,
) -> bool {
    let width = ground.surface().rect.width;
    let left = ball.radius.min(width * 0.5);
    let right = width - left;
    let vx = ball.velocity[0];
    if (ball.pos[0] <= left && vx < 0.0) || (ball.pos[0] >= right && vx > 0.0) {
        let inward = -vx.signum();
        ball.pos[0] = if inward > 0.0 { left } else { right };
        let speed = vx.abs();
        let broke = breaks(ball.mass, speed);
        record_impact(ball, impact, speed, broke);
        if broke {
            let debris = [inward * speed * 0.55, ball.velocity[1]];
            grains.extend(Clump::burst(ball.pos, debris, ball.mass));
            return false;
        }
        ball.velocity[0] *= -0.35;
    }

    let [x, y] = ball.pos;
    for index in 0..stacks.len() {
        let stack = &mut stacks[index];
        let base = ground_y(ground, stack.x);
        let contact = stack.centers(base).find_map(|([cx, cy], radius, _)| {
            let normal = [x - cx, y - cy];
            let distance = normal[0].hypot(normal[1]);
            (distance < ball.radius + radius && distance > 0.001).then(|| {
                (
                    [normal[0] / distance, normal[1] / distance],
                    [cx, cy],
                    radius,
                )
            })
        });
        let Some((normal, center, radius)) = contact else {
            continue;
        };
        let speed = -dot(ball.velocity, normal);
        let broke = breaks(ball.mass, speed);
        record_impact(ball, impact, speed, broke);
        if broke {
            let stack = stacks.remove(index);
            for (pos, _, mass) in stack.centers(base) {
                grains.extend(Clump::burst(pos, ball.velocity, mass));
            }
            grains.extend(Clump::burst(ball.pos, ball.velocity, ball.mass));
            return false;
        }
        if normal[1] < -0.8 && speed < 165.0 && stack.parts.len() < 3 {
            stack
                .parts
                .push((ball.radius.min(radius * 0.82), ball.mass));
            return false;
        }
        ball.pos = [
            center[0] + normal[0] * (ball.radius + radius + 0.05),
            center[1] + normal[1] * (ball.radius + radius + 0.05),
        ];
        bounce(ball, normal, speed);
        break;
    }

    let ground_id = ground.surface().id;
    let ground_top = ground_y(ground, ball.previous[0]);
    let start = [
        ball.previous[0],
        (ball.previous[1] + ball.radius).min(ground_top - 0.01),
    ];
    let end = [ball.pos[0], ball.pos[1] + ball.radius];
    if let Some((t, column, field)) = first_landing(
        ledges.iter_mut().chain(std::iter::once(&mut *ground)),
        start,
        end,
    ) {
        let x = start[0] + (end[0] - start[0]) * t;
        let y = start[1] + (end[1] - start[1]) * t;
        let speed = ball.velocity[1];
        let broke = breaks(ball.mass, speed);
        record_impact(ball, impact, speed, broke);
        if broke {
            let disturbed = field.remove_snow(
                x,
                mass(f64::from((speed - 200.0).clamp(0.0, 280.0) * 0.1)),
                0,
            );
            grains.extend(Clump::burst([x, y], ball.velocity, ball.mass + disturbed));
            return false;
        }
        ball.pos[1] = y - ball.radius - 0.01;
        if speed < 55.0
            && let Some(top) = field.snow_y(ball.pos[0])
        {
            // A rolling ball loses speed to friction over time, even at a higher tick rate.
            ball.pos[1] = top - ball.radius - 0.01;
            ball.velocity[0] *= (-2.6 * dt).exp();
            ball.velocity[1] = 0.0;
        } else {
            bounce(ball, [0.0, -1.0], speed);
        }
        if ball.velocity[0].abs() < 22.0 && ball.velocity[1].abs() < 24.0 {
            if field.surface().id != ground_id {
                field.spread_impact(column, ball.mass, 4);
            } else {
                if stacks.len() >= 32 {
                    stacks.remove(0);
                }
                stacks.push(Stack {
                    x,
                    parts: vec![(ball.radius, ball.mass)],
                });
            }
            return false;
        }
    }

    true
}

fn record_impact(ball: &mut Ball, impact: &mut Option<BallImpact>, speed: f32, broke: bool) {
    if !broke && (ball.landed || speed < 38.0) {
        return;
    }
    ball.landed = true;
    if impact
        .is_none_or(|last| (broke && !last.broke) || (broke == last.broke && speed > last.speed))
    {
        *impact = Some(BallImpact {
            speed,
            x: ball.pos[0],
            broke,
        });
    }
}

fn dot(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}

fn breaks(mass: Mass, normal_speed: f32) -> bool {
    // A glancing hit mostly preserves motion. A heavier ball breaks at lower speed.
    normal_speed.max(0.0).powi(2) * (area(mass) as f32 / 45.0) > 315.0_f32.powi(2)
}

fn bounce(ball: &mut Ball, normal: [f32; 2], speed: f32) {
    if speed > 0.0 {
        for (velocity, normal) in ball.velocity.iter_mut().zip(normal) {
            let tangent = *velocity + speed * normal;
            *velocity = tangent * 0.82 + speed * normal * 0.24;
        }
    }
}

fn ground_y(ground: &Heightfield, x: f32) -> f32 {
    ground.snow_y(x).unwrap_or(ground.surface().rect.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gentle_release_stays_whole_and_three_balls_stack() {
        let mut ground = Heightfield::ground((400, 240), 23.0);
        let mut balls = Snowballs::default();
        let mut grains = Vec::new();
        for _ in 0..3 {
            balls.hold([200.0, 198.0], (9.0, mass(40.0)));
            balls.release([0.0; 2], &ground, &[]);
            for _ in 0..180 {
                balls.step(1.0 / 120.0, &mut ground, &mut [], &mut grains);
            }
        }
        assert!(grains.is_empty());
        assert!(!balls.take_impact().unwrap().broke);
        assert!(balls.flying.is_empty());
        assert_eq!(balls.stacks[0].parts.len(), 3);
    }

    #[test]
    fn flick_speed_and_impact_direction_decide_whether_a_ball_breaks() {
        let mut ground = Heightfield::ground((800, 240), 23.0);
        let mut balls = Snowballs::default();
        let mut grains = Vec::new();
        balls.hold([100.0, 228.0], (9.0, mass(40.0)));
        balls.release([500.0, 0.0], &ground, &[]);
        for _ in 0..40 {
            balls.step(1.0 / 120.0, &mut ground, &mut [], &mut grains);
        }
        assert!(grains.is_empty());
        assert!(balls.flying[0].pos[0] > 200.0);
        assert!(balls.flying[0].velocity[0] > 190.0);
        for _ in 0..160 {
            balls.step(1.0 / 120.0, &mut ground, &mut [], &mut grains);
        }
        assert!(balls.flying.is_empty());
        assert!(balls.stacks[0].x > 260.0);
        balls.hold([80.0, 180.0], (9.0, mass(40.0)));
        balls.release([0.0, 700.0], &ground, &[]);
        for _ in 0..40 {
            balls.step(1.0 / 120.0, &mut ground, &mut [], &mut grains);
        }
        assert!(balls.flying.is_empty());
        assert_eq!(
            grains.iter().map(|grain| grain.mass).sum::<Mass>(),
            mass(40.0)
        );
        assert!(balls.take_impact().unwrap().broke);
        assert!(breaks(mass(70.0), 300.0));
        assert!(!breaks(mass(20.0), 300.0));
    }

    #[test]
    fn a_soft_landing_plays_once_across_bounces() {
        let mut ground = Heightfield::ground((400, 240), 23.0);
        let mut balls = Snowballs::default();
        let mut grains = Vec::new();
        balls.hold([100.0, 187.0], (9.0, mass(40.0)));
        balls.release([0.0, 110.0], &ground, &[]);
        let mut contacts = 0;
        for _ in 0..120 {
            balls.step(1.0 / 120.0, &mut ground, &mut [], &mut grains);
            if let Some(impact) = balls.take_impact() {
                assert!(!impact.broke);
                contacts += 1;
            }
        }
        assert_eq!(contacts, 1);
        assert!(balls.flying.is_empty());
    }

    #[test]
    fn a_moving_release_inside_the_pile_still_throws() {
        let mut ground = Heightfield::ground((600, 240), 23.0);
        ground.spread_impact(50, mass(100.0), 5);
        let mut balls = Snowballs::default();
        let mut grains = Vec::new();
        balls.hold([100.0, 210.0], (9.0, mass(40.0)));
        balls.carry([100.0, 239.0]);
        balls.release([410.0, 0.0], &ground, &[]);
        assert!(balls.flying[0].pos[1] + 9.0 < ground_y(&ground, 100.0));
        for _ in 0..12 {
            balls.step(1.0 / 120.0, &mut ground, &mut [], &mut grains);
        }
        assert!(balls.flying[0].pos[0] > 130.0);
        assert!(grains.is_empty());
    }

    #[test]
    fn the_monitor_edge_bounces_slow_balls_and_breaks_fast_ones() {
        let mut ground = Heightfield::ground((400, 240), 23.0);
        let mut balls = Snowballs::default();
        let mut grains = Vec::new();
        balls.hold([10.0, 80.0], (9.0, mass(40.0)));
        balls.release([-180.0, 0.0], &ground, &[]);
        balls.step(1.0 / 120.0, &mut ground, &mut [], &mut grains);
        assert!(balls.flying[0].velocity[0] > 0.0 && grains.is_empty());
        assert!(!balls.take_impact().unwrap().broke);
        balls.hold([390.0, 80.0], (9.0, mass(40.0)));
        balls.release([620.0, 0.0], &ground, &[]);
        balls.step(1.0 / 120.0, &mut ground, &mut [], &mut grains);
        assert_eq!(balls.flying.len(), 1);
        let contact = balls.take_impact().unwrap();
        assert!(contact.broke && contact.x == 391.0);
        assert_eq!(
            grains.iter().map(|grain| grain.mass).sum::<Mass>(),
            mass(40.0)
        );
    }

    #[test]
    fn the_held_ball_moves_with_the_pointer() {
        let mut balls = Snowballs::default();
        balls.hold([10.0, 120.0], (9.0, mass(40.0)));
        balls.carry([160.0, 102.0]);
        assert_eq!(balls.held.unwrap().pos, [160.0, 93.0]);
    }
}
