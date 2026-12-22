struct UiUniforms
{
    row_major float4x4 projection;
};

struct VsOut
{
    float4 clip_position;
    float2 tex_coord;
    float4 color;
};

static const VsOut _42 = { 0.0f.xxxx, 0.0f.xx, 0.0f.xxxx };

cbuffer uniforms : register(b0)
{
    UiUniforms uniforms_1_m0 : packoffset(c0);
};

Texture2D<float4> atlas : register(t1);
SamplerState atlas_sampler : register(s2);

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
    VsOut _out = _42;
    _out.clip_position = mul(float4(position, 0.0f, 1.0f), uniforms_1_m0.projection);
    _out.tex_coord = tex_coord;
    _out.color = color;
    gl_Position = _out.clip_position;
    gl_Position.y = -gl_Position.y;
    tex_coord_1 = _out.tex_coord;
    color_1 = _out.color;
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
