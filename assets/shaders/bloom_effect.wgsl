// Single-pass bloom for the manager-level effect: threshold bright samples,
// small-kernel blur, additive composite.
//
// Bug #852 follow-up: this used to be the same file as the graph pass's
// separable two-pass chain. The two consumers want different algorithms - the
// effect records one render pass into one target, the graph slice records a
// horizontal pass into an intermediate and a vertical composite - so sharing
// one shader meant one of them always had a descriptor layout it did not
// declare. The manager effect keeps this one-pass contract; the graph pass
// owns `bloom.wgsl`.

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

struct BloomUniforms {
    // x = threshold, y = intensity, z = texel_w, w = texel_h
    params: vec4<f32>,
};

@group(0) @binding(0) var source_texture: texture_2d<f32>;
@group(0) @binding(1) var<uniform> bloom: BloomUniforms;

fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn bright_extract(c: vec3<f32>, threshold: f32) -> vec3<f32> {
    let luma = luminance(c);
    // Soft knee around threshold to avoid harsh cutoff.
    let knee = threshold * 0.5 + 1e-5;
    let soft = clamp((luma - threshold + knee) / (2.0 * knee), 0.0, 1.0);
    let contribution = max(luma - threshold, 0.0) / max(luma, 1e-5);
    let w = max(soft, contribution);
    return c * w;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(source_texture));
    let center = vec2<i32>(floor(in.clip.xy));
    let clamped_center = clamp(center, vec2<i32>(0), dims - vec2<i32>(1));
    let scene = textureLoad(source_texture, clamped_center, 0);

    let threshold = bloom.params.x;
    let intensity = bloom.params.y;
    // params.z/w are texel step in pixels (1.0,1.0 for 1:1).
    let step_x = max(i32(round(bloom.params.z)), 1);
    let step_y = max(i32(round(bloom.params.w)), 1);

    // 13-tap kernel: center + 12 samples in two rings. Integer textureLoad taps,
    // no sampler required.
    var bloom_sum = vec3<f32>(0.0);
    var weight_sum = 0.0;

    // Ring 0: center
    bloom_sum += bright_extract(scene.rgb, threshold) * 0.20;
    weight_sum += 0.20;

    // Ring 1: 4-neighborhood at 1*step
    var r1 = array<vec2<i32>, 4>(
        vec2<i32>(step_x, 0),
        vec2<i32>(-step_x, 0),
        vec2<i32>(0, step_y),
        vec2<i32>(0, -step_y),
    );
    for (var i = 0; i < 4; i = i + 1) {
        let c = clamp(center + r1[i], vec2<i32>(0), dims - vec2<i32>(1));
        let s = textureLoad(source_texture, c, 0).rgb;
        bloom_sum += bright_extract(s, threshold) * 0.12;
        weight_sum += 0.12;
    }

    // Ring 2: diagonals at 1*step
    var r2 = array<vec2<i32>, 4>(
        vec2<i32>(step_x, step_y),
        vec2<i32>(-step_x, step_y),
        vec2<i32>(step_x, -step_y),
        vec2<i32>(-step_x, -step_y),
    );
    for (var i = 0; i < 4; i = i + 1) {
        let c = clamp(center + r2[i], vec2<i32>(0), dims - vec2<i32>(1));
        let s = textureLoad(source_texture, c, 0).rgb;
        bloom_sum += bright_extract(s, threshold) * 0.09;
        weight_sum += 0.09;
    }

    // Ring 3: wider cross at 2*step
    let s2x = step_x * 2;
    let s2y = step_y * 2;
    var r3 = array<vec2<i32>, 4>(
        vec2<i32>(s2x, 0),
        vec2<i32>(-s2x, 0),
        vec2<i32>(0, s2y),
        vec2<i32>(0, -s2y),
    );
    for (var i = 0; i < 4; i = i + 1) {
        let c = clamp(center + r3[i], vec2<i32>(0), dims - vec2<i32>(1));
        let s = textureLoad(source_texture, c, 0).rgb;
        bloom_sum += bright_extract(s, threshold) * 0.04;
        weight_sum += 0.04;
    }

    let bloom_color = bloom_sum / max(weight_sum, 1e-5);
    let out_rgb = scene.rgb + bloom_color * intensity;
    return vec4<f32>(out_rgb, scene.a);
}
