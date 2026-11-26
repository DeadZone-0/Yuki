override post_multiplied: bool;
override srgb: bool;

@group(0) @binding(0) var<uniform> pixels_to_clip: vec2f;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) offset: vec2f,
    @location(1) @interpolate(flat) opacity: f32,
    @location(2) @interpolate(flat) depth: f32,
}

@vertex
fn vertex(
    @builtin(vertex_index) index: u32,
    @location(0) pos: vec2f,
    @location(1) size: f32,
    @location(2) opacity: f32,
    @location(3) depth: f32,
) -> Vertex {
    let corner = array(vec2f(-1, -1), vec2f(1, -1), vec2f(-1, 1), vec2f(1, 1))[index];
    let position = (pos + corner * (size * 0.5)) * pixels_to_clip + vec2f(-1, 1);
    return Vertex(vec4f(position, 0, 1), corner, opacity, depth);
}

@fragment
fn fragment(in: Vertex) -> @location(0) vec4f {
    let alpha = in.opacity * (1.0 - smoothstep(mix(0.45, 0.15, in.depth), 1.0, length(in.offset)));
    return color(vec3f(1.0), alpha);
}

struct RectVertex {
    @builtin(position) position: vec4f,
    @location(0) local: vec2f,
    @location(1) u: f32,
    @location(2) @interpolate(flat) opacity: f32,
    @location(3) @interpolate(flat) snow_heights: vec2f,
    @location(4) @interpolate(flat) snow: u32,
}

@vertex
fn rect_vertex(
    @builtin(vertex_index) index: u32,
    @location(0) pos: vec2f,
    @location(1) size: vec2f,
    @location(2) opacity: f32,
    @location(3) snow_heights: vec2f,
    @location(4) snow_x: f32,
) -> RectVertex {
    let corner = array(vec2f(0, 0), vec2f(1, 0), vec2f(0, 1), vec2f(1, 1))[index];
    var offset = corner * size;
    if snow_x >= 0.0 {
        let height = max(snow_heights.x, snow_heights.y) + 2.0;
        offset.y = corner.y * height - (height - 1.0);
    }
    let position = (pos + offset) * pixels_to_clip + vec2f(-1, 1);
    return RectVertex(
        vec4f(position, 0, 1), vec2f(snow_x + offset.x, -offset.y),
        corner.x, opacity, snow_heights, select(0u, 1u, snow_x >= 0.0),
    );
}

@fragment
fn rect_fragment(in: RectVertex) -> @location(0) vec4f {
    let height = mix(in.snow_heights.x, in.snow_heights.y, in.u);
    let below_top = height - in.local.y;
    let feather = max(0.5 * fwidth(below_top), 0.1);
    if in.snow == 0u {
        return color(vec3f(1.0), in.opacity);
    }
    let alpha = smoothstep(-feather, feather, below_top)
        * smoothstep(-feather, feather, in.local.y)
        * smoothstep(0.0, 1.0, height);

    let cloud = noise(in.local * 0.23);
    let grain = noise(in.local * 1.35) - 0.5;
    let cap = smoothstep(0.0, 0.85, in.local.y / max(height, 1.0));
    let tint = mix(vec3f(0.71, 0.78, 0.86), vec3f(0.97, 0.985, 1.0), cap);
    let brightness = 0.91 + 0.13 * cloud + 0.14 * grain;
    if alpha <= 0.0 {
        discard;
    }
    return color(min(tint * brightness, vec3f(1.0)), alpha);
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

fn color(rgb: vec3f, alpha: f32) -> vec4f {
    var value = select(rgb * alpha, rgb, post_multiplied);
    if srgb {
        value = select(value / 12.92, pow((value + 0.055) / 1.055, vec3f(2.4)), value > vec3f(0.04045));
    }
    return vec4f(value, alpha);
}
