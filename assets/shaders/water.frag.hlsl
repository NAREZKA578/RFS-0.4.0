struct VertexInput
{
    float3 position;
    float3 normal;
    float4 tangent;
    float2 tex_coord;
    float4 color;
};

struct VertexOutput
{
    float4 clip_position;
    float3 world_position;
    float3 world_normal;
    float2 tex_coord;
};

struct WaterUniforms
{
    row_major float4x4 view_proj;
    row_major float4x4 model;
    float time;
    float wave_scale;
    float wave_speed;
    float wave_height;
};

static const VertexOutput _77 = { 0.0f.xxxx, 0.0f.xxx, 0.0f.xxx, 0.0f.xx };

cbuffer uniforms : register(b0)
{
    WaterUniforms uniforms_1_m0 : packoffset(c0);
};

Texture2D<float4> reflection_texture : register(t1);
Texture2D<float4> normal_map : register(t3);

static float4 gl_FragCoord;
static float3 world_position;
static float3 world_normal;
static float2 tex_coord;
static float4 _168;

struct SPIRV_Cross_Input
{
    float3 world_position : TEXCOORD0;
    float3 world_normal : TEXCOORD1;
    float2 tex_coord : TEXCOORD2;
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _168 : SV_Target0;
};

uint2 spvTextureSize(Texture2D<float4> Tex, uint Level, out uint Param)
{
    uint2 ret;
    Tex.GetDimensions(Level, ret.x, ret.y, Param);
    return ret;
}

int2 clamp_texel(float2 uv, uint2 dims)
{
    return clamp(int2(uv * float2(dims)), int2(0, 0), int2(uint2(max(dims.x, 1u) - 1u, max(dims.y, 1u) - 1u)));
}

void frag_main()
{
    VertexOutput _159 = { gl_FragCoord, world_position, world_normal, tex_coord };
    uint _179_dummy_parameter;
    uint _190_dummy_parameter;
    uint _191_dummy_parameter;
    _168 = float4(lerp(reflection_texture.Load(int3(clamp_texel(_159.tex_coord, spvTextureSize(reflection_texture, 0u, _191_dummy_parameter)), 0)).xyz, reflection_texture.Load(int3(clamp_texel(_159.tex_coord, spvTextureSize(reflection_texture, 0u, _190_dummy_parameter)), 0)).xyz, pow(1.0f - max(dot(normalize(_159.world_normal + (((normal_map.Load(int3(clamp_texel(_159.tex_coord, spvTextureSize(normal_map, 0u, _179_dummy_parameter)), 0)).xyz * 2.0f) - 1.0f.xxx) * 0.300000011920928955078125f)), float3(0.0f, 1.0f, 0.0f)), 0.0f), 3.0f).xxx), 0.85000002384185791015625f);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    world_position = stage_input.world_position;
    world_normal = stage_input.world_normal;
    tex_coord = stage_input.tex_coord;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._168 = _168;
    return stage_output;
}
