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
};

struct ItemUniforms
{
    row_major float4x4 view_projection;
    row_major float4x4 model;
};

struct FrameUniforms
{
    row_major float4x4 light_space[4];
    float4 grid;
    float4 planes;
    float4 splits;
    float4 ambient;
    uint4 control;
};

struct Light
{
    float3 position;
    float3 color;
    float intensity;
    float radius;
};

static const VertexOutput _278 = { 0.0f.xxxx, 0.0f.xxx, 0.0f.xxx, 0.0f.xxxx };

cbuffer item : register(b0)
{
    ItemUniforms item_1_m0 : packoffset(c0);
};

cbuffer frame : register(b1)
{
    FrameUniforms frame_1_m0 : packoffset(c0);
};

ByteAddressBuffer lights : register(t7);
ByteAddressBuffer cluster_indices : register(t8);
Texture2D<float4> shadow_map_0 : register(t2);
Texture2D<float4> shadow_map_1 : register(t3);
Texture2D<float4> shadow_map_2 : register(t4);
Texture2D<float4> shadow_map_3 : register(t5);
SamplerState shadow_sampler : register(s6);

static float4 gl_Position;
static float3 position;
static float3 normal;
static float4 tangent;
static float2 tex_coord;
static float4 color;
static float3 world_position;
static float3 world_normal;
static float4 color_1;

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
    float4 gl_Position : SV_Position;
};

void vert_main()
{
    VertexOutput _output = _278;
    VertexInput _253 = { position, normal, tangent, tex_coord, color };
    float4 _284 = mul(float4(_253.position, 1.0f), item_1_m0.model);
    _output.world_position = _284.xyz;
    _output.clip_position = mul(_284, item_1_m0.view_projection);
    _output.world_normal = normalize(mul(float4(_253.normal, 0.0f), item_1_m0.model).xyz);
    _output.color = _253.color;
    gl_Position = _output.clip_position;
    gl_Position.y = -gl_Position.y;
    world_position = _output.world_position;
    world_normal = _output.world_normal;
    color_1 = _output.color;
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
    return stage_output;
}
