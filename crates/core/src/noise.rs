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
    let sx = tx * tx * (3.0 - 2.0 * tx);
    let sy = ty * ty * (3.0 - 2.0 * ty);
    let dx = 6.0 * tx * (1.0 - tx) * mix(b - a, d - c, sy);
    let dy = 6.0 * ty * (1.0 - ty) * mix(c - a, d - b, sx);
    [dy, -dx]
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
