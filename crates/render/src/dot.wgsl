override post_multiplied: bool;
override srgb: bool;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) offset: vec2f,
}

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> Vertex {
    let corner = array(vec2f(-1, -1), vec2f(3, -1), vec2f(-1, 3))[index];
    return Vertex(vec4f(corner, 0, 1), corner);
}

@fragment
fn fragment(in: Vertex) -> @location(0) vec4f {
    let alpha = 1.0 - smoothstep(0.2, 1.0, length(in.offset));
    if post_multiplied {
        return vec4f(vec3f(1.0), alpha);
    }

    var white = alpha;
    if srgb {
        white = select(alpha / 12.92, pow((alpha + 0.055) / 1.055, 2.4), alpha > 0.04045);
    }
    return vec4f(vec3f(white), alpha);
}
