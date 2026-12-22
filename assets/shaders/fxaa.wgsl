// FXAA-style edge smoothing: the directed 3-tap core of the algorithm.
//
// Deliberately vertex-less and sampler-less, like composite.wgsl: the three
// vertices come from @builtin(vertex_index), and every tap is an integer
// textureLoad. FXAA only ever needs neighbours at whole texels, so a sampler
// would be one more object to own for no filtering gain.
//
// What this is, precisely: the edge-contrast gate and the edge-direction
// choice of FXAA, followed by a 3-tap blend ACROSS the edge. It is not the
// full FXAA 3.11 search loop (which walks along the edge to find its ends);
// that loop buys a slightly cleaner blend on long edges and costs a
// data-dependent loop per pixel. The core already removes the staircase this
// pass exists for, and every step of it is deterministic and testable.

struct VsOut {
    @builtin(position) clip: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    // One oversized triangle covering the whole viewport.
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

@group(0) @binding(0) var source_texture: texture_2d<f32>;

// The reference FXAA "quality" thresholds, in luma units (0..1): an edge is
// worth smoothing only when the local contrast clears both an absolute floor
// (so a uniform surface is never touched) and a relative share of the
// brightest neighbour (so a dark scene does not get smeared).
const EDGE_THRESHOLD: f32 = 0.166;
const EDGE_THRESHOLD_MIN: f32 = 0.0833;

fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.299, 0.587, 0.114));
}

fn fetch(center: vec2<i32>, offset: vec2<i32>, dims: vec2<i32>) -> vec3<f32> {
    let c = clamp(center + offset, vec2<i32>(0), dims - vec2<i32>(1));
    return textureLoad(source_texture, c, 0).rgb;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(source_texture));
    let center = clamp(vec2<i32>(floor(in.clip.xy)), vec2<i32>(0), dims - vec2<i32>(1));
    let center_color = textureLoad(source_texture, center, 0);
    let luma_m = luminance(center_color.rgb);

    let luma_n = luminance(fetch(center, vec2<i32>(0, -1), dims));
    let luma_s = luminance(fetch(center, vec2<i32>(0, 1), dims));
    let luma_e = luminance(fetch(center, vec2<i32>(1, 0), dims));
    let luma_w = luminance(fetch(center, vec2<i32>(-1, 0), dims));

    let luma_min = min(luma_m, min(min(luma_n, luma_s), min(luma_e, luma_w)));
    let luma_max = max(luma_m, max(max(luma_n, luma_s), max(luma_e, luma_w)));

    // A flat area or a faint gradient: nothing to smooth, and the early exit
    // is what keeps every non-edge pixel bit-identical to the input.
    if (luma_max - luma_min) < max(EDGE_THRESHOLD_MIN, luma_max * EDGE_THRESHOLD) {
        return center_color;
    }

    // Which way does the edge run? The stronger neighbour difference names
    // the axis ACROSS which the edge changes; the blend then runs along it.
    let horizontal = abs(luma_e - luma_w) > abs(luma_n - luma_s);
    var blended: vec3<f32>;
    if horizontal {
        // A vertical edge: average left and right, weighted towards the
        // centre so the blend stays a smoothing, not a smear.
        blended = 0.25 * fetch(center, vec2<i32>(-1, 0), dims)
            + 0.5 * center_color.rgb
            + 0.25 * fetch(center, vec2<i32>(1, 0), dims);
    } else {
        blended = 0.25 * fetch(center, vec2<i32>(0, -1), dims)
            + 0.5 * center_color.rgb
            + 0.25 * fetch(center, vec2<i32>(0, 1), dims);
    }

    // Never let the smoothing overshoot the local luma range: a blend that
    // leaves it is a halo, and the untouched centre is the honest answer.
    let luma_b = luminance(blended);
    if (luma_b < luma_min || luma_b > luma_max) {
        return center_color;
    }
    return vec4<f32>(blended, center_color.a);
}
