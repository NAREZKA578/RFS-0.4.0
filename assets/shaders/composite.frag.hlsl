struct VsOut
{
    float4 clip;
};

static const float2 _26[3] = { (-1.0f).xx, float2(3.0f, -1.0f), float2(-1.0f, 3.0f) };
static const VsOut _33 = { 0.0f.xxxx };

Texture2D<float4> source_texture : register(t0);

static float4 gl_FragCoord;
static float4 _54;

struct SPIRV_Cross_Input
{
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _54 : SV_Target0;
};

uint2 spvTextureSize(Texture2D<float4> Tex, uint Level, out uint Param)
{
    uint2 ret;
    Tex.GetDimensions(Level, ret.x, ret.y, Param);
    return ret;
}

void frag_main()
{
    VsOut _50 = { gl_FragCoord };
    uint _69_dummy_parameter;
    _54 = source_texture.Load(int3(clamp(int2(floor(_50.clip.xy)), int2(0, 0), int2(spvTextureSize(source_texture, 0u, _69_dummy_parameter)) - int2(1, 1)), 0));
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._54 = _54;
    return stage_output;
}
