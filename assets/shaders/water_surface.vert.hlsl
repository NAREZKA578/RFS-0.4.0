struct Uniforms
{
    row_major float4x4 mvp;
    float4 light_dir;
    float4 light_color;
    float4 ambient;
    row_major float4x4 model;
    float4 camera_position;
    float4 sun_direction;
    float4 water_params;
    float4 fog_color;
    float4 sky_color;
    float4 deep_color;
    float4 shallow_color;
    float4 water_extra;
    float4 wave0;
    float4 wave1;
    float4 wave2;
    float4 wave3;
    float4 wave_speeds;
    float4 sky_right;
    float4 sky_up;
    float4 sky_forward;
    float4 focus_position;
    float4 effect_params;
};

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
    float4 color;
    float2 wave_position;
};

struct Tangents
{
    float3 tx;
    float3 tz;
};

static const Tangents _278 = { 0.0f.xxx, 0.0f.xxx };
static const VertexOutput _356 = { 0.0f.xxxx, 0.0f.xxx, 0.0f.xxx, 0.0f.xxxx, 0.0f.xx };

cbuffer uniforms : register(b0)
{
    Uniforms uniforms_1_m0 : packoffset(c0);
};

Texture2D<float4> foam_texture : register(t1);
SamplerState water_sampler : register(s2);

static float4 gl_Position;
static float3 position;
static float3 normal;
static float4 tangent;
static float2 tex_coord;
static float4 color;
static float3 world_position;
static float3 world_normal;
static float4 color_1;
static float2 wave_position;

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
    float4 color_1 : TEXCOORD2;
    float2 wave_position : TEXCOORD3;
    float4 gl_Position : SV_Position;
};

void vert_main()
{
    VertexOutput _output = _356;
    float3 n = 0.0f.xxx;
    VertexInput _326 = { position, normal, tangent, tex_coord, color };
    _output.clip_position = mul(float4(_326.position, 1.0f), uniforms_1_m0.mvp);
    _output.world_position = mul(float4(_326.position, 1.0f), uniforms_1_m0.model).xyz;
    n = _326.normal;
    if (dot(n, n) < 9.9999999600419720025001879548654e-13f)
    {
        n = float3(0.0f, 1.0f, 0.0f);
    }
    _output.world_normal = normalize(n);
    _output.color = _326.color;
    _output.wave_position = _326.tex_coord;
    gl_Position = _output.clip_position;
    gl_Position.y = -gl_Position.y;
    world_position = _output.world_position;
    world_normal = _output.world_normal;
    color_1 = _output.color;
    wave_position = _output.wave_position;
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
    stage_output.color_1 = color_1;
    stage_output.wave_position = wave_position;
    return stage_output;
}
