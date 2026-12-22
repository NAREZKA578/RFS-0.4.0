struct VertexInput
{
    float2 position;
    float2 tex_coord;
    float4 color;
};

struct VertexOutput
{
    float4 clip_position;
    float2 tex_coord;
    float4 color;
};

struct UIUniforms
{
    row_major float4x4 projection;
};

static const VertexOutput _44 = { 0.0f.xxxx, 0.0f.xx, 0.0f.xxxx };

cbuffer uniforms : register(b0)
{
    UIUniforms uniforms_1_m0 : packoffset(c0);
};

Texture2D<float4> ui_texture : register(t1);
SamplerState ui_sampler : register(s2);

static float4 gl_Position;
static float2 position;
static float2 tex_coord;
static float4 color;
static float2 tex_coord_1;
static float4 color_1;

struct SPIRV_Cross_Input
{
    float2 position : TEXCOORD0;
    float2 tex_coord : TEXCOORD1;
    float4 color : TEXCOORD2;
};

struct SPIRV_Cross_Output
{
    float2 tex_coord_1 : TEXCOORD0;
    float4 color_1 : TEXCOORD1;
    float4 gl_Position : SV_Position;
};

void vert_main()
{
    VertexOutput _output = _44;
    VertexInput _20 = { position, tex_coord, color };
    _output.clip_position = mul(float4(_20.position, 0.0f, 1.0f), uniforms_1_m0.projection);
    _output.tex_coord = _20.tex_coord;
    _output.color = _20.color;
    gl_Position = _output.clip_position;
    gl_Position.y = -gl_Position.y;
    tex_coord_1 = _output.tex_coord;
    color_1 = _output.color;
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    position = stage_input.position;
    tex_coord = stage_input.tex_coord;
    color = stage_input.color;
    vert_main();
    SPIRV_Cross_Output stage_output;
    stage_output.gl_Position = gl_Position;
    stage_output.tex_coord_1 = tex_coord_1;
    stage_output.color_1 = color_1;
    return stage_output;
}
