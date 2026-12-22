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

static float4 gl_FragCoord;
static float4 _64;

struct SPIRV_Cross_Input
{
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _64 : SV_Target0;
};

uint2 spvTextureSize(Texture2D<float4> Tex, uint Level, out uint Param)
{
    uint2 ret;
    Tex.GetDimensions(Level, ret.x, ret.y, Param);
    return ret;
}

void frag_main()
{
    float2 offset = 0.0f.xx;
    float3 sum = 0.0f.xxx;
    uint i = 1u;
    VsOut _60 = { gl_FragCoord };
    uint _92_dummy_parameter;
    int2 _93 = int2(spvTextureSize(source_texture, 0u, _92_dummy_parameter));
    float2 _94 = float2(_93);
    int2 _100 = clamp(int2(floor(_60.clip.xy)), int2(0, 0), _93 - int2(1, 1));
    float4 _101 = source_texture.Load(int3(_100, 0));
    float2 _106 = (float2(_100) + 0.5f.xx) / _94;
    float2 _113 = float2((_106.x * 2.0f) - 1.0f, (_106.y * 2.0f) - 1.0f);
    float4 _118 = mul(float4(_113, depth_texture.Load(int3(_100, 0)).x, 1.0f), uniforms_1_m0.inv_vp);
    if (abs(_118.w) < 9.9999999747524270787835121154785e-07f)
    {
        _64 = _101;
        return;
    }
    float4 _132 = mul(float4(_118.xyz / _118.w.xxx, 1.0f), uniforms_1_m0.prev_vp);
    if (abs(_132.w) < 9.9999999747524270787835121154785e-07f)
    {
        _64 = _101;
        return;
    }
    float2 _142 = (_132.xy / _132.w.xx) - _113;
    offset = float2((_142.x * _94.x) * 0.5f, (_142.y * _94.y) * 0.5f) * uniforms_1_m0.params.x;
    if (length(offset) > uniforms_1_m0.params.y)
    {
        offset = normalize(offset) * uniforms_1_m0.params.y;
    }
    if (length(offset) < 0.5f)
    {
        _64 = _101;
        return;
    }
    sum = _101.xyz;
    for (;;)
    {
        if (!(i <= 8u))
        {
            break;
        }
        sum += source_texture.Load(int3(clamp(_100 + int2(round((-offset) * (float(i) / 8.0f))), int2(0, 0), _93 - int2(1, 1)), 0)).xyz;
        i++;
        continue;
    }
    _64 = float4(sum / 9.0f.xxx, _101.w);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._64 = _64;
    return stage_output;
}
