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
    if post_multiplied {
        return vec4f(vec3f(1.0), alpha);
    }

    var white = alpha;
    if srgb {
        white = select(alpha / 12.92, pow((alpha + 0.055) / 1.055, 2.4), alpha > 0.04045);
    }
    return vec4f(vec3f(white), alpha);
}
