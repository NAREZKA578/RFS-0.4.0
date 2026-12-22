struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) tex_coord: vec2<f32>,
    @location(4) color: vec4<f32>,
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) world_position: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) tex_coord: vec2<f32>,
};

struct WaterUniforms {
    view_proj: mat4x4<f32>,
    model: mat4x4<f32>,
    time: f32,
    wave_scale: f32,
    wave_speed: f32,
    wave_height: f32,
};

@group(0) @binding(0) var<uniform> uniforms: WaterUniforms;
@group(0) @binding(1) var reflection_texture: texture_2d<f32>;
// No separate refraction binding: this client renders one view of the scene,
// and the refraction is that same image. A second binding for the same
// texture was a null descriptor waiting to happen.
@group(0) @binding(3) var normal_map: texture_2d<f32>;

@vertex
fn vs_main(input: VertexInput) -> VertexOutput {
    var output: VertexOutput;

    // The waves.
    //
    // A water surface that does not move is a mirror, and the uniform carries
    // the time and the wave parameters for a reason: the surface is displaced
    // here, in the vertex stage, because the displacement has to happen before
    // the rasteriser decides where the fragments are.
    //
    // Two crossed sine waves. Not Gerstner — Gerstner moves the vertices
    // horizontally as well, which needs the surface's tangents to be
    // consistent with the displacement, and that is a bigger claim than this
    // shader has earned.
    let phase = uniforms.time * uniforms.wave_speed;
    let wave = sin(input.position.x * uniforms.wave_scale + phase) * uniforms.wave_height
             + sin(input.position.z * uniforms.wave_scale * 1.7 - phase * 0.8) * uniforms.wave_height * 0.6;
    let displaced = vec3<f32>(input.position.x, input.position.y + wave, input.position.z);

    output.clip_position = uniforms.view_proj * uniforms.model * vec4<f32>(displaced, 1.0);
    output.world_position = (uniforms.model * vec4<f32>(displaced, 1.0)).xyz;
    output.world_normal = normalize((uniforms.model * vec4<f32>(input.normal, 0.0)).xyz);
    output.tex_coord = input.tex_coord;
    return output;
}

fn clamp_texel(uv: vec2<f32>, dims: vec2<u32>) -> vec2<i32> {
    let max_coord = vec2<i32>(vec2<u32>(max(dims.x, 1u) - 1u, max(dims.y, 1u) - 1u));
    let coord = vec2<i32>(uv * vec2<f32>(dims));
    return clamp(coord, vec2<i32>(0, 0), max_coord);
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    // Bug #1017: clamp textureLoad coords to avoid WGSL OOB UB; unpack normal from [0,1] to [-1,1].
    let n_dims = textureDimensions(normal_map);
    let normal_sample = textureLoad(normal_map, clamp_texel(input.tex_coord, n_dims), 0).xyz;
    let normal_tangent = normal_sample * 2.0 - vec3<f32>(1.0, 1.0, 1.0);
    let perturbed_normal = normalize(input.world_normal + normal_tangent * 0.3);

    let refl_dims = textureDimensions(reflection_texture);
    let refr_dims = textureDimensions(reflection_texture);
    let reflection_color = textureLoad(reflection_texture, clamp_texel(input.tex_coord, refl_dims), 0).rgb;
    let refraction_color = textureLoad(reflection_texture, clamp_texel(input.tex_coord, refr_dims), 0).rgb;

    let fresnel = pow(1.0 - max(dot(perturbed_normal, vec3<f32>(0.0, 1.0, 0.0)), 0.0), 3.0);
    let color = mix(refraction_color, reflection_color, fresnel);

    return vec4<f32>(color, 0.85);
}
