// Tone mapping: exposure, a chosen curve, then gamma.
//
// Deliberately vertex-less and sampler-less, like composite.wgsl: the three
// vertices come from @builtin(vertex_index), and the source is an integer
// textureLoad. A tone map is a per-pixel function, so there is nothing to
// filter.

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

// x = exposure, y = gamma, z = curve (0 linear, 1 Reinhard, 2 ACES, 3 filmic).
struct TonemapUniforms {
    params: vec4<f32>,
};

@group(0) @binding(0)
var source_texture: texture_2d<f32>;
@group(0) @binding(1)
var<uniform> tonemap: TonemapUniforms;

// Narkowicz's ACES fit: the curve every filmic-ish shader means by "ACES".
fn aces(x: vec3<f32>) -> vec3<f32> {
    return clamp(
        (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
}

fn reinhard(x: vec3<f32>) -> vec3<f32> {
    return x / (vec3<f32>(1.0) + x);
}

// Hable's Uncharted 2 curve, normalised so white stays white.
fn uncharted2(x: vec3<f32>) -> vec3<f32> {
    let a = 0.15;
    let b = 0.50;
    let c = 0.10;
    let d = 0.20;
    let e = 0.02;
    let f = 0.30;
    return ((x * (a * x + c * b) + d * e) / (x * (a * x + b) + d * f)) - e / f;
}

fn filmic(x: vec3<f32>) -> vec3<f32> {
    return uncharted2(x * 2.0) / uncharted2(vec3<f32>(11.2));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(source_texture));
    let coords = clamp(vec2<i32>(floor(in.clip.xy)), vec2<i32>(0), dims - vec2<i32>(1));
    let color = textureLoad(source_texture, coords, 0);

    let exposure = tonemap.params.x;
    let gamma = max(tonemap.params.y, 0.01);
    let curve = u32(tonemap.params.z);

    var mapped = color.rgb * exposure;
    if (curve == 1u) {
        mapped = reinhard(mapped);
    } else if (curve == 2u) {
        mapped = aces(mapped);
    } else if (curve == 3u) {
        mapped = filmic(mapped);
    }
    mapped = clamp(mapped, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(pow(mapped, vec3<f32>(1.0 / gamma)), color.a);
}
