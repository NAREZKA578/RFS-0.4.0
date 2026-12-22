// Separable two-pass bloom: bright extract + horizontal blur, then vertical
// blur and additive composite over the scene.
//
// Bug #852: this replaces the single-pass 13-tap kernel with the classic
// separable chain. Two 9-tap passes cost 18 taps instead of 13, but each of
// them is one-dimensional, so the blur reaches four texels in every direction
// instead of one, and the horizontal result is a real intermediate image the
// vertical pass reads. The old pass could not widen without paying N^2 taps.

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
    // x = threshold, y = intensity, z = 1/width, w = 1/height of the target.
    params: vec4<f32>,
    // x = stage: 0 = horizontal bright blur, 1 = vertical blur + composite.
    stage: vec4<f32>,
};

// Binding 0: for the horizontal pass the scene; for the vertical pass the
// horizontal intermediate.
@group(0) @binding(0) var source_texture: texture_2d<f32>;
@group(0) @binding(1) var<uniform> bloom: BloomUniforms;
// Binding 2: the composed scene, sampled only by the vertical pass to add the
// blurred light back over it. It is bound in both passes so one descriptor
// layout serves the pair.
@group(0) @binding(2) var scene_texture: texture_2d<f32>;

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

// One-dimensional Gaussian, normalised by the caller's weight sum.
fn gaussian(offset: f32, sigma: f32) -> f32 {
    return exp(-0.5 * (offset / sigma) * (offset / sigma));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let horizontal = bloom.stage.x < 0.5;
    let dims = vec2<i32>(textureDimensions(source_texture));
    // The horizontal pass renders into the half-resolution intermediate, so
    // one of its pixels covers two source texels: the source coordinate is
    // twice the fragment coordinate. The vertical pass renders at full
    // resolution and reads the half-resolution image, so its lookup
    // coordinate is halved. Sampling either image at the other's scale would
    // blur a region that is not under the pixel.
    let source_position = floor(in.clip.xy);
    var base = select(source_position * 0.5, source_position * 2.0, horizontal);
    let center = clamp(vec2<i32>(base), vec2<i32>(0), dims - vec2<i32>(1));
    let threshold = bloom.params.x;

    var sum = vec3<f32>(0.0);
    var weight_sum = 0.0;
    for (var i = -4; i <= 4; i = i + 1) {
        let weight = gaussian(f32(i), 2.0);
        let offset = select(vec2<i32>(0, i), vec2<i32>(i, 0), horizontal);
        let sample_pos = clamp(center + offset, vec2<i32>(0), dims - vec2<i32>(1));
        var sample = textureLoad(source_texture, sample_pos, 0).rgb;
        if (horizontal) {
            sample = bright_extract(sample, threshold);
        }
        sum += sample * weight;
        weight_sum += weight;
    }
    let blurred = sum / max(weight_sum, 1e-5);
    if (horizontal) {
        return vec4<f32>(blurred, 1.0);
    }

    let scene_dims = vec2<i32>(textureDimensions(scene_texture));
    let scene_pos = clamp(vec2<i32>(floor(in.clip.xy)), vec2<i32>(0), scene_dims - vec2<i32>(1));
    let scene = textureLoad(scene_texture, scene_pos, 0);
    return vec4<f32>(scene.rgb + blurred * bloom.params.y, scene.a);
}
