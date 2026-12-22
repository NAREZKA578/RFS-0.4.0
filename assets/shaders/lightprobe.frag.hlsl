struct Light
{
    float3 position;
    float3 color;
    float intensity;
    float radius;
};

static const float2 _28[3] = { (-1.0f).xx, float2(3.0f, -1.0f), float2(-1.0f, 3.0f) };

ByteAddressBuffer lights : register(t0);

static float4 _44;

struct SPIRV_Cross_Output
{
    float4 _44 : SV_Target0;
};

void frag_main()
{
    Light _54;
    _54.position = asfloat(lights.Load3(0));
    _54.color = asfloat(lights.Load3(16));
    _54.intensity = asfloat(lights.Load(28));
    _54.radius = asfloat(lights.Load(32));
    _44 = float4((_54.position.x * 0.5f) + 0.5f, _54.intensity / 8.0f, _54.radius / 64.0f, _54.color.x);
}

SPIRV_Cross_Output main()
{
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._44 = _44;
    return stage_output;
}
