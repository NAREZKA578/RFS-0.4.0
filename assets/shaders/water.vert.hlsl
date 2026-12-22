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

static float4 gl_Position;
static float3 position;
static float3 normal;
static float4 tangent;
static float2 tex_coord;
static float4 color;
static float3 world_position;
static float3 world_normal;
static float2 tex_coord_1;

struct SPIRV_Cross_Input
{
    float3 position : TEXCOORD0;
    float3 normal : TEXCOORD1;
    float4 tangent : TEXCOORD2;
    float2 tex_coord : TEXCOORD3;
    float4 color : TEXCOORD4;
};

struct SPIRV_Cross_Output
{
    float3 world_position : TEXCOORD0;
    float3 world_normal : TEXCOORD1;
    float2 tex_coord_1 : TEXCOORD2;
    float4 gl_Position : SV_Position;
};

void vert_main()
{
    VertexOutput _output = _77;
    VertexInput _44 = { position, normal, tangent, tex_coord, color };
    float _86 = uniforms_1_m0.time * uniforms_1_m0.wave_speed;
    float3 _120 = float3(_44.position.x, _44.position.y + ((sin((_44.position.x * uniforms_1_m0.wave_scale) + _86) * uniforms_1_m0.wave_height) + ((sin(((_44.position.z * uniforms_1_m0.wave_scale) * 1.7000000476837158203125f) - (_86 * 0.800000011920928955078125f)) * uniforms_1_m0.wave_height) * 0.60000002384185791015625f)), _44.position.z);
    _output.clip_position = mul(float4(_120, 1.0f), mul(uniforms_1_m0.model, uniforms_1_m0.view_proj));
    _output.world_position = mul(float4(_120, 1.0f), uniforms_1_m0.model).xyz;
    _output.world_normal = normalize(mul(float4(_44.normal, 0.0f), uniforms_1_m0.model).xyz);
    _output.tex_coord = _44.tex_coord;
    gl_Position = _output.clip_position;
    gl_Position.y = -gl_Position.y;
    world_position = _output.world_position;
    world_normal = _output.world_normal;
    tex_coord_1 = _output.tex_coord;
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    position = stage_input.position;
    normal = stage_input.normal;
    tangent = stage_input.tangent;
    tex_coord = stage_input.tex_coord;
    color = stage_input.color;
    vert_main();
    SPIRV_Cross_Output stage_output;
    stage_output.gl_Position = gl_Position;
    stage_output.world_position = world_position;
    stage_output.world_normal = world_normal;
    stage_output.tex_coord_1 = tex_coord_1;
    return stage_output;
}
