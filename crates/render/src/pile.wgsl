@group(1) @binding(0) var<storage, read> pile_heights: array<f32>;

struct PileVertex {
    @builtin(position) position: vec4f,
    @location(0) local: vec2f,
    @location(1) @interpolate(flat) width: f32,
    @location(2) @interpolate(flat) column_width: f32,
    @location(3) @interpolate(flat) samples: vec2u,
    @location(4) @interpolate(flat) seed: u32,
    @location(5) @interpolate(flat) sparkle_time: f32,
}

@vertex
fn pile_vertex(
    @builtin(vertex_index) index: u32,
    @location(0) origin: vec2f,
    @location(1) size: vec2f,
    @location(2) column_width: f32,
    @location(3) samples: vec2u,
    @location(4) seed: u32,
    @location(5) sparkle_time: f32,
    @location(6) clip_x: vec2f,
) -> PileVertex {
    let corner = array(vec2f(0, 0), vec2f(1, 0), vec2f(0, 1), vec2f(1, 1))[index];
    let left = select(clip_x.x, -2.0, clip_x.x == 0.0);
    let right = select(clip_x.y, size.x + 2.0, clip_x.y == size.x);
    let local = mix(vec2f(left, size.y + 2.0), vec2f(right, -2.0), corner);
    let position = (origin + vec2f(local.x, -local.y)) * pixels_to_clip + vec2f(-1, 1);
    return PileVertex(vec4f(position, 0, 1), local, size.x, column_width, samples, seed, sparkle_time);
}

fn tangent(before: f32, after: f32) -> f32 {
    return select(0.0, sign(before) * min(abs(before), abs(after)), before * after > 0.0);
}

fn pile_height(in: PileVertex) -> f32 {
    let x = clamp(in.local.x, 0.0, in.width);
    let last = in.samples.y - 1u;
    let col = min(u32(x / in.column_width), last - 1u);
    let left = f32(col) * in.column_width;
    let span = min(in.column_width, in.width - left);
    let t = clamp((x - left) / span, 0.0, 1.0);
    let offset = in.samples.x;
    let h0 = pile_heights[offset + u32(max(i32(col) - 1, 0))];
    let h1 = pile_heights[offset + col];
    let h2 = pile_heights[offset + col + 1u];
    let h3 = pile_heights[offset + min(col + 2u, last)];
    let delta = h2 - h1;
    // Match tangents across joins without overshooting the neighboring heights.
    let next_span = min(in.column_width, in.width - left - span);
    let m1 = tangent(h1 - h0, delta * in.column_width / span) * span / in.column_width;
    let m2 = tangent(delta, (h3 - h2) * span / max(next_span, 0.0001));
    return mix(h1, h2, t * t * (3.0 - 2.0 * t)) + t * (1.0 - t) * mix(m1, -m2, t);
}

@fragment
fn pile_fragment(in: PileVertex) -> @location(0) vec4f {
    let height = pile_height(in);
    let below_top = height - in.local.y;
    let top_feather = max(0.5 * fwidth(below_top), 0.3);
    let base_feather = max(0.5 * fwidth(in.local.y), 0.25);
    let side_feather = max(0.5 * fwidth(in.local.x), 0.25);
    let side = min(in.local.x, in.width - in.local.x);
    let slope = dpdx(height) / max(abs(dpdx(in.local.x)), 0.01);
    let alpha = smoothstep(-top_feather, top_feather, below_top)
        * smoothstep(-base_feather, base_feather, in.local.y)
        * smoothstep(-side_feather, side_feather, side)
        * smoothstep(0.0, 1.0, height);
    if alpha <= 0.0 {
        discard;
    }

    let local = in.local + vec2f(53.0 * f32(in.seed), 0.0);
    let grain = noise(local * 1.35) - 0.5;
    let cloud = noise(local * 0.23) - 0.5;
    let cap = smoothstep(0.0, 0.90, in.local.y / max(height, 1.0));
    let tint = mix(vec3f(0.80, 0.86, 0.93), vec3f(0.98, 0.99, 1.0), cap);
    let shadow = 0.10 * (1.0 - smoothstep(0.0, 3.5, in.local.y));
    let light = clamp(-slope, -0.7, 0.7) * cap;
    let brightness = 0.96 - shadow + 0.10 * cloud + 0.07 * grain + 0.08 * light;
    var snow = min(tint * brightness, vec3f(1.0));
    if in.sparkle_time >= 0.0 {
        let flash = sparkle(in, below_top) * smoothstep(2.0, 5.0, height);
        snow = mix(snow, vec3f(1.0), flash);
    }
    return color(snow, alpha);
}

fn sparkle(in: PileVertex, below_top: f32) -> f32 {
    let span = in.column_width * 4.0;
    let column = i32(floor(in.local.x / span));
    let seed = i32(in.seed);
    let time = in.sparkle_time * 0.625 + hash(vec2i(column, seed));
    let tick = i32(floor(time)) % 40;
    if hash(vec2i(column + seed * 607, tick)) > 0.30 {
        return 0.0;
    }
    let x = mix(1.3, span - 1.3, hash(vec2i(tick + seed * 17, column)));
    let offset = vec2f(in.local.x - f32(column) * span - x, below_top - 1.8);
    let spot = 1.0 - smoothstep(0.25, 1.15, length(offset));
    let pulse = 1.0 - smoothstep(0.0, 0.12, abs(fract(time) - 0.5));
    return 0.88 * spot * pulse;
}

fn noise(position: vec2f) -> f32 {
    let cell = vec2i(floor(position));
    let f = fract(position);
    let t = f * f * (3.0 - 2.0 * f);
    return mix(
        mix(hash(cell), hash(cell + vec2i(1, 0)), t.x),
        mix(hash(cell + vec2i(0, 1)), hash(cell + vec2i(1, 1)), t.x),
        t.y,
    );
}

fn hash(cell: vec2i) -> f32 {
    let xy = bitcast<vec2u>(cell);
    var bits = xy.x * 0x9e3779b1u ^ xy.y * 0x85ebca77u;
    bits = (bits ^ (bits >> 16u)) * 0x7feb352du;
    bits = (bits ^ (bits >> 15u)) * 0x846ca68bu;
    return f32((bits ^ (bits >> 16u)) >> 8u) / 16777216.0;
}
