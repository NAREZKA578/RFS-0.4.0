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
    float4 color;
};

struct Uniforms
{
    row_major float4x4 mvp;
    row_major float4x4 model;
    row_major float4x4 normal_matrix;
};

static const VertexOutput _47 = { 0.0f.xxxx, 0.0f.xxx, 0.0f.xxx, 0.0f.xx, 0.0f.xxxx };

cbuffer uniforms : register(b0)
{
    Uniforms uniforms_1_m0 : packoffset(c0);
};


static float4 gl_FragCoord;
static float3 world_position;
static float3 world_normal;
static float2 tex_coord;
static float4 color;
static float4 _104;

struct SPIRV_Cross_Input
{
    float3 world_position : TEXCOORD0;
    float3 world_normal : TEXCOORD1;
    float2 tex_coord : TEXCOORD2;
    float4 color : TEXCOORD3;
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _104 : SV_Target0;
};

void frag_main()
{
    VertexOutput _93 = { gl_FragCoord, world_position, world_normal, tex_coord, color };
    _104 = _93.color;
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    world_position = stage_input.world_position;
    world_normal = stage_input.world_normal;
    tex_coord = stage_input.tex_coord;
    color = stage_input.color;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._104 = _104;
    return stage_output;
}
