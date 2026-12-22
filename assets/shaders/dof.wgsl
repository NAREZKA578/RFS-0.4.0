// Depth of field: a circle-of-confusion spiral blur driven by the depth buffer.
//
// Deliberately vertex-less and sampler-less, like composite.wgsl: the three
// vertices come from @builtin(vertex_index), the colour and the depth are
// integer textureLoad taps. The blur radius is a per-pixel CoC, so the taps
// are the only filtering needed.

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

struct DofUniforms {
    // x = focus distance, y = focus range, z = blur radius in pixels.
    params: vec4<f32>,
    // x = near plane, y = far plane.
    planes: vec4<f32>,
};

@group(0) @binding(0)
var source_texture: texture_2d<f32>;
@group(0) @binding(1)
var depth_texture: texture_depth_2d;
@group(0) @binding(2)
var<uniform> dof: DofUniforms;

// Vulkan depth convention: the projection puts the near plane at 0 and the
// far plane at 1, so the inversion is this form (the same one the cluster and
// forward shaders document).
fn linear_depth(z: f32) -> f32 {
    let near = dof.planes.x;
    let far = dof.planes.y;
    return near * far / max(far - z * (far - near), 1e-4);
}

// 0 at the focal plane, 1 at (and past) the edge of the focus range.
fn circle_of_confusion(distance: f32) -> f32 {
    let focus = dof.params.x;
    let range = max(dof.params.y, 0.001);
    return clamp((abs(distance - focus) - range * 0.5) / range, 0.0, 1.0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(source_texture));
    let coords = clamp(vec2<i32>(floor(in.clip.xy)), vec2<i32>(0), dims - vec2<i32>(1));
    let center = textureLoad(source_texture, coords, 0);
    let center_depth = linear_depth(textureLoad(depth_texture, coords, 0));

    let coc = circle_of_confusion(center_depth);
    let radius = coc * dof.params.z;
    if (radius < 0.5) {
        return center;
    }

    // Twelve taps on a golden-angle spiral: evenly spread, deterministic, and
    // free of the banding a fixed ring pattern shows on a straight edge.
    var sum = center.rgb;
    var weight = 1.0;
    for (var i = 0u; i < 12u; i = i + 1u) {
        let angle = f32(i) * 2.399963;
        let r = sqrt(f32(i) + 0.5) / sqrt(12.0) * radius;
        let offset = vec2<i32>(i32(round(cos(angle) * r)), i32(round(sin(angle) * r)));
        let tap = clamp(coords + offset, vec2<i32>(0), dims - vec2<i32>(1));
        let tap_depth = linear_depth(textureLoad(depth_texture, tap, 0));
        // A nearer sample is in front of the centre: bleeding it in would
        // smear the foreground over the background. It is weighted down, not
        // removed, so the transition stays smooth.
        let w = select(1.0, 0.35, tap_depth < center_depth - dof.params.y);
        sum += textureLoad(source_texture, tap, 0).rgb * w;
        weight += w;
    }
    return vec4<f32>(sum / weight, center.a);
}
