// The curl of a scalar noise field is perpendicular to its gradient.
pub(crate) fn curl(x: f32, y: f32, seed: u32) -> [f32; 2] {
    let (left, top) = (x.floor(), y.floor());
    let (tx, ty) = (x - left, y - top);
    let (left, top) = (left as i32, top as i32);
    let (right, bottom) = (left.wrapping_add(1), top.wrapping_add(1));

    let a = value(left, top, seed);
    let b = value(right, top, seed);
    let c = value(left, bottom, seed);
    let d = value(right, bottom, seed);
    let dx = fade_slope(tx) * mix(b - a, d - c, fade(ty));
    let dy = fade_slope(ty) * mix(c - a, d - b, fade(tx));
    [dy, -dx]
}

pub(crate) fn drift(t: f32, seed: u32) -> f32 {
    let cell = t.floor();
    let index = cell as i32;
    let a = value(index, 0, seed);
    let b = value(index.wrapping_add(1), 0, seed);
    2.0 * mix(a, b, fade(t - cell)) - 1.0
}

fn fade(t: f32) -> f32 {
    t * t * t * (t * (6.0 * t - 15.0) + 10.0)
}

fn fade_slope(t: f32) -> f32 {
    let edge = t * (1.0 - t);
    30.0 * edge * edge
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn value(x: i32, y: i32, seed: u32) -> f32 {
    let mut hash =
        seed ^ (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca77);
    hash = (hash ^ (hash >> 16)).wrapping_mul(0x7feb_352d);
    hash = (hash ^ (hash >> 15)).wrapping_mul(0x846c_a68b);
    hash ^= hash >> 16;
    (hash >> 8) as f32 * (1.0 / 16_777_216.0)
}
