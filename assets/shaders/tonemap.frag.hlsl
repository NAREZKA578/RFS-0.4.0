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

static float4 gl_FragCoord;
static float4 _129;

struct SPIRV_Cross_Input
{
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _129 : SV_Target0;
};

uint2 spvTextureSize(Texture2D<float4> Tex, uint Level, out uint Param)
{
    uint2 ret;
    Tex.GetDimensions(Level, ret.x, ret.y, Param);
    return ret;
}

float3 reinhard(float3 x)
{
    return x / (1.0f.xxx + x);
}

float3 aces(float3 x)
{
    return clamp((x * ((x * 2.5099999904632568359375f) + 0.02999999932944774627685546875f.xxx)) / ((x * ((x * 2.4300000667572021484375f) + 0.589999973773956298828125f.xxx)) + 0.14000000059604644775390625f.xxx), 0.0f.xxx, 1.0f.xxx);
}

float3 uncharted2(float3 x)
{
    return (((x * ((x * 0.1500000059604644775390625f) + (0.100000001490116119384765625f * 0.5f).xxx)) + (0.20000000298023223876953125f * 0.0199999995529651641845703125f).xxx) / ((x * ((x * 0.1500000059604644775390625f) + 0.5f.xxx)) + (0.20000000298023223876953125f * 0.300000011920928955078125f).xxx)) - (0.0199999995529651641845703125f / 0.300000011920928955078125f).xxx;
}

float3 filmic(float3 x)
{
    return uncharted2(x * 2.0f) / uncharted2(11.19999980926513671875f.xxx);
}

void frag_main()
{
    float3 mapped = 0.0f.xxx;
    VsOut _125 = { gl_FragCoord };
    uint _147_dummy_parameter;
    float4 _155 = source_texture.Load(int3(clamp(int2(floor(_125.clip.xy)), int2(0, 0), int2(spvTextureSize(source_texture, 0u, _147_dummy_parameter)) - int2(1, 1)), 0));
    uint _165 = uint(tonemap_1_m0.params.z);
    mapped = _155.xyz * tonemap_1_m0.params.x;
    if (_165 == 1u)
    {
        mapped = reinhard(mapped);
    }
    else
    {
        if (_165 == 2u)
        {
            mapped = aces(mapped);
        }
        else
        {
            if (_165 == 3u)
            {
                mapped = filmic(mapped);
            }
        }
    }
    mapped = clamp(mapped, 0.0f.xxx, 1.0f.xxx);
    _129 = float4(pow(mapped, (1.0f / max(tonemap_1_m0.params.y, 0.00999999977648258209228515625f)).xxx), _155.w);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._129 = _129;
    return stage_output;
}
