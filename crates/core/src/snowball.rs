use crate::{
    Clump, Heightfield, first_landing,
    surface::{Mass, mass},
};

const GRAVITY: f32 = 740.0;

#[derive(Clone, Copy)]
pub enum BallPart {
    Plain,
    Buttons,
    Face,
}

struct Ball {
    pos: [f32; 2],
    previous: [f32; 2],
    velocity: [f32; 2],
    radius: f32,
    mass: Mass,
    thrown: bool,
}

struct Stack {
    x: f32,
    parts: Vec<(f32, Mass)>,
}

impl Stack {
    fn top(&self, ground: f32) -> f32 {
        ground
            - self
                .parts
                .iter()
                .map(|(radius, _)| 2.0 * radius - 1.0)
                .sum::<f32>()
    }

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
    since_motion: f32,
}

impl Snowballs {
    pub fn is_holding(&self) -> bool {
        self.held.is_some()
    }

    pub fn take_held(&mut self) -> Option<(f32, Mass)> {
        self.held.take().map(|ball| (ball.radius, ball.mass))
    }

    pub fn carry(&mut self, pos: [f32; 2], incoming: Option<(f32, Mass)>) {
        if let Some(body) = incoming {
            self.hold(pos, body);
        }
        if let Some(ball) = &mut self.held {
            let pos = [pos[0], (pos[1] - ball.radius - 5.0).max(ball.radius)];
            if incoming.is_none() && pos != ball.pos {
                let elapsed = self.since_motion.clamp(1.0 / 60.0, 0.08);
                ball.velocity = [
                    (pos[0] - ball.pos[0]) / elapsed,
                    (pos[1] - ball.pos[1]) / elapsed,
                ];
                self.since_motion = 0.0;
            }
            ball.pos = pos;
            ball.previous = ball.pos;
        }
    }

    pub(crate) fn hold(&mut self, pos: [f32; 2], (radius, mass): (f32, Mass)) {
        self.since_motion = 0.0;
        self.held = Some(Ball {
            pos,
            previous: pos,
            velocity: [0.0; 2],
            radius,
            mass,
            thrown: false,
        });
    }

    pub(crate) fn throw_at(&mut self, target: [f32; 2], ground: &Heightfield) -> bool {
        let Some(mut ball) = self.held.take() else {
            return false;
        };
        let dx = target[0] - ball.pos[0];
        let aim_y = target[1].min(ground_y(ground, target[0]) - ball.radius);
        let dy = aim_y - ball.pos[1];
        let duration = (dx.hypot(dy) / 650.0).clamp(0.38, 1.0);
        let speed = ball.velocity[0].hypot(ball.velocity[1]);
        if self.since_motion < 0.14 && speed > 65.0 {
            let scale = (740.0 / speed).min(0.76);
            ball.velocity = [ball.velocity[0] * scale, ball.velocity[1] * scale - 85.0];
        } else {
            ball.velocity = [dx / duration, dy / duration - GRAVITY * duration * 0.5];
        }
        ball.thrown = true;
        self.launch(ball);
        true
    }

    pub(crate) fn drop_at(&mut self, point: [f32; 2], ground: &Heightfield) {
        let Some(mut ball) = self.held.take() else {
            return;
        };
        let [x, y] = point;
        let mut top = ground_y(ground, x);
        if let Some(stack) = self
            .stacks
            .iter()
            .find(|stack| (x - stack.x).abs() <= stack.parts[0].0)
        {
            top = stack.top(ground_y(ground, stack.x));
        }
        ball.pos = [x, y.min(top - ball.radius - 4.0)];
        ball.previous = ball.pos;
        ball.velocity = [0.0; 2];
        self.launch(ball);
    }

    fn launch(&mut self, ball: Ball) {
        if self.flying.len() >= 24 {
            self.flying.remove(0);
        }
        self.flying.push(ball);
    }

