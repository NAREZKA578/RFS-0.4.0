struct VsOut
{
    float4 clip;
};

struct Uniforms
{
    row_major float4x4 prev_vp;
    row_major float4x4 inv_vp;
    float4 params;
};

static const float2 _36[3] = { (-1.0f).xx, float2(3.0f, -1.0f), float2(-1.0f, 3.0f) };
static const VsOut _43 = { 0.0f.xxxx };

cbuffer uniforms : register(b2)
{
    Uniforms uniforms_1_m0 : packoffset(c0);
};

Texture2D<float4> source_texture : register(t0);
Texture2D<float4> depth_texture : register(t1);

static float4 gl_Position;
static int gl_VertexIndex;
struct SPIRV_Cross_Input
{
    uint gl_VertexIndex : SV_VertexID;
};

struct SPIRV_Cross_Output
{
    float4 gl_Position : SV_Position;
};

void vert_main()
{
    VsOut _out = _43;
    _out.clip = float4(_36[uint(gl_VertexIndex)], 0.0f, 1.0f);
    gl_Position = _out.clip;
    gl_Position.y = -gl_Position.y;
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_VertexIndex = int(stage_input.gl_VertexIndex);
    vert_main();
    SPIRV_Cross_Output stage_output;
    stage_output.gl_Position = gl_Position;
    return stage_output;
}
