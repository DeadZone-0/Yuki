use std::ops::Range;

use crate::clump::{CLUMP_GRAVITY, Clump};

const SLIDE_COHESION: f32 = 1.25;
const FREE_FACE_COHESION: f32 = 5.5;
const EDGE_BREAK_HEIGHT: f32 = 1.75;

pub const COLUMN_WIDTH: f32 = 2.0;

// Integer area units keep mass transfers exact.
pub(crate) type Mass = u64;
const UNITS_PER_PIXEL_SQUARED: f64 = 10_000.0;

pub(crate) fn mass(area: f64) -> Mass {
    (area * UNITS_PER_PIXEL_SQUARED) as Mass
}

pub(crate) fn area(mass: Mass) -> f64 {
    mass as f64 / UNITS_PER_PIXEL_SQUARED
}

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn valid_ledge(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.width.is_finite() && self.width > 0.0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Surface {
    pub id: u64,
    pub rect: Rect,
    /// Higher values are in front when top edges coincide.
    pub z_index: i32,
}

pub struct Heightfield {
    pub(crate) surface: Surface,
    heights: Vec<f32>,
    mass: Vec<Mass>,
    capacity: Vec<Mass>,
    max_depth: f32,
    max_height: f32,
    previous_x: f32,
    last_move: Option<(f64, f32)>,
    slosh_offset: f32,
    slosh_speed: f32,
    slide_direction: Vec<i8>,
    edge_sliding: [bool; 2],
    impact_overflow: [Mass; 2],
    ground: bool,
    visible: Vec<Range<f32>>,
}

impl Heightfield {
    pub(crate) fn new(surface: Surface, max_depth: f32) -> Self {
        let mut field = Self {
            surface,
            heights: Vec::new(),
            mass: Vec::new(),
            capacity: Vec::new(),
            max_depth,
            max_height: 0.0,
            previous_x: surface.rect.x,
            last_move: None,
            slosh_offset: 0.0,
            slosh_speed: 0.0,
            slide_direction: Vec::new(),
            edge_sliding: [false; 2],
            impact_overflow: [0; 2],
            ground: false,
            visible: Vec::new(),
        };
        field.update(surface);
        field
    }

    pub(crate) fn ground(size: (u32, u32), max_depth: f32) -> Self {
        let mut field = Self::new(Self::ground_surface(size), max_depth);
        field.ground = true;
        field.update_capacity();
        field
    }

    pub(crate) fn resize_ground(&mut self, size: (u32, u32), inset: f32) {
        let mut surface = Self::ground_surface(size);
        surface.rect.y = (surface.rect.y - inset).max(0.0);
        self.update(surface);
    }

    fn ground_surface((width, height): (u32, u32)) -> Surface {
        Surface {
            id: u64::MAX,
            rect: Rect {
                x: 0.0,
                y: height as f32,
                width: width as f32,
                height: 0.0,
            },
            z_index: i32::MIN,
        }
    }

    fn update(&mut self, surface: Surface) {
        let width_changed = self.surface.rect.width != surface.rect.width;
        self.surface = surface;
        if !width_changed && !self.mass.is_empty() {
            return;
        }
        self.visible.clear();
        self.visible.push(0.0..surface.rect.width);

        let count = (surface.rect.width / COLUMN_WIDTH).ceil().max(1.0) as usize;
        self.slide_direction.resize(count - 1, 0);
        self.edge_sliding = [false; 2];
        self.mass.resize(count, 0);
        self.heights.resize(count, 0.0);
        self.update_capacity();
        self.max_height = 0.0;
        for column in 0..count {
            self.write_mass(column, self.mass[column].min(self.capacity(column)));
        }
    }

    pub(crate) fn move_to(&mut self, surface: Surface, now: f64, grains: &mut Vec<Clump>) {
        let old = self.surface.rect;
        let dx = surface.rect.x - old.x;
        let dy = surface.rect.y - old.y;
        if dx != 0.0 || dy != 0.0 {
            let (elapsed, old_speed) = self
                .last_move
                .map(|(last, speed)| (now - last, speed))
                .filter(|(elapsed, _)| *elapsed <= 0.3)
                .unwrap_or((0.25, 0.0));
            let dt = elapsed.clamp(0.045, 0.25) as f32;
            let speed = dx / dt;
            let acceleration = (speed - old_speed) / dt;
            self.last_move = Some((now, speed));
            self.slosh_speed = (self.slosh_speed - acceleration * dt * 0.40).clamp(-135.0, 135.0);
            // A downward jerk can pull the ledge out from under the pile.
            let shock = acceleration.hypot(dy.max(0.0) / (dt * dt));
            let fraction = ((shock - 950.0) / 4200.0).clamp(0.0, 0.85);
            if fraction > 0.0 {
                self.release(fraction, grains);
            }
        }
        self.resize_to(surface, grains);
    }

    pub(crate) fn restore(&mut self, surface: Surface, grains: &mut Vec<Clump>) {
        self.last_move = None;
        self.slosh_offset = 0.0;
        self.slosh_speed = 0.0;
        self.previous_x = surface.rect.x;
        self.resize_to(surface, grains);
    }

    fn resize_to(&mut self, surface: Surface, grains: &mut Vec<Clump>) {
        let old = self.surface.rect;
        if old.width == surface.rect.width {
            self.surface = surface;
            return;
        }
        let source = std::mem::take(&mut self.mass);
        self.update(surface);
        let total: Mass = source.iter().sum();
        let scale = f64::from(old.width) / f64::from(surface.rect.width);
        let column_width = f64::from(COLUMN_WIDTH);
        let mut old_column = 0;
        let mut prefix = 0;
        let mut assigned = 0;
        let mut overflow = 0;
        // Integrate the old profile at each new boundary so rounding never loses mass.
        for column in 0..self.mass.len() {
            let end = if column + 1 == self.mass.len() {
                total
            } else {
                let boundary = (column + 1) as f64 * column_width * scale;
                while old_column + 1 < source.len()
                    && (old_column + 1) as f64 * column_width <= boundary
                {
                    prefix += source[old_column];
                    old_column += 1;
                }
                let left = old_column as f64 * column_width;
                let span = (f64::from(old.width) - left).min(column_width);
                prefix
                    + (source[old_column] as f64 * ((boundary - left) / span).clamp(0.0, 1.0))
                        as Mass
            };
            let available = end - assigned + overflow;
            assigned = end;
            let stored = available.min(self.capacity(column));
            self.write_mass(column, stored);
            overflow = available - stored;
        }
        for column in (0..self.mass.len()).rev() {
            if overflow == 0 {
                break;
            }
            let added = overflow.min(self.capacity(column) - self.mass[column]);
            self.write_mass(column, self.mass[column] + added);
            overflow -= added;
        }
        if overflow > 0 {
            let rect = surface.rect;
            let (x, direction) = if rect.x > old.x {
                (rect.x, -1.0)
            } else {
                (rect.x + rect.width, 1.0)
            };
            grains.extend(Clump::shed_layer(
                [x, rect.y - self.max_depth],
                rect.y,
                direction,
                0.0,
                overflow,
            ));
        }
    }

    pub(crate) fn set_max_depth(&mut self, max_depth: f32) {
        if (self.max_depth - max_depth).abs() <= f32::EPSILON {
            return;
        }
        self.max_depth = max_depth;
        self.update_capacity();
        self.max_height = 0.0;
        for column in 0..self.mass.len() {
            self.write_mass(column, self.mass[column].min(self.capacity(column)));
        }
    }

    pub(crate) fn clear(&mut self) {
        self.mass.fill(0);
        self.heights.fill(0.0);
        self.impact_overflow = [0; 2];
        self.slide_direction.fill(0);
        self.edge_sliding = [false; 2];
        self.max_height = 0.0;
    }

    pub(crate) fn melt(&mut self, rate: f32, dt: f32) {
        if rate <= 0.0 || !rate.is_finite() || self.max_height == 0.0 {
            return;
        }
        let step = f64::from(rate) * f64::from(dt);
        self.max_height = 0.0;
        for column in 0..self.mass.len() {
            let stored = self.mass[column];
            if stored == 0 {
                continue;
            }
            let loss = mass(step * f64::from(self.column_width(column))).max(1);
            self.write_mass(column, stored.saturating_sub(loss));
        }
    }

    pub(crate) fn blow(&mut self, gust: f32, time: f32, dt: f32, grains: &mut Vec<Clump>) {
        if gust.abs() < 12.0 || self.max_height < 0.8 || self.mass.len() < 2 {
            return;
        }
        let strength = ((gust.abs() - 12.0) / 70.0).clamp(0.0, 1.0);
        let dir_sign = if gust >= 0.0 { 1.0 } else { -1.0 };
        let seed = self.surface.id as u32 ^ 0x9e37_79b9;
        let Rect { x, y, .. } = self.surface.rect;

        // Walk upwind so shifted snow moves one column per tick.
        for step in 0..self.mass.len() - 1 {
            let from = if gust >= 0.0 {
                self.mass.len() - 2 - step
            } else {
                step + 1
            };
            let to = if gust >= 0.0 { from + 1 } else { from - 1 };
            let height = self.heights[from];
            if height < 0.8 {
                continue;
            }
            let local_x = from as f32 * COLUMN_WIDTH + self.column_width(from) * 0.5;
            if !self.visible.iter().any(|range| range.contains(&local_x)) {
                continue;
            }
            let wave =
                0.5 + 0.5 * crate::noise::drift(from as f32 * 0.35 - time * 1.8 * dir_sign, seed);
            let fraction = (f64::from(strength * wave * dt) * 1.4).min(0.35);
            let moved = ((self.mass[from] as f64 * fraction) as Mass)
                .min(self.capacity(to).saturating_sub(self.mass[to]));
            if moved > 0 {
                self.write_mass(from, self.mass[from] - moved);
                self.write_mass(to, self.mass[to] + moved);
            }

            if self.heights[from] > 3.5
                && grains.len() < 160
                && crate::noise::drift(from as f32 * 1.7 + time * 3.1, seed ^ 0x51a7) > 0.88
            {
                let lifted = mass(0.55).min(self.mass[from]);
                if lifted > 0 {
                    self.write_mass(from, self.mass[from] - lifted);
                    grains.push(Clump::lift(
                        [x + local_x, y - self.heights[from] - 1.5],
                        1.7,
                        [gust * 0.75, -24.0 * strength],
                        lifted,
                    ));
                }
            }
        }
        self.max_height = self.heights.iter().copied().fold(0.0, f32::max);
    }

    pub(crate) fn slosh(&mut self, dt: f32) {
        if self.slosh_offset.abs() + self.slosh_speed.abs() < 0.01 {
            return;
        }
        let dt = dt.min(1.0 / 30.0);
        self.slosh_speed += (-42.0 * self.slosh_offset - 9.0 * self.slosh_speed) * dt;
        let shift = self.slosh_speed * dt;
        self.slosh_offset += shift;
        let pairs = self.mass.len() - 1;
        for index in 0..pairs {
            let (from, to) = if shift < 0.0 {
                (index + 1, index)
            } else {
                (pairs - index - 1, pairs - index)
            };
            let fraction = (shift.abs() / self.column_width(from)).min(1.0);
            let moved = ((self.mass[from] as f64 * f64::from(fraction)) as Mass)
                .min(self.capacity(to) - self.mass[to]);
            if moved > 0 {
                self.write_mass(from, self.mass[from] - moved);
                self.write_mass(to, self.mass[to] + moved);
            }
        }
    }

    pub(crate) fn release(&mut self, fraction: f32, grains: &mut Vec<Clump>) {
        let Rect { x, y, width, .. } = self.surface.rect;
        let group = self.mass.len().div_ceil(180).max(3);
        let seed = self.surface.id as u32 ^ x.to_bits().rotate_left(13) ^ y.to_bits();
        for first in (0..self.mass.len()).step_by(group) {
            let last = (first + group).min(self.mass.len());
            let mut released = 0;
            let mut center = [0.0; 2];
            for column in first..last {
                let stored = self.mass[column];
                let amount = if fraction == 1.0 {
                    stored
                } else {
                    let loose = 0.4 + 0.6 * (self.heights[column] / 8.0).min(1.0);
                    (stored as f64 * f64::from(fraction * loose)) as Mass
                };
                if amount == 0 {
                    continue;
                }
                let height = self.heights[column];
                let mid = column as f32 * COLUMN_WIDTH + self.column_width(column) * 0.5;
                self.write_mass(column, stored - amount);
                center[0] += mid * amount as f32;
                center[1] += (height + self.heights[column]) * 0.5 * amount as f32;
                released += amount;
            }
            if released > 0 {
                let weight = released as f32;
                let jitter = crate::noise::drift(first as f32 * 0.73, seed);
                let local_x = (center[0] / weight + jitter * 1.2).clamp(0.0, width);
                let height = center[1] / weight;
                let size =
                    (area(released).sqrt() as f32 * 0.85).clamp(1.4, 4.2) * (0.82 + 0.18 * jitter);
                grains.push(Clump::detach(
                    [x + local_x, y - height * (1.0 + 0.32 * jitter)],
                    size,
                    0.0,
                    released,
                ));
            }
        }
        if fraction == 1.0 {
            for (edge, amount) in self.impact_overflow.iter_mut().enumerate() {
                let released = std::mem::take(amount);
                if released > 0 {
                    let corner = [x + edge as f32 * width, y];
                    let direction = if edge == 0 { -1.0 } else { 1.0 };
                    grains.extend(Clump::shed_layer(corner, y, direction, 0.0, released));
                }
            }
        }
        self.max_height = self.heights.iter().copied().fold(0.0, f32::max);
    }

    pub fn surface(&self) -> Surface {
        self.surface
    }

    pub fn visible_ranges(&self) -> &[Range<f32>] {
        &self.visible
    }

    pub(crate) fn snow_y(&self, x: f32) -> Option<f32> {
        let local = x - self.surface.rect.x;
        if !self.visible.iter().any(|range| range.contains(&local)) {
            return None;
        }
        let column = (local / COLUMN_WIDTH) as usize;
        let t = (local - column as f32 * COLUMN_WIDTH) / self.column_width(column);
        let left = self.profile_height(column);
        let right = self.profile_height(column + 1);
        Some(self.surface.rect.y - (left + (right - left) * t))
    }

    pub(crate) fn scoop(&mut self, x: f32) -> Option<(f32, Mass)> {
        let removed = self.remove_snow(x, mass(70.0), mass(12.0));
        (removed > 0).then(|| {
            (
                (area(removed).sqrt() as f32 * 1.3).clamp(7.0, 11.0),
                removed,
            )
        })
    }

    pub(crate) fn remove_snow(&mut self, x: f32, limit: Mass, minimum: Mass) -> Mass {
        let local = x - self.surface.rect.x;
        let first = ((local - 23.0) / COLUMN_WIDTH) as usize;
        let last = (((local + 23.0) / COLUMN_WIDTH) as usize).min(self.mass.len() - 1);
        let available = |field: &Self, column| {
            let center = column as f32 * COLUMN_WIDTH + field.column_width(column) * 0.5;
            if !field.visible.iter().any(|range| range.contains(&center)) {
                return 0;
            }
            let weight = (1.0 - (center - local).abs() / 24.0).max(0.0);
            field.mass[column].min(mass(f64::from(5.0 * weight * field.column_width(column))))
        };
        let total: Mass = (first..=last).map(|column| available(self, column)).sum();
        if total == 0 || total < minimum {
            return 0;
        }
        let fraction = (limit as f64 / total as f64).min(1.0);
        let mut extracted = 0;
        for column in first..=last {
            let removed = (available(self, column) as f64 * fraction) as Mass;
            self.write_mass(column, self.mass[column] - removed);
            extracted += removed;
        }
        extracted
    }

    pub(crate) fn set_occluders(&mut self, surfaces: &[Surface]) {
        let rect = self.surface.rect;
        self.visible.clear();
        self.visible.push(0.0..rect.width);
        for surface in surfaces {
            let other = surface.rect;
            if surface.z_index <= self.surface.z_index
                || !(other.y..other.y + other.height).contains(&rect.y)
            {
                continue;
            }
            let start = other.x - rect.x;
            let end = start + other.width;
            if end <= 0.0 || start >= rect.width || end <= start {
                continue;
            }
            let mut index = 0;
            while index < self.visible.len() {
                let range = &mut self.visible[index];
                if start >= range.end || end <= range.start {
                    index += 1;
                    continue;
                }
                let right = end..range.end;
                if start > range.start {
                    range.end = start;
                    index += 1;
                } else {
                    self.visible.remove(index);
                }
                if right.start < right.end {
                    self.visible.insert(index, right);
                    break;
                }
            }
        }
    }

    /// Column heights in logical pixels, left to right from the window origin.
    pub fn heights(&self) -> &[f32] {
        &self.heights
    }

    /// Heights at column boundaries, shared by rendering and collision checks.
    pub fn profile(&self) -> impl ExactSizeIterator<Item = f32> + '_ {
        (0..self.heights.len() + 1).map(|boundary| self.profile_height(boundary))
    }

    fn profile_height(&self, boundary: usize) -> f32 {
        let count = self.heights.len() as isize;
        let sum: f32 = [1.0, 3.0, 6.0, 10.0, 10.0, 6.0, 3.0, 1.0]
            .into_iter()
            .enumerate()
            .map(|(tap, weight)| {
                let index = boundary as isize + tap as isize - 4;
                let sample = if self.ground {
                    index.clamp(0, count - 1)
                } else if (0..count).contains(&index) {
                    index
                } else {
                    let period = count * 2;
                    let index = index.rem_euclid(period);
                    index.min(period - 1 - index)
                };
                self.heights[sample as usize] * weight
            })
            .sum();
        sum / 40.0
    }

    pub(crate) fn landing(&self, start: [f32; 2], end: [f32; 2]) -> Option<(f32, usize)> {
        let Rect { x, y, width, .. } = self.surface.rect;
        let min_x = start[0].min(end[0]) - x;
        let max_x = start[0].max(end[0]) - x;
        if self.visible.is_empty()
            || max_x < 0.0
            || min_x >= width
            || end[1] < y - self.max_height
            || start[1] > y
        {
            return None;
        }

        let first = (min_x / COLUMN_WIDTH) as usize;
        let last = ((max_x / COLUMN_WIDTH) as usize).min(self.heights.len() - 1);
        let dx = end[0] - start[0];
        let dy = end[1] - start[1];
        let mut hit = None;
        let mut left_height = self.profile_height(first);
        for column in first..=last {
            let right_height = self.profile_height(column + 1);
            let left = column as f32 * COLUMN_WIDTH;
            let right = (left + COLUMN_WIDTH).min(width);
            let slope = (right_height - left_height) / (right - left);
            let start_distance = start[1] - y + left_height + slope * (start[0] - x - left);
            let approach = dy + slope * dx;
            left_height = right_height;
            if approach <= 0.0 || start_distance > 0.0 {
                continue;
            }
            let t = -start_distance / approach;
            let local_x = start[0] - x + dx * t;
            if t <= 1.0
                && local_x >= left
                && local_x < right
                && self.visible.iter().any(|range| range.contains(&local_x))
                && hit.is_none_or(|(best, _)| t < best)
            {
                hit = Some((t, column));
            }
        }
        hit
    }

    pub(crate) fn deposit(&mut self, column: usize, mass: Mass) {
        let column = column as isize;
        let neighbor = mass / 4;
        self.deposit_at(column - 1, neighbor, column);
        self.deposit_at(column, mass - 2 * neighbor, column);
        self.deposit_at(column + 1, neighbor, column);
    }

    pub(crate) fn spread_impact(&mut self, column: usize, mass: Mass, radius: usize) {
        let column = column as isize;
        let mut first = column - radius as isize;
        let mut last = column + radius as isize;
        if self.ground {
            first = first.max(0);
            last = last.min(self.mass.len() as isize - 1);
        }

        let weight = |i: isize| (radius + 1 - column.abs_diff(i)) as u64;
        let total_weight: u64 = (first..=last).map(weight).sum();
        let mut distributed = 0;
        for i in first..=last {
            let added =
                (u128::from(mass) * u128::from(weight(i)) / u128::from(total_weight)) as Mass;
            self.deposit_at(i, added, column);
            distributed += added;
        }
        self.deposit_at(column, mass - distributed, column);
    }

    fn deposit_at(&mut self, column: isize, mass: Mass, contact: isize) {
        let last = self.mass.len() as isize - 1;
        if !self.ground {
            // Queue snow that misses the ledge for the next spill.
            if column < 0 {
                self.impact_overflow[0] += mass;
                return;
            }
            if column > last {
                self.impact_overflow[1] += mass;
                return;
            }
        }
        let mut column = column.clamp(0, last) as usize;
        if column as isize != contact && !self.ground {
            let left = column as f32 * COLUMN_WIDTH;
            let right = left + self.column_width(column);
            if !self
                .visible
                .iter()
                .any(|range| left < range.end && right > range.start)
            {
                column = contact as usize;
            }
        }
        let stored = self.mass[column]
            .saturating_add(mass)
            .min(self.capacity(column));
        self.write_mass(column, stored);
    }

    pub(crate) fn relax(&mut self, slope: f32) {
        let pairs = self.mass.len() - 1;
        for pass in 0..4 {
            for index in 0..pairs {
                let left = if pass % 2 == 0 {
                    index
                } else {
                    pairs - 1 - index
                };
                let right = left + 1;
                let left_width = self.column_width(left);
                let right_width = self.column_width(right);
                let difference = self.heights[left] - self.heights[right];
                let excess = difference.abs() - slope * (left_width + right_width) * 0.5;
                if excess <= 0.0 {
                    self.slide_direction[left] = 0;
                    continue;
                }
                let direction = if difference > 0.0 { 1 } else { -1 };
                let depth = self.heights[left] + self.heights[right];
                let break_threshold = SLIDE_COHESION / (1.0 + depth * 0.15);
                // It takes a steeper slope to start a slide than to keep one going.
                if self.slide_direction[left] != direction && excess <= break_threshold {
                    self.slide_direction[left] = 0;
                    continue;
                }
                let (high, low) = if direction > 0 {
                    (left, right)
                } else {
                    (right, left)
                };
                let moved = mass(
                    0.6 * f64::from(excess) / f64::from(left_width.recip() + right_width.recip()),
                )
                .min(self.mass[high])
                .min(self.capacity(low) - self.mass[low]);
                self.slide_direction[left] = if moved > 0 { direction } else { 0 };
                if moved > 0 {
                    self.write_mass(high, self.mass[high] - moved);
                    self.write_mass(low, self.mass[low] + moved);
                }
            }
        }
    }

    pub(crate) fn horizontal_speed(&mut self, dt: f32) -> f32 {
        let previous = std::mem::replace(&mut self.previous_x, self.surface.rect.x);
        ((self.surface.rect.x - previous) / dt).clamp(-80.0, 80.0)
    }

    pub(crate) fn shed_edges(
        &mut self,
        slope: f32,
        dt: f32,
        window_speed: f32,
        grains: &mut Vec<Clump>,
    ) {
        let last = self.mass.len() - 1;
        let Rect { x, y, width, .. } = self.surface.rect;
        let mut changed = false;
        for (edge, (column, boundary, edge_x, direction)) in
            [(0, 0, x, -1.0), (last, last + 1, x + width, 1.0)]
                .into_iter()
                .enumerate()
        {
            if !self.visible.iter().any(|range| {
                if edge == 0 {
                    range.start == 0.0
                } else {
                    range.end == width
                }
            }) {
                continue;
            }
            let impact = std::mem::take(&mut self.impact_overflow[edge]);
            if impact > 0 {
                let top = y - self.profile_height(boundary);
                grains.extend(Clump::shed_layer(
                    [edge_x, top],
                    top,
                    direction,
                    window_speed,
                    impact,
                ));
            }

            let width = self.column_width(column);
            let stable = FREE_FACE_COHESION + slope * width * 0.5;
            let excess_height = self.heights[column] - stable;
            let excess =
                self.mass[column].saturating_sub(mass(f64::from(stable) * f64::from(width)));
            let grain = mass(0.25);
            if excess < grain {
                self.edge_sliding[edge] = false;
                continue;
            }
            if !self.edge_sliding[edge] && excess_height <= EDGE_BREAK_HEIGHT {
                continue;
            }
            self.edge_sliding[edge] = true;

            // A thicker unsupported layer falls faster.
            let speed = (CLUMP_GRAVITY * excess_height).sqrt();
            let fraction = (speed * dt / width).min(1.0);
            let released = ((excess as f64 * f64::from(fraction)) as Mass)
                .max(grain)
                .min(excess);
            let top = y - self.profile_height(boundary);
            self.write_mass(column, self.mass[column] - released);
            let settled_top = y - self.profile_height(boundary);
            grains.extend(Clump::shed_layer(
                [edge_x, top],
                settled_top,
                direction,
                window_speed,
                released,
            ));
            changed = true;
        }
        if changed {
            self.max_height = self.heights.iter().copied().fold(0.0, f32::max);
        }
    }

    #[cfg(test)]
    pub(crate) fn total_mass(&self) -> Mass {
        self.mass.iter().sum::<Mass>() + self.impact_overflow.iter().sum::<Mass>()
    }

    fn column_width(&self, column: usize) -> f32 {
        (self.surface.rect.width - column as f32 * COLUMN_WIDTH).min(COLUMN_WIDTH)
    }

    fn capacity(&self, column: usize) -> Mass {
        self.capacity[column]
    }

    fn update_capacity(&mut self) {
        let width = self.surface.rect.width;
        let seed = self.surface.id as u32;
        self.capacity.clear();
        for column in 0..self.mass.len() {
            let span = self.column_width(column);
            let x = column as f32 * COLUMN_WIDTH + span * 0.5;
            let limit = if width < 100.0 {
                1.0
            } else {
                let crest = 0.87
                    + 0.10 * crate::noise::drift(x / 71.0, seed)
                    + 0.03 * crate::noise::drift(x / 23.0, seed ^ 93);
                let taper = if self.ground {
                    1.0
                } else {
                    (x.min(width - x) / (width * 0.22).min(37.0)).clamp(0.0, 1.0)
                };
                let smooth = taper * taper * (3.0 - 2.0 * taper);
                0.20 + (crest - 0.20) * smooth
            };
            self.capacity
                .push(mass(f64::from(self.max_depth * limit) * f64::from(span)));
        }
    }

    fn write_mass(&mut self, column: usize, mass: Mass) {
        self.mass[column] = mass;
        let height = (area(mass) / f64::from(self.column_width(column))) as f32;
        self.heights[column] = height;
        self.max_height = self.max_height.max(height);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(width: f32, max_depth: f32) -> Heightfield {
        Heightfield::new(
            Surface {
                id: 1,
                rect: Rect {
                    x: 0.0,
                    y: 40.0,
                    width,
                    height: 20.0,
                },
                z_index: 0,
            },
            max_depth,
        )
    }

    #[test]
    fn flakes_contact_the_drawn_profile_at_the_actual_x_position() {
        let mut field = field(200.0, 40.0);
        for column in 0..field.heights.len() {
            field.write_mass(column, mass(80.0));
        }
        field.write_mass(0, mass(2.0));
        field.write_mass(99, mass(2.0));
        let profile: Vec<_> = field.profile().collect();
        assert_eq!(profile[40], 40.0);
        assert_eq!(profile[41], 40.0);
        assert!(profile[0] < profile[5]);
        assert!(profile[100] < profile[95]);

        let x = 81.0;
        let top = field.surface.rect.y - (profile[40] + profile[41]) * 0.5;
        assert!(field.landing([x, top - 1.0], [x, top - 0.1]).is_none());
        let (t, column) = field.landing([x, top - 1.0], [x, top + 1.0]).unwrap();
        assert_eq!(column, 40);
        assert!((t - 0.5).abs() < 0.00001);
    }

    const DT: f32 = 1.0 / crate::STEPS_PER_SECOND as f32;

    #[test]
    fn higher_windows_mask_ledge_ranges_without_erasing_snow() {
        let mut field = field(20.0, 40.0);
        field.write_mass(5, mass(8.0));
        let before = field.total_mass();
        let upper = |x, width, z_index| Surface {
            id: 2,
            rect: Rect {
                x,
                y: 28.0,
                width,
                height: 30.0,
            },
            z_index,
        };
        field.set_occluders(&[
            upper(5.5, 7.0, 1),
            upper(11.5, 3.0, 2),
            upper(0.0, 20.0, -1),
        ]);
        assert_eq!(field.visible_ranges(), &[0.0..5.5, 14.5..20.0]);
        assert!(field.landing([5.25, 25.0], [5.25, 41.0]).is_some());
        assert!(field.landing([5.5, 25.0], [5.5, 41.0]).is_none());
        assert!(field.landing([11.0, 25.0], [11.0, 41.0]).is_none());
        field.deposit(2, mass(8.0));
        assert_eq!(field.mass[3], 0);
        assert_eq!(field.mass[5], before);
        field.set_occluders(&[]);
        assert!(field.landing([11.0, 25.0], [11.0, 41.0]).is_some());
        assert_eq!(field.total_mass(), before + mass(8.0));
    }

    #[test]
    fn scooping_removes_snow_from_the_exposed_side() {
        let mut field = field(60.0, 40.0);
        assert!(field.scoop(18.0).is_none());
        for column in 0..30 {
            field.write_mass(column, mass(10.0));
        }
        field.visible[0].end = 30.0;
        let before = field.total_mass();
        assert!(field.scoop(21.0).is_some());
        assert!(field.total_mass() < before);
        assert!(field.mass[15..].iter().all(|&column| column == mass(10.0)));
    }

    #[test]
    fn cohesion_holds_a_shallow_rim_until_an_avalanche_starts() {
        let mut field = field(200.0, 40.0);
        field.write_mass(0, mass(15.0));
        let mut grains = Vec::new();
        for _ in 0..120 {
            field.shed_edges(0.75, DT, 0.0, &mut grains);
        }
        assert!(grains.is_empty());
        assert_eq!(field.heights()[0], 7.5);

        field.write_mass(0, mass(27.0));
        let top = field.surface.rect.y - field.profile_height(0);
        field.shed_edges(0.75, DT, 0.0, &mut grains);
        let remaining_top = field.surface.rect.y - field.profile_height(0);
        assert!(!grains.is_empty());
        for grain in &grains {
            assert!(grain.pos[0] < field.surface.rect.x);
            assert!((top..=remaining_top).contains(&(grain.pos[1] + grain.size * 0.35)));
        }
        for _ in 0..120 {
            field.shed_edges(0.75, DT, 0.0, &mut grains);
        }
        assert!((6.2..6.4).contains(&field.heights()[0]));
        assert_eq!(
            field.total_mass() + grains.iter().map(|grain| grain.mass).sum::<Mass>(),
            mass(27.0)
        );
    }

    #[test]
    fn a_mature_ledge_forms_one_pile_with_sloped_edges() {
        let mut field = field(200.0, 40.0);
        for column in 0..field.heights.len() {
            field.write_mass(column, field.capacity(column));
        }
        let before = field.total_mass();
        let mut grains = Vec::new();
        for _ in 0..180 {
            field.relax(0.75);
            field.shed_edges(0.75, DT, 0.0, &mut grains);
        }
        let profile: Vec<_> = field.profile().collect();
        assert!(profile[0] > 5.0);
        assert!(profile[0] < profile[4] && profile[4] < profile[10]);
        assert!(profile[100] < profile[96] && profile[96] < profile[90]);
        assert!(profile[50] > 23.0);
        assert!(
            profile[35..65]
                .iter()
                .any(|height| (height - profile[50]).abs() > 0.5)
        );
        assert_eq!(
            field.total_mass() + grains.iter().map(|grain| grain.mass).sum::<Mass>(),
            before
        );
    }

    #[test]
    fn impacts_at_an_open_edge_do_not_concentrate_snow_in_the_corner() {
        let mut field = field(40.0, 40.0);
        let received = mass(8.0);
        field.deposit(0, received);
        assert_eq!(field.heights()[0], 2.0);
        assert_eq!(field.heights()[1], 1.0);

        let mut grains = Vec::new();
        field.shed_edges(0.75, DT, 0.0, &mut grains);
        let released = grains.iter().map(|grain| grain.mass).sum::<Mass>();
        assert_eq!(released, mass(2.0));
        assert!(grains.iter().all(|grain| grain.pos[0] < 0.0));
        assert_eq!(field.total_mass() + released, received);
    }

    #[test]
    fn a_wide_impact_keeps_its_footprint_at_the_right_edge() {
        let mut field = field(40.0, 40.0);
        let received = mass(24.0);
        field.spread_impact(19, received, 2);

        let mut grains = Vec::new();
        field.shed_edges(0.75, DT, 0.0, &mut grains);
        let released = grains.iter().map(|grain| grain.mass).sum::<Mass>();
        assert_eq!(released, mass(8.0) - 1);
        assert!(grains.iter().all(|grain| grain.pos[0] > 40.0));
        assert_eq!(field.total_mass() + released, received);
    }

    #[test]
    fn relaxation_conserves_mass_with_a_partial_column() {
        let mut field = field(11.5, 40.0);
        field.deposit(4, mass(21.1234));
        field.deposit(1, mass(17.4321));
        let before = field.mass.iter().sum::<Mass>();
        for _ in 0..30 {
            field.relax(0.75);
        }
        assert_eq!(field.mass.iter().sum::<Mass>(), before);
        let measured = field
            .heights
            .iter()
            .enumerate()
            .map(|(i, &height)| f64::from(height) * f64::from(field.column_width(i)))
            .sum::<f64>();
        assert!((measured - area(before)).abs() < 0.0001);
    }

    #[test]
    fn a_spike_settles_to_the_repose_slope() {
        let mut field = field(62.0, 40.0);
        field.write_mass(15, mass(68.0));
        for _ in 0..180 {
            field.relax(0.75);
        }
        assert!(field.heights[15] < 12.0);
        assert!(
            field
                .heights
                .windows(2)
                .all(|pair| (pair[0] - pair[1]).abs()
                    <= 1.501 + SLIDE_COHESION / (1.0 + (pair[0] + pair[1]) * 0.15))
        );
    }

    #[test]
    fn deposits_and_resizing_respect_the_depth_cap() {
        let mut field = field(7.0, 3.25);
        for center in 0..4 {
            field.deposit(center, mass(80.0));
        }
        assert_eq!(field.heights, [3.25; 4]);
        let before = field.total_mass();
        let mut grains = Vec::new();
        field.resize_to(
            Surface {
                rect: Rect {
                    width: 6.5,
                    ..field.surface.rect
                },
                ..field.surface
            },
            &mut grains,
        );
        field.relax(0.75);
        assert_eq!(field.heights, [3.25; 4]);
        assert!(!grains.is_empty());
        assert!(grains.iter().all(|grain| grain.pos[0] > 6.5));
        assert_eq!(
            before,
            field.total_mass() + grains.iter().map(|grain| grain.mass).sum::<Mass>()
        );
    }

    #[test]
    fn resizing_resamples_partial_columns_and_keeps_mass_when_it_fits() {
        let mut field = field(11.5, 40.0);
        field.write_mass(2, mass(12.1254));
        field.write_mass(5, mass(5.0039));
        let before = field.total_mass();
        let mut grains = Vec::new();
        for width in [21.5, 7.25, 12.0] {
            let resized = Surface {
                rect: Rect {
                    width,
                    ..field.surface.rect
                },
                ..field.surface
            };
            field.resize_to(resized, &mut grains);
            assert_eq!(field.total_mass(), before);
            assert!(grains.is_empty());
        }
        assert!(
            field.heights[..2]
                .iter()
                .all(|&height| height < field.heights[2])
        );
    }

    #[test]
    fn acceleration_shifts_snow_toward_the_trailing_side() {
        let mut field = field(80.0, 40.0);
        field.write_mass(20, mass(6.0));
        let before = field.total_mass();
        let moved = Surface {
            rect: Rect {
                x: 12.0,
                ..field.surface.rect
            },
            ..field.surface
        };
        let mut grains = Vec::new();
        field.move_to(moved, 0.0, &mut grains);
        for _ in 0..20 {
            field.slosh(DT);
        }
        let moment: Mass = field
            .mass
            .iter()
            .enumerate()
            .map(|(column, &stored)| column as Mass * stored)
            .sum();
        assert!(moment < before * 20 - before / 2);
        for _ in 0..240 {
            field.slosh(DT);
        }
        assert!(field.slosh_speed.abs() < 0.01);
        assert_eq!(field.total_mass(), before);
        assert!(grains.is_empty());
    }
}
