struct VsOut
{
    float4 clip;
};

struct BloomUniforms
{
    float4 params;
};

static const float2 _70[3] = { (-1.0f).xx, float2(3.0f, -1.0f), float2(-1.0f, 3.0f) };
static const VsOut _75 = { 0.0f.xxxx };
static const int2 _118[4] = { int2(0, 0), int2(0, 0), int2(0, 0), int2(0, 0) };
static const int2 _122[4] = { int2(0, 0), int2(0, 0), int2(0, 0), int2(0, 0) };
static const int2 _125[4] = { int2(0, 0), int2(0, 0), int2(0, 0), int2(0, 0) };

cbuffer bloom : register(b1)
{
    BloomUniforms bloom_1_m0 : packoffset(c0);
};

Texture2D<float4> source_texture : register(t0);

static float4 gl_FragCoord;
static float4 _96;

struct SPIRV_Cross_Input
{
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _96 : SV_Target0;
};

uint2 spvTextureSize(Texture2D<float4> Tex, uint Level, out uint Param)
{
    uint2 ret;
    Tex.GetDimensions(Level, ret.x, ret.y, Param);
    return ret;
}

float luminance(float3 c)
{
    return dot(c, float3(0.2125999927520751953125f, 0.715200006961822509765625f, 0.072200000286102294921875f));
}

float3 bright_extract(float3 c, float threshold)
{
    float _43 = luminance(c);
    float _45 = (threshold * 0.5f) + 9.9999997473787516355514526367188e-06f;
    return c * max(clamp(((_43 - threshold) + _45) / (2.0f * _45), 0.0f, 1.0f), max(_43 - threshold, 0.0f) / max(_43, 9.9999997473787516355514526367188e-06f));
}

void frag_main()
{
    int2 r3[4] = _125;
    int i = 0;
    float3 bloom_sum = 0.0f.xxx;
    int i_1 = 0;
    int2 r2[4] = _122;
    float weight_sum = 0.0f;
    int i_2 = 0;
    int2 r1[4] = _118;
    VsOut _92 = { gl_FragCoord };
    uint _129_dummy_parameter;
    int2 _130 = int2(spvTextureSize(source_texture, 0u, _129_dummy_parameter));
    int2 _134 = int2(floor(_92.clip.xy));
    float4 _137 = source_texture.Load(int3(clamp(_134, int2(0, 0), _130 - int2(1, 1)), 0));
    int _149 = max(int(round(bloom_1_m0.params.z)), 1);
    int _154 = max(int(round(bloom_1_m0.params.w)), 1);
    bloom_sum += (bright_extract(_137.xyz, bloom_1_m0.params.x) * 0.20000000298023223876953125f);
    weight_sum += 0.20000000298023223876953125f;
    int2 _168[4] = { int2(_149, 0), int2(-_149, 0), int2(0, _154), int2(0, -_154) };
    r1 = _168;
    for (;;)
    {
        if (!(i < 4))
        {
            break;
        }
        bloom_sum += (bright_extract(source_texture.Load(int3(clamp(_134 + r1[i], int2(0, 0), _130 - int2(1, 1)), 0)).xyz, bloom_1_m0.params.x) * 0.119999997317790985107421875f);
        weight_sum += 0.119999997317790985107421875f;
        i++;
        continue;
    }
    int2 _205[4] = { int2(_149, _154), int2(-_149, _154), int2(_149, -_154), int2(-_149, -_154) };
    r2 = _205;
    for (;;)
    {
        if (!(i_2 < 4))
        {
            break;
        }
        bloom_sum += (bright_extract(source_texture.Load(int3(clamp(_134 + r2[i_2], int2(0, 0), _130 - int2(1, 1)), 0)).xyz, bloom_1_m0.params.x) * 0.0900000035762786865234375f);
        weight_sum += 0.0900000035762786865234375f;
        i_2++;
        continue;
    }
    int _232 = _149 * 2;
    int _233 = _154 * 2;
    int2 _240[4] = { int2(_232, 0), int2(-_232, 0), int2(0, _233), int2(0, -_233) };
    r3 = _240;
    for (;;)
    {
        if (!(i_1 < 4))
        {
            break;
        }
        bloom_sum += (bright_extract(source_texture.Load(int3(clamp(_134 + r3[i_1], int2(0, 0), _130 - int2(1, 1)), 0)).xyz, bloom_1_m0.params.x) * 0.039999999105930328369140625f);
        weight_sum += 0.039999999105930328369140625f;
        i_1++;
        continue;
    }
    _96 = float4(_137.xyz + ((bloom_sum / max(weight_sum, 9.9999997473787516355514526367188e-06f).xxx) * bloom_1_m0.params.y), _137.w);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._96 = _96;
    return stage_output;
}