    pub(crate) fn step(
        &mut self,
        dt: f32,
        ground: &mut Heightfield,
        ledges: &mut [Heightfield],
        grains: &mut Vec<Clump>,
    ) {
        self.since_motion += dt;
        let width = ground.surface().rect.width;
        let stacks = &mut self.stacks;
        self.flying.retain_mut(|ball| {
            ball.previous = ball.pos;
            ball.pos[0] += ball.velocity[0] * dt;
            ball.pos[1] += (ball.velocity[1] + GRAVITY * dt * 0.5) * dt;
            ball.velocity[1] += GRAVITY * dt;
            if ball.thrown {
                return step_throw(ball, stacks, ground, ledges, grains);
            }
            let x = ball.pos[0];
            if x < 0.0 || x >= width {
                return false;
            }
            if ball.velocity[1] <= 0.0 {
                return true;
            }
            let from = ball.previous[1] + ball.radius;
            let to = ball.pos[1] + ball.radius;
            for stack in &mut *stacks {
                let base = ground_y(ground, stack.x);
                let top = stack.top(base);
                let (radius, _) = *stack.parts.last().unwrap();
                if (x - stack.x).abs() <= radius + 3.0 && from <= top && to >= top {
                    if stack.parts.len() < 3 {
                        stack
                            .parts
                            .push((ball.radius.min(radius * 0.82), ball.mass));
                    }
                    return false;
                }
            }
            if to >= ground_y(ground, x) {
                if stacks.len() == 32 {
                    stacks.remove(0);
                }
                stacks.push(Stack {
                    x,
                    parts: vec![(ball.radius, ball.mass)],
                });
                return false;
            }
            true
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

fn step_throw(
    ball: &Ball,
    stacks: &mut Vec<Stack>,
    ground: &mut Heightfield,
    ledges: &mut [Heightfield],
    grains: &mut Vec<Clump>,
) -> bool {
    let [x, y] = ball.pos;
    let width = ground.surface().rect.width;
    let burst = |pos, mass| Clump::burst(pos, ball.velocity, mass);
    if let Some(index) = stacks.iter().position(|stack| {
        stack
            .centers(ground_y(ground, stack.x))
            .any(|([cx, cy], radius, _)| (x - cx).hypot(y - cy) <= ball.radius + radius)
    }) {
        let stack = stacks.remove(index);
        for (pos, _, mass) in stack.centers(ground_y(ground, stack.x)) {
            grains.extend(burst(pos, mass));
        }
        grains.extend(burst(ball.pos, ball.mass));
        return false;
    }
    let [old_x, old_y] = ball.previous;
    let start = [old_x, old_y + ball.radius];
    let end = [x, y + ball.radius];
    if let Some((t, _, field)) = first_landing(
        ledges.iter_mut().chain(std::iter::once(&mut *ground)),
        start,
        end,
    ) {
        let point = [old_x + (x - old_x) * t, start[1] + (end[1] - start[1]) * t];
        let disturbed = field.remove_snow(point[0], mass(28.0), 0);
        grains.extend(Clump::burst(point, ball.velocity, ball.mass + disturbed));
        return false;
    }
    if !(0.0..width).contains(&x) || end[1] >= ground_y(ground, x) {
        grains.extend(burst(
            [x.clamp(0.0, width), y.min(ground_y(ground, x))],
            ball.mass,
        ));
        return false;
    }
    true
}

fn ground_y(ground: &Heightfield, x: f32) -> f32 {
    ground.snow_y(x).unwrap_or(ground.surface().rect.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_ball_follows_the_pointer_and_keeps_its_size_on_transfer() {
        let ground = Heightfield::ground((400, 200), 23.0);
        let mut source = Snowballs::default();
        source.hold([10.0, 120.0], (9.0, mass(40.0)));
        source.carry([160.0, 102.0], None);
        source.draw(&ground, 0.0, |pos, radius, _| {
            assert_eq!(pos, [160.0, 88.0]);
            assert_eq!(radius, 9.0);
        });
        let mut target = Snowballs::default();
        target.carry([10.0, 102.0], source.take_held());
        assert!(!source.is_holding());
        assert_eq!(target.take_held(), Some((9.0, mass(40.0))));
    }

    #[test]
    fn three_dropped_balls_make_a_snowman() {
        let mut ground = Heightfield::ground((400, 200), 23.0);
        let mut balls = Snowballs::default();
        let mut grains = Vec::new();
        for _ in 0..3 {
            balls.hold([15.0, 45.0], (10.0, mass(40.0)));
            balls.drop_at([200.0, 112.0], &ground);
            for _ in 0..120 {
                balls.step(1.0 / 120.0, &mut ground, &mut [], &mut grains);
            }
        }
        assert!(balls.flying.is_empty());
        assert_eq!(balls.stacks.len(), 1);
        let mut head = false;
        balls.draw(&ground, 1.0, |_, _, part| {
            head |= matches!(part, BallPart::Face)
        });
        assert!(head);
        balls.hold([160.0, 165.0], (9.0, mass(40.0)));
        balls.carry([180.0, 175.0], None);
        assert!(balls.throw_at([180.0, 175.0], &ground));
        for _ in 0..30 {
            balls.step(1.0 / 120.0, &mut ground, &mut [], &mut grains);
        }
        assert!(balls.stacks.is_empty());
        assert!(grains.len() >= 60);
        assert_eq!(
            grains.iter().map(|grain| grain.mass).sum::<Mass>(),
            mass(160.0)
        );
    }

    #[test]
    fn throwing_at_the_ground_sends_a_ball_across_the_screen() {
        let mut ground = Heightfield::ground((400, 200), 23.0);
        let mut balls = Snowballs::default();
        let mut grains = Vec::new();
        balls.hold([30.0, 175.0], (9.0, mass(40.0)));
        assert!(balls.throw_at([260.0, 195.0], &ground));
        for _ in 0..120 {
            balls.step(1.0 / 120.0, &mut ground, &mut [], &mut grains);
        }
        assert!(balls.flying.is_empty() && balls.stacks.is_empty());
        assert!(!grains.is_empty());
        assert!(
            grains
                .iter()
                .all(|grain| (grain.pos[0] - 260.0).abs() < 5.0)
        );
    }

    #[test]
    fn an_impact_breaks_the_ball_and_scours_a_window_ledge() {
        let mut ground = Heightfield::ground((400, 240), 23.0);
        let mut ledge = Heightfield::new(
            crate::Surface {
                id: 1,
                rect: crate::Rect {
                    x: 110.0,
                    y: 140.0,
                    width: 100.0,
                    height: 60.0,
                },
                z_index: 0,
            },
            23.0,
        );
        for column in 8..35 {
            ledge.deposit(column, mass(6.0));
        }
        let before = ledge.total_mass();
        let mut grains = Vec::new();
        let mut balls = Snowballs::default();
        balls.hold([150.0, 90.0], (9.0, mass(40.0)));
        assert!(balls.throw_at([150.0, 160.0], &ground));
        for _ in 0..90 {
            balls.step(
                1.0 / 120.0,
                &mut ground,
                std::slice::from_mut(&mut ledge),
                &mut grains,
            );
        }
        assert!(ledge.total_mass() < before);
        assert!(grains.iter().any(|grain| grain.pos[1] < 140.0));
        assert_eq!(
            ledge.total_mass() + grains.iter().map(|grain| grain.mass).sum::<Mass>(),
            before + mass(40.0)
        );
    }
}
