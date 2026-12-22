struct VsOut
{
    float4 clip;
    float2 uv;
};

static const float2 _25[3] = { (-1.0f).xx, float2(3.0f, -1.0f), float2(-1.0f, 3.0f) };
static const VsOut _33 = { 0.0f.xxxx, 0.0f.xx };

static float4 gl_Position;
static int gl_VertexIndex;
static float2 uv;

struct SPIRV_Cross_Input
{
    uint gl_VertexIndex : SV_VertexID;
};

struct SPIRV_Cross_Output
{
    float2 uv : TEXCOORD0;
    float4 gl_Position : SV_Position;
};

void vert_main()
{
    VsOut _out = _33;
    _out.clip = float4(_25[uint(gl_VertexIndex)], 0.0f, 1.0f);
    _out.uv = float2((_25[uint(gl_VertexIndex)].x * 0.5f) + 0.5f, 0.5f - (_25[uint(gl_VertexIndex)].y * 0.5f));
    gl_Position = _out.clip;
    gl_Position.y = -gl_Position.y;
    uv = _out.uv;
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_VertexIndex = int(stage_input.gl_VertexIndex);
    vert_main();
    SPIRV_Cross_Output stage_output;
    stage_output.gl_Position = gl_Position;
    stage_output.uv = uv;
    return stage_output;
}
