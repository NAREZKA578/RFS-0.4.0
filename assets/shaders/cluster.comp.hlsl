struct ClusterUniforms
{
    row_major float4x4 view_projection;
    row_major float4x4 inverse_view_projection;
    float4 screen_and_tiles;
    float4 slices_and_planes;
};

struct Light
{
    float3 position;
    float3 color;
    float intensity;
    float radius;
};

cbuffer uniforms : register(b0)
{
    ClusterUniforms uniforms_1_m0 : packoffset(c0);
};

ByteAddressBuffer lights : register(t1);
RWByteAddressBuffer cluster_indices : register(u2);
RWByteAddressBuffer cluster_counts : register(u3);

static uint3 gl_GlobalInvocationID;
struct SPIRV_Cross_Input
{
    uint3 gl_GlobalInvocationID : SV_DispatchThreadID;
};

void cluster_bounds(out float3 spvReturnValue[2], uint tile_x, uint tile_y, uint slice)
{
    float3 minimum = 1000000015047466219876688855040.0f.xxx;
    float3 maximum = (-1000000015047466219876688855040.0f).xxx;
    uint corner = 0u;
    uint _58 = uint(uniforms_1_m0.screen_and_tiles.z);
    uint _62 = uint(uniforms_1_m0.screen_and_tiles.w);
    uint _65 = uint(uniforms_1_m0.slices_and_planes.x);
    float _72 = float(tile_x) / float(_58);
    float _76 = float(tile_x + 1u) / float(_58);
    float _79 = float(tile_y) / float(_62);
    float _83 = float(tile_y + 1u) / float(_62);
    float _87 = lerp(uniforms_1_m0.slices_and_planes.y, uniforms_1_m0.slices_and_planes.z, float(slice) / float(_65));
    float _92 = lerp(uniforms_1_m0.slices_and_planes.y, uniforms_1_m0.slices_and_planes.z, float(slice + 1u) / float(_65));
    for (;;)
    {
        if (!(corner < 8u))
        {
            break;
        }
        float _114 = ((corner & 4u) != 0u) ? _92 : _87;
        float4 _128 = mul(float4(((((corner & 1u) != 0u) ? _76 : _72) * 2.0f) - 1.0f, 1.0f - ((((corner & 2u) != 0u) ? _83 : _79) * 2.0f), (uniforms_1_m0.slices_and_planes.z * (_114 - uniforms_1_m0.slices_and_planes.y)) / ((uniforms_1_m0.slices_and_planes.z - uniforms_1_m0.slices_and_planes.y) * _114), 1.0f), uniforms_1_m0.inverse_view_projection);
        float3 _132 = _128.xyz / _128.w.xxx;
        minimum = min(minimum, _132);
        maximum = max(maximum, _132);
        corner++;
        continue;
    }
    float3 _141[2] = { minimum, maximum };
    spvReturnValue = _141;
}

bool sphere_touches_box(float3 centre, float radius, float3 minimum, float3 maximum)
{
    float3 _151 = clamp(centre, minimum, maximum) - centre;
    return dot(_151, _151) <= (radius * radius);
}

void comp_main()
{
    uint count = 0u;
    uint light_index = 0u;
    uint _171;
    cluster_counts.GetDimensions(_171);
    _171 = (_171 - 0) / 4;
    if (gl_GlobalInvocationID.x >= _171)
    {
        return;
    }
    uint _177 = uint(uniforms_1_m0.slices_and_planes.x);
    uint _180 = uint(uniforms_1_m0.screen_and_tiles.z);
    uint _185 = gl_GlobalInvocationID.x / _177;
    float3 _188[2];
    cluster_bounds(_188, _185 % _180, _185 / _180, gl_GlobalInvocationID.x % _177);
    uint _191 = uint(uniforms_1_m0.slices_and_planes.w);
    for (;;)
    {
        if (!(light_index < _191))
        {
            break;
        }
        if (count >= 32u)
        {
            break;
        }
        Light _210;
        _210.position = asfloat(lights.Load3(light_index * 48 + 0));
        _210.color = asfloat(lights.Load3(light_index * 48 + 16));
        _210.intensity = asfloat(lights.Load(light_index * 48 + 28));
        _210.radius = asfloat(lights.Load(light_index * 48 + 32));
        if (!sphere_touches_box(_210.position, _210.radius, _188[0], _188[1]))
        {
            uint _227 = light_index;
            light_index = _227 + 1u;
            continue;
        }
        cluster_indices.Store(((gl_GlobalInvocationID.x * 32u) + count) * 4 + 0, light_index);
        count++;
        uint _227 = light_index;
        light_index = _227 + 1u;
        continue;
    }
    cluster_counts.Store(gl_GlobalInvocationID.x * 4 + 0, count);
    uint slot = count;
    for (;;)
    {
        if (!(slot < 32u))
        {
            break;
        }
        cluster_indices.Store(((gl_GlobalInvocationID.x * 32u) + slot) * 4 + 0, 4294967295u);
        slot++;
        continue;
    }
}

[numthreads(64, 1, 1)]
void main(SPIRV_Cross_Input stage_input)
{
    gl_GlobalInvocationID = stage_input.gl_GlobalInvocationID;
    comp_main();
}
