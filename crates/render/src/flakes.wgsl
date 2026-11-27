override post_multiplied: bool;
override srgb: bool;

@group(0) @binding(0) var<uniform> pixels_to_clip: vec2f;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) offset: vec2f,
    @location(1) @interpolate(flat) opacity: f32,
    @location(2) @interpolate(flat) depth: f32,
    @location(3) @interpolate(flat) powder: u32,
}

@vertex
fn vertex(
    @builtin(vertex_index) index: u32,
    @location(0) pos: vec2f,
    @location(1) size: f32,
    @location(2) opacity: f32,
    @location(3) depth: f32,
    @location(4) aspect: f32,
) -> Vertex {
    let corner = array(vec2f(-1, -1), vec2f(1, -1), vec2f(-1, 1), vec2f(1, 1))[index];
    let offset = corner * vec2f(1.0, aspect);
    let position = (pos + offset * (size * 0.5)) * pixels_to_clip + vec2f(-1, 1);
    return Vertex(vec4f(position, 0, 1), corner, opacity, depth, select(0u, 1u, aspect != 1.0));
}

@fragment
fn fragment(in: Vertex) -> @location(0) vec4f {
    if in.powder != 0u {
        let radius = length(in.offset);
        let alpha = in.opacity * (1.0 - smoothstep(0.66, 1.0, radius));
        if alpha <= 0.0 {
            discard;
        }
        let rim = smoothstep(0.45, 0.92, radius);
        let snow = mix(vec3f(0.99, 1.0, 1.0), vec3f(0.42, 0.60, 0.79), rim);
        return color(snow, alpha);
    }

    let alpha = in.opacity * (1.0 - smoothstep(mix(0.45, 0.15, in.depth), 1.0, length(in.offset)));
    return color(vec3f(1.0), alpha);
}

fn color(rgb: vec3f, alpha: f32) -> vec4f {
    var value = select(rgb * alpha, rgb, post_multiplied);
    if srgb {
        value = select(value / 12.92, pow((value + 0.055) / 1.055, vec3f(2.4)), value > vec3f(0.04045));
    }
    return vec4f(value, alpha);
}
