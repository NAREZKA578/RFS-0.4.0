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


static float4 gl_Position;
static float3 position;
static float3 normal;
static float4 tangent;
static float2 tex_coord;
static float4 color;
static float3 world_position;
static float3 world_normal;
static float2 tex_coord_1;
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
    float2 tex_coord_1 : TEXCOORD2;
    float4 color_1 : TEXCOORD3;
    float4 gl_Position : SV_Position;
};

void vert_main()
{
    VertexOutput _output = _47;
    VertexInput _15 = { position, normal, tangent, tex_coord, color };
    _output.clip_position = mul(float4(_15.position, 1.0f), uniforms_1_m0.mvp);
    _output.world_position = mul(float4(_15.position, 1.0f), uniforms_1_m0.model).xyz;
    _output.world_normal = normalize(mul(float4(_15.normal, 0.0f), uniforms_1_m0.normal_matrix).xyz);
    _output.tex_coord = _15.tex_coord;
    _output.color = _15.color;
    gl_Position = _output.clip_position;
    gl_Position.y = -gl_Position.y;
    world_position = _output.world_position;
    world_normal = _output.world_normal;
    tex_coord_1 = _output.tex_coord;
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
    stage_output.tex_coord_1 = tex_coord_1;
    stage_output.color_1 = color_1;
    return stage_output;
}
