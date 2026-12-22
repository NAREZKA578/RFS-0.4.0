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

static float4 gl_FragCoord;
static float2 tex_coord;
static float4 color;
static float4 _77;

struct SPIRV_Cross_Input
{
    float2 tex_coord : TEXCOORD0;
    float4 color : TEXCOORD1;
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _77 : SV_Target0;
};

void frag_main()
{
    VertexOutput _70 = { gl_FragCoord, tex_coord, color };
    _77 = _70.color * ui_texture.Sample(ui_sampler, _70.tex_coord);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    tex_coord = stage_input.tex_coord;
    color = stage_input.color;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._77 = _77;
    return stage_output;
}
