struct VsOut
{
    float4 clip;
    float2 uv;
};

static const float2 _25[3] = { (-1.0f).xx, float2(3.0f, -1.0f), float2(-1.0f, 3.0f) };
static const VsOut _33 = { 0.0f.xxxx, 0.0f.xx };

static float4 gl_FragCoord;
static float2 uv;
static float4 _66;

struct SPIRV_Cross_Input
{
    float2 uv : TEXCOORD0;
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _66 : SV_Target0;
};

void frag_main()
{
    VsOut _59 = { gl_FragCoord, uv };
    if (distance(_59.uv, 0.5f.xx) < 0.300000011920928955078125f)
    {
        _66 = float4(1.0f, 0.0f, 0.0f, 1.0f);
        return;
    }
    _66 = float4(0.0f, _59.uv.y, 1.0f - _59.uv.y, 1.0f);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    uv = stage_input.uv;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._66 = _66;
    return stage_output;
}
