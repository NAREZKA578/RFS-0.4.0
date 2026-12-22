struct VsOut
{
    float4 clip;
};

struct TonemapUniforms
{
    float4 params;
};

static const float2 _103[3] = { (-1.0f).xx, float2(3.0f, -1.0f), float2(-1.0f, 3.0f) };
static const VsOut _108 = { 0.0f.xxxx };

cbuffer tonemap : register(b1)
{
    TonemapUniforms tonemap_1_m0 : packoffset(c0);
};

Texture2D<float4> source_texture : register(t0);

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
    VsOut _out = _108;
    _out.clip = float4(_103[uint(gl_VertexIndex)], 0.0f, 1.0f);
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
