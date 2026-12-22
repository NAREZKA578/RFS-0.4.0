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

static float4 gl_FragCoord;
static float2 tex_coord;
static float4 color;
static float4 _72;

struct SPIRV_Cross_Input
{
    float2 tex_coord : TEXCOORD0;
    float4 color : TEXCOORD1;
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _72 : SV_Target0;
};

void frag_main()
{
    VsOut _65 = { gl_FragCoord, tex_coord, color };
    _72 = float4(_65.color.xyz, _65.color.w * atlas.Sample(atlas_sampler, _65.tex_coord).x);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    tex_coord = stage_input.tex_coord;
    color = stage_input.color;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._72 = _72;
    return stage_output;
}
