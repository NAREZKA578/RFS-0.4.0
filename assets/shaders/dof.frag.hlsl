struct VsOut
{
    float4 clip;
};

struct DofUniforms
{
    float4 params;
    float4 planes;
};

static const float2 _78[3] = { (-1.0f).xx, float2(3.0f, -1.0f), float2(-1.0f, 3.0f) };
static const VsOut _83 = { 0.0f.xxxx };

cbuffer dof : register(b2)
{
    DofUniforms dof_1_m0 : packoffset(c0);
};

Texture2D<float4> source_texture : register(t0);
Texture2D<float4> depth_texture : register(t1);

static float4 gl_FragCoord;
static float4 _102;

struct SPIRV_Cross_Input
{
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _102 : SV_Target0;
};

uint2 spvTextureSize(Texture2D<float4> Tex, uint Level, out uint Param)
{
    uint2 ret;
    Tex.GetDimensions(Level, ret.x, ret.y, Param);
    return ret;
}

float linear_depth(float z)
{
    return (dof_1_m0.planes.x * dof_1_m0.planes.y) / max(dof_1_m0.planes.y - (z * (dof_1_m0.planes.y - dof_1_m0.planes.x)), 9.9999997473787516355514526367188e-05f);
}

float circle_of_confusion(float _distance)
{
    float _58 = max(dof_1_m0.params.y, 0.001000000047497451305389404296875f);
    return clamp((abs(_distance - dof_1_m0.params.x) - (_58 * 0.5f)) / _58, 0.0f, 1.0f);
}

void frag_main()
{
    float3 sum = 0.0f.xxx;
    float weight = 1.0f;
    uint i = 0u;
    VsOut _98 = { gl_FragCoord };
    uint _124_dummy_parameter;
    int2 _125 = int2(spvTextureSize(source_texture, 0u, _124_dummy_parameter));
    int2 _131 = clamp(int2(floor(_98.clip.xy)), int2(0, 0), _125 - int2(1, 1));
    float4 _132 = source_texture.Load(int3(_131, 0));
    float _135 = linear_depth(depth_texture.Load(int3(_131, 0)).x);
    float _140 = circle_of_confusion(_135) * dof_1_m0.params.z;
    if (_140 < 0.5f)
    {
        _102 = _132;
        return;
    }
    sum = _132.xyz;
    for (;;)
    {
        if (!(i < 12u))
        {
            break;
        }
        float _158 = float(i) * 2.399962902069091796875f;
        float _165 = (sqrt(float(i) + 0.5f) / sqrt(12.0f)) * _140;
        int2 _177 = clamp(_131 + int2(int(round(cos(_158) * _165)), int(round(sin(_158) * _165))), int2(0, 0), _125 - int2(1, 1));
        float _185 = (linear_depth(depth_texture.Load(int3(_177, 0)).x) < (_135 - dof_1_m0.params.y)) ? 0.3499999940395355224609375f : 1.0f;
        sum += (source_texture.Load(int3(_177, 0)).xyz * _185);
        weight += _185;
        i++;
        continue;
    }
    _102 = float4(sum / weight.xxx, _132.w);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._102 = _102;
    return stage_output;
}
