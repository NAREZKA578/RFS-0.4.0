// UI geometry pipeline: untextured, vertex-coloured quads.
//
// The vertex layout carries UVs even though this shader uses them only as
// normalised quad coordinates, and a fourth attribute with the quad's SDF
// parameters. Rounded rectangles are drawn here with a signed-distance test
// instead of being approximated by square quads: `corner_radius` is real.
//
// A radius of zero takes the old path exactly - the colour is returned
// untouched - so every square panel keeps its crisp edges. A non-zero
// `params.w` means the quad is an outline of that thickness: the same SDF
// gives a ring instead of a filled shape.

struct UiUniforms {
    // Column-major 4x4, matching the std140 mat4x4<f32> layout below.
    projection: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> uniforms: UiUniforms;

struct VsIn {
    @location(0) position: vec2<f32>,
    @location(1) tex_coord: vec2<f32>,
    @location(2) color: vec4<f32>,
    // [half_width, half_height, corner_radius, outline_thickness].
    @location(3) params: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) color: vec4<f32>,
    // Position inside the quad in pixels, measured from its centre.
    @location(1) local: vec2<f32>,
    // Half extent of the quad in pixels.
    @location(2) half_size: vec2<f32>,
    @location(3) radius: f32,
    // Zero for a filled shape, positive for an outline.
    @location(4) thickness: f32,
};

// Distance from `p` to a rounded box centred at the origin.
fn sdf_box(p: vec2<f32>, half: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p) - (half - vec2<f32>(radius, radius));
    return length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    out.clip_position = uniforms.projection * vec4<f32>(in.position, 0.0, 1.0);
    out.color = in.color;
    out.half_size = in.params.xy;
    out.radius = in.params.z;
    out.thickness = in.params.w;
    out.local = (in.tex_coord - vec2<f32>(0.5, 0.5)) * in.params.xy * 2.0;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if in.radius <= 0.0 && in.thickness <= 0.0 {
        return in.color;
    }
    let outer = sdf_box(in.local, in.half_size, in.radius);
    if in.thickness <= 0.0 {
        // One pixel of antialiasing around the edge.
        let coverage = clamp(0.5 - outer, 0.0, 1.0);
        return vec4<f32>(in.color.rgb, in.color.a * coverage);
    }
    // The ring between the outer box and an inner one inset by the
    // thickness: inside the hole fades out, outside the edge fades in.
    let inner_half = max(in.half_size - vec2<f32>(in.thickness, in.thickness), vec2<f32>(0.0, 0.0));
    let inner_radius = max(in.radius - in.thickness, 0.0);
    let inner = sdf_box(in.local, inner_half, inner_radius);
    let coverage = clamp(0.5 - outer, 0.0, 1.0) * clamp(0.5 + inner, 0.0, 1.0);
    return vec4<f32>(in.color.rgb, in.color.a * coverage);
}
