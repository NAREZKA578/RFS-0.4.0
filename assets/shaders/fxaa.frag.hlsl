struct VsOut
{
    float4 clip;
};

static const float2 _58[3] = { (-1.0f).xx, float2(3.0f, -1.0f), float2(-1.0f, 3.0f) };
static const VsOut _65 = { 0.0f.xxxx };

Texture2D<float4> source_texture : register(t0);

static float4 gl_FragCoord;
static float4 _86;

struct SPIRV_Cross_Input
{
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _86 : SV_Target0;
};

uint2 spvTextureSize(Texture2D<float4> Tex, uint Level, out uint Param)
{
    uint2 ret;
    Tex.GetDimensions(Level, ret.x, ret.y, Param);
    return ret;
}

float luminance(float3 c)
{
    return dot(c, float3(0.2989999949932098388671875f, 0.58700001239776611328125f, 0.114000000059604644775390625f));
}

float3 fetch(int2 center, int2 offset, int2 dims)
{
    return source_texture.Load(int3(clamp(center + offset, int2(0, 0), dims - int2(1, 1)), 0)).xyz;
}

void frag_main()
{
    float3 blended = 0.0f.xxx;
    VsOut _82 = { gl_FragCoord };
    uint _101_dummy_parameter;
    int2 _102 = int2(spvTextureSize(source_texture, 0u, _101_dummy_parameter));
    int2 _108 = clamp(int2(floor(_82.clip.xy)), int2(0, 0), _102 - int2(1, 1));
    float4 _109 = source_texture.Load(int3(_108, 0));
    float _111 = luminance(_109.xyz);
    float _113 = luminance(fetch(_108, int2(0, -1), _102));
    float _115 = luminance(fetch(_108, int2(0, 1), _102));
    float _117 = luminance(fetch(_108, int2(1, 0), _102));
    float _119 = luminance(fetch(_108, int2(-1, 0), _102));
    float _123 = min(_111, min(min(_113, _115), min(_117, _119)));
    float _127 = max(_111, max(max(_113, _115), max(_117, _119)));
    if ((_127 - _123) < max(0.083300001919269561767578125f, _127 * 0.16599999368190765380859375f))
    {
        _86 = _109;
        return;
    }
    if (abs(_117 - _119) > abs(_113 - _115))
    {
        blended = ((fetch(_108, int2(-1, 0), _102) * 0.25f) + (_109.xyz * 0.5f)) + (fetch(_108, int2(1, 0), _102) * 0.25f);
    }
    else
    {
        blended = ((fetch(_108, int2(0, -1), _102) * 0.25f) + (_109.xyz * 0.5f)) + (fetch(_108, int2(0, 1), _102) * 0.25f);
    }
    float _160 = luminance(blended);
    if ((_160 < _123) || (_160 > _127))
    {
        _86 = _109;
        return;
    }
    _86 = float4(blended, _109.w);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._86 = _86;
    return stage_output;
}
