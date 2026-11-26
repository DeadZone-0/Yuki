pub const COLUMN_WIDTH: f32 = 2.0;

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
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
    max_height: f32,
}

impl Heightfield {
    pub(crate) fn new(surface: Surface) -> Self {
        let mut field = Self {
            surface,
            heights: Vec::new(),
            max_height: 0.0,
        };
        field.update(surface);
        field
    }

    pub(crate) fn update(&mut self, surface: Surface) {
        let count = (surface.rect.width / COLUMN_WIDTH).ceil().max(1.0) as usize;
        if count < self.heights.len() {
            self.heights.truncate(count);
            self.max_height = self.heights.iter().copied().fold(0.0, f32::max);
        } else {
            self.heights.resize(count, 0.0);
        }
        self.surface = surface;
    }

    pub fn surface(&self) -> Surface {
        self.surface
    }

    /// Column heights in logical pixels, left to right from the window origin.
    pub fn heights(&self) -> &[f32] {
        &self.heights
    }

    pub(crate) fn landing(&self, start: [f32; 2], end: [f32; 2]) -> Option<(f32, usize)> {
        let Rect { x, y, width, .. } = self.surface.rect;
        let min_x = start[0].min(end[0]) - x;
        let max_x = start[0].max(end[0]) - x;
        if max_x < 0.0 || min_x >= width || end[1] < y - self.max_height || start[1] > y {
            return None;
        }

        let first = (min_x / COLUMN_WIDTH) as usize;
        let last = ((max_x / COLUMN_WIDTH) as usize).min(self.heights.len() - 1);
        let dx = end[0] - start[0];
        let dy = end[1] - start[1];
        let mut hit = None;
        for column in first..=last {
            let top = y - self.heights[column];
            if top < start[1] || top > end[1] {
                continue;
            }
            let t = (top - start[1]) / dy;
            let local_x = start[0] - x + dx * t;
            let left = column as f32 * COLUMN_WIDTH;
            if local_x >= left
                && local_x < (left + COLUMN_WIDTH).min(width)
                && hit.is_none_or(|(best, _)| t < best)
            {
                hit = Some((t, column));
            }
        }
        hit
    }

    pub(crate) fn deposit(&mut self, column: usize, mass: f32) {
        let last = self.heights.len() - 1;
        let first_neighbor = column.saturating_sub(1);
        let last_neighbor = (column + 1).min(last);
        let center_weight = 1.0 - 0.25 * (last_neighbor - first_neighbor) as f32;
        for index in first_neighbor..=last_neighbor {
            let weight = if index == column { center_weight } else { 0.25 };
            let width = (self.surface.rect.width - index as f32 * COLUMN_WIDTH).min(COLUMN_WIDTH);
            self.heights[index] += mass * weight / width;
            self.max_height = self.max_height.max(self.heights[index]);
        }
    }
}
