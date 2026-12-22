// Motion blur: per-pixel velocity from depth reprojection, then a directional blur.
//
// Deliberately vertex-less and sampler-less, like composite.wgsl: the three
// vertices come from @builtin(vertex_index), the colour and the depth are
// integer textureLoad taps.
//
// The velocity is not invented: the world position is reconstructed from the
// depth buffer with this frame's inverse view-projection, and projected with
// the PREVIOUS frame's view-projection. The difference of the two screen
// positions is how far that surface moved on screen in one frame.

struct VsOut {
    @builtin(position) clip: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let p = pos[vid];
    var out: VsOut;
    out.clip = vec4<f32>(p, 0.0, 1.0);
    return out;
}

struct Uniforms {
    // Last frame's view-projection.
    prev_vp: mat4x4<f32>,
    // This frame's inverse view-projection.
    inv_vp: mat4x4<f32>,
    // x = intensity, y = max blur length in pixels, z and w unused.
    params: vec4<f32>,
};

@group(0) @binding(0)
var source_texture: texture_2d<f32>;
@group(0) @binding(1)
var depth_texture: texture_depth_2d;
@group(0) @binding(2)
var<uniform> uniforms: Uniforms;

const TAPS: u32 = 8u;

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(source_texture));
    let size = vec2<f32>(dims);
    let coords = clamp(vec2<i32>(floor(in.clip.xy)), vec2<i32>(0), dims - vec2<i32>(1));
    let center = textureLoad(source_texture, coords, 0);
    let depth = textureLoad(depth_texture, coords, 0);

    // Vulkan clip space: x right, y down, z 0 at the near plane.
    let uv = (vec2<f32>(coords) + vec2<f32>(0.5)) / size;
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, uv.y * 2.0 - 1.0);
    let world = uniforms.inv_vp * vec4<f32>(ndc, depth, 1.0);
    if (abs(world.w) < 1e-6) {
        return center;
    }
    let world_position = world.xyz / world.w;
    let previous = uniforms.prev_vp * vec4<f32>(world_position, 1.0);
    if (abs(previous.w) < 1e-6) {
        return center;
    }
    let previous_ndc = previous.xy / previous.w;
    let delta = previous_ndc - ndc;
    // NDC to pixels: half the extent per unit, y flipped back to framebuffer order.
    var offset = vec2<f32>(delta.x * size.x * 0.5, delta.y * size.y * 0.5) * uniforms.params.x;

    let max_length = uniforms.params.y;
    if (length(offset) > max_length) {
        offset = normalize(offset) * max_length;
    }
    if (length(offset) < 0.5) {
        return center;
    }

    var sum = center.rgb;
    for (var i = 1u; i <= TAPS; i = i + 1u) {
        let t = f32(i) / f32(TAPS);
        let tap = clamp(coords + vec2<i32>(round(-offset * t)), vec2<i32>(0), dims - vec2<i32>(1));
        sum += textureLoad(source_texture, tap, 0).rgb;
    }
    return vec4<f32>(sum / f32(TAPS + 1u), center.a);
}
