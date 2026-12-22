struct VertexInput
{
    float3 position;
    float3 normal;
    float4 tangent;
    float2 tex_coord;
    float4 color;
};

struct VertexOutput
{
    float4 clip_position;
    float3 world_position;
    float3 world_normal;
    float4 color;
};

struct ItemUniforms
{
    row_major float4x4 view_projection;
    row_major float4x4 model;
};

struct FrameUniforms
{
    row_major float4x4 light_space[4];
    float4 grid;
    float4 planes;
    float4 splits;
    float4 ambient;
    uint4 control;
};

struct Light
{
    float3 position;
    float3 color;
    float intensity;
    float radius;
};

static const VertexOutput _278 = { 0.0f.xxxx, 0.0f.xxx, 0.0f.xxx, 0.0f.xxxx };

cbuffer item : register(b0)
{
    ItemUniforms item_1_m0 : packoffset(c0);
};

cbuffer frame : register(b1)
{
    FrameUniforms frame_1_m0 : packoffset(c0);
};

ByteAddressBuffer lights : register(t7);
ByteAddressBuffer cluster_indices : register(t8);
Texture2D<float4> shadow_map_0 : register(t2);
Texture2D<float4> shadow_map_1 : register(t3);
Texture2D<float4> shadow_map_2 : register(t4);
Texture2D<float4> shadow_map_3 : register(t5);
SamplerComparisonState shadow_sampler : register(s6);

static float4 gl_FragCoord;
static float3 world_position;
static float3 world_normal;
static float4 color;
static float4 _322;

struct SPIRV_Cross_Input
{
    float3 world_position : TEXCOORD0;
    float3 world_normal : TEXCOORD1;
    float4 color : TEXCOORD2;
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _322 : SV_Target0;
};

float linear_depth(float3 world_position_1)
{
    float4 _57 = mul(float4(world_position_1, 1.0f), item_1_m0.view_projection);
    return (frame_1_m0.grid.w * frame_1_m0.planes.x) / (frame_1_m0.planes.x - ((_57.z / _57.w) * (frame_1_m0.planes.x - frame_1_m0.grid.w)));
}

uint cluster_of(float3 world_position_1)
{
    uint _88 = uint(frame_1_m0.grid.x);
    uint _91 = uint(frame_1_m0.grid.y);
    uint _94 = uint(frame_1_m0.grid.z);
    float4 _98 = mul(float4(world_position_1, 1.0f), item_1_m0.view_projection);
    float3 _102 = _98.xyz / _98.w.xxx;
    return (((min(uint(clamp(0.5f - (_102.y * 0.5f), 0.0f, 0.99989998340606689453125f) * float(_91)), (_91 - 1u)) * _88) + min(uint(clamp((_102.x * 0.5f) + 0.5f, 0.0f, 0.99989998340606689453125f) * float(_88)), (_88 - 1u))) * _94) + min(uint(((linear_depth(world_position_1) - frame_1_m0.grid.w) / max(frame_1_m0.planes.x - frame_1_m0.grid.w, 9.9999997473787516355514526367188e-05f)) * float(_94)), (_94 - 1u));
}

uint cascade_of(float depth)
{
    uint cascade = 0u;
    uint i = 0u;
    uint _153 = min(frame_1_m0.control.y, 4u);
    for (;;)
    {
        if (!(i < 4u))
        {
            break;
        }
        if (i >= _153)
        {
            break;
        }
        if (depth > frame_1_m0.splits[i])
        {
            cascade = i + 1u;
        }
        i++;
        continue;
    }
    return min(cascade, (max(_153, 1u) - 1u));
}

float cascade_shadow(uint cascade, float3 world_position_1, float distance_to_light)
{
    float4 _201 = mul(float4(world_position_1, 1.0f), frame_1_m0.light_space[cascade]);
    float3 _205 = _201.xyz / _201.w.xxx;
    if ((((abs(_205.x) > 1.0f) || (abs(_205.y) > 1.0f)) || (_205.z < 0.0f)) || (_205.z > 1.0f))
    {
        return 1.0f;
    }
    float2 _227 = float2((_205.x * 0.5f) + 0.5f, 0.5f - (_205.y * 0.5f));
    float _231 = _205.z - (0.00150000001303851604461669921875f * max(distance_to_light, 1.0f));
    if (cascade == 0u)
    {
        return shadow_map_0.SampleCmpLevelZero(shadow_sampler, _227, _231);
    }
    else
    {
        if (cascade == 1u)
        {
            return shadow_map_1.SampleCmpLevelZero(shadow_sampler, _227, _231);
        }
        else
        {
            if (cascade == 2u)
            {
                return shadow_map_2.SampleCmpLevelZero(shadow_sampler, _227, _231);
            }
        }
    }
    return shadow_map_3.SampleCmpLevelZero(shadow_sampler, _227, _231);
}

void frag_main()
{
    float3 lit = 0.0f.xxx;
    uint slot = 0u;
    float shadow = 0.0f;
    VertexOutput _313 = { gl_FragCoord, world_position, world_normal, color };
    float3 _342 = normalize(_313.world_normal);
    uint _344 = cluster_of(_313.world_position);
    uint _347 = cascade_of(linear_depth(_313.world_position));
    for (;;)
    {
        if (!(slot < 32u))
        {
            break;
        }
        uint _360 = (_344 * 32u) + slot;
        if (cluster_indices.Load(_360 * 4 + 0) == 4294967295u)
        {
            uint _407 = slot;
            slot = _407 + 1u;
            continue;
        }
        Light _370;
        _370.position = asfloat(lights.Load3(cluster_indices.Load(_360 * 4 + 0) * 48 + 0));
        _370.color = asfloat(lights.Load3(cluster_indices.Load(_360 * 4 + 0) * 48 + 16));
        _370.intensity = asfloat(lights.Load(cluster_indices.Load(_360 * 4 + 0) * 48 + 28));
        _370.radius = asfloat(lights.Load(cluster_indices.Load(_360 * 4 + 0) * 48 + 32));
        float3 _373 = _370.position - _313.world_position;
        float _374 = length(_373);
        shadow = 1.0f;
        if (cluster_indices.Load(_360 * 4 + 0) == frame_1_m0.control.x)
        {
            shadow = cascade_shadow(_347, _313.world_position, _374);
        }
        float _388 = max(_370.radius, 9.9999997473787516355514526367188e-05f);
        float _391 = clamp(1.0f - (_374 / _388), 0.0f, 1.0f);
        float _392 = _374 / _388;
        lit += ((((_370.color * _370.intensity) * max(dot(_342, _373 / max(_374, 9.9999997473787516355514526367188e-05f).xxx), 0.0f)) * ((_391 * _391) / (1.0f + ((_392 * _392) * 4.0f)))) * shadow);
        uint _407 = slot;
        slot = _407 + 1u;
        continue;
    }
    _322 = float4(_313.color.xyz * (frame_1_m0.ambient.xyz + lit), 1.0f);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    world_position = stage_input.world_position;
    world_normal = stage_input.world_normal;
    color = stage_input.color;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._322 = _322;
    return stage_output;
}
