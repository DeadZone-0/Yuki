override post_multiplied: bool;
override srgb: bool;

@group(0) @binding(0) var<uniform> pixels_to_clip: vec2f;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) offset: vec2f,
    @location(1) @interpolate(flat) opacity: f32,
    @location(2) @interpolate(flat) depth: f32,
    @location(3) @interpolate(flat) style: u32,
}

@vertex
fn vertex(
    @builtin(vertex_index) index: u32,
    @location(0) pos: vec2f,
    @location(1) size: f32,
    @location(2) opacity: f32,
    @location(3) depth: f32,
    @location(4) aspect: f32,
    @location(5) style: u32,
) -> Vertex {
    let corner = array(vec2f(-1, -1), vec2f(1, -1), vec2f(-1, 1), vec2f(1, 1))[index];
    let local = corner * select(1.0, 1.14, style >= 2u);
    let offset = local * vec2f(1.0, aspect);
    let position = (pos + offset * (size * 0.5)) * pixels_to_clip + vec2f(-1, 1);
    return Vertex(vec4f(position, 0, 1), local, opacity, depth, style);
}

@fragment
fn fragment(in: Vertex) -> @location(0) vec4f {
    if in.style >= 2u {
        return snowball(in.offset, in.style);
    }
    if in.style == 1u {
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

fn snowball(pos: vec2f, style: u32) -> vec4f {
    let shape = pos * vec2f(1.04, 1.11) + vec2f(0.025, 0.0);
    let lumps = noise(shape * 2.9 + vec2f(7.0, 3.0)) - 0.5;
    let grit = noise(shape * 9.0) - 0.5;
    let radius = length(shape) + 0.20 * lumps + 0.07 * grit;
    let edge = max(0.5 * fwidth(radius), 0.035);
    let alpha = 1.0 - smoothstep(0.94 - edge, 0.94 + edge, radius);
    if alpha <= 0.0 {
        discard;
    }
    let normal = vec3f(shape, sqrt(max(0.0, 1.0 - radius * radius)));
    let light = clamp(dot(normal, vec3f(-0.38, -0.42, 0.84)), 0.0, 1.0);
    let grain = 0.12 * grit + 0.09 * lumps;
    var snow = mix(vec3f(0.56, 0.70, 0.85), vec3f(1.0), light) + grain;
    if style == 4u {
        let eyes = 1.0 - smoothstep(0.10, 0.18, length(vec2f(abs(pos.x) - 0.30, pos.y + 0.23)));
        let nose = 1.0 - smoothstep(0.06, 0.16, length((pos - vec2f(0.05, 0.12)) * vec2f(0.65, 1.0)));
        snow = mix(snow, vec3f(0.10, 0.14, 0.19), eyes);
        snow = mix(snow, vec3f(0.92, 0.42, 0.12), nose);
    } else if style == 3u {
        let buttons = 1.0 - smoothstep(0.11, 0.18, length(vec2f(pos.x, abs(pos.y) - 0.24)));
        snow = mix(snow, vec3f(0.15, 0.20, 0.27), buttons);
    }
    return color(clamp(snow, vec3f(0.0), vec3f(1.0)), alpha);
}

fn color(rgb: vec3f, alpha: f32) -> vec4f {
    var value = select(rgb * alpha, rgb, post_multiplied);
    if srgb {
        value = select(value / 12.92, pow((value + 0.055) / 1.055, vec3f(2.4)), value > vec3f(0.04045));
    }
    return vec4f(value, alpha);
}
