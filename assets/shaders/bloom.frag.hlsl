struct VsOut
{
    float4 clip;
};

struct BloomUniforms
{
    float4 params;
    float4 stage;
};

static const float2 _81[3] = { (-1.0f).xx, float2(3.0f, -1.0f), float2(-1.0f, 3.0f) };
static const VsOut _86 = { 0.0f.xxxx };

cbuffer bloom : register(b1)
{
    BloomUniforms bloom_1_m0 : packoffset(c0);
};

Texture2D<float4> source_texture : register(t0);
Texture2D<float4> scene_texture : register(t2);

static float4 gl_FragCoord;
static float4 _107;

struct SPIRV_Cross_Input
{
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _107 : SV_Target0;
};

uint2 spvTextureSize(Texture2D<float4> Tex, uint Level, out uint Param)
{
    uint2 ret;
    Tex.GetDimensions(Level, ret.x, ret.y, Param);
    return ret;
}

float gaussian(float offset, float sigma)
{
    return exp(((-0.5f) * (offset / sigma)) * (offset / sigma));
}

float luminance(float3 c)
{
    return dot(c, float3(0.2125999927520751953125f, 0.715200006961822509765625f, 0.072200000286102294921875f));
}

float3 bright_extract(float3 c, float threshold)
{
    float _42 = luminance(c);
    float _44 = (threshold * 0.5f) + 9.9999997473787516355514526367188e-06f;
    return c * max(clamp(((_42 - threshold) + _44) / (2.0f * _44), 0.0f, 1.0f), max(_42 - threshold, 0.0f) / max(_42, 9.9999997473787516355514526367188e-06f));
}

void frag_main()
{
    float3 _sample = 0.0f.xxx;
    float3 sum = 0.0f.xxx;
    int i = -4;
    float2 base = 0.0f.xx;
    float weight_sum = 0.0f;
    VsOut _103 = { gl_FragCoord };
    bool _136 = bloom_1_m0.stage.x < 0.5f;
    uint _138_dummy_parameter;
    int2 _139 = int2(spvTextureSize(source_texture, 0u, _138_dummy_parameter));
    float2 _142 = floor(_103.clip.xy);
    float2 _143 = _142 * 0.5f;
    float2 _144 = _142 * 2.0f;
    bool2 _147 = _136.xx;
    base = float2(_147.x ? _144.x : _143.x, _147.y ? _144.y : _143.y);
    int2 _151 = clamp(int2(base), int2(0, 0), _139 - int2(1, 1));
    for (;;)
    {
        if (!(i <= 4))
        {
            break;
        }
        float _166 = gaussian(float(i), 2.0f);
        int2 _168 = int2(0, i);
        int2 _170 = int2(i, 0);
        bool2 _172 = _136.xx;
        _sample = source_texture.Load(int3(clamp(_151 + int2(_172.x ? _170.x : _168.x, _172.y ? _170.y : _168.y), int2(0, 0), _139 - int2(1, 1)), 0)).xyz;
        if (_136)
        {
            _sample = bright_extract(_sample, bloom_1_m0.params.x);
        }
        sum += (_sample * _166);
        weight_sum += _166;
        i++;
        continue;
    }
    float3 _194 = sum / max(weight_sum, 9.9999997473787516355514526367188e-06f).xxx;
    if (_136)
    {
        _107 = float4(_194, 1.0f);
        return;
    }
    uint _198_dummy_parameter;
    float4 _206 = scene_texture.Load(int3(clamp(int2(floor(_103.clip.xy)), int2(0, 0), int2(spvTextureSize(scene_texture, 0u, _198_dummy_parameter)) - int2(1, 1)), 0));
    _107 = float4(_206.xyz + (_194 * bloom_1_m0.params.y), _206.w);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._107 = _107;
    return stage_output;
}
