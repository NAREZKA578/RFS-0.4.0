struct Uniforms
{
    row_major float4x4 mvp;
    float4 light_dir;
    float4 light_color;
    float4 ambient;
    row_major float4x4 model;
    float4 camera_position;
    float4 sun_direction;
    float4 water_params;
    float4 fog_color;
    float4 sky_color;
    float4 deep_color;
    float4 shallow_color;
    float4 water_extra;
    float4 wave0;
    float4 wave1;
    float4 wave2;
    float4 wave3;
    float4 wave_speeds;
    float4 sky_right;
    float4 sky_up;
    float4 sky_forward;
    float4 focus_position;
    float4 effect_params;
};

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
    float2 wave_position;
};

struct Tangents
{
    float3 tx;
    float3 tz;
};

static const Tangents _278 = { 0.0f.xxx, 0.0f.xxx };
static const VertexOutput _356 = { 0.0f.xxxx, 0.0f.xxx, 0.0f.xxx, 0.0f.xxxx, 0.0f.xx };

cbuffer uniforms : register(b0)
{
    Uniforms uniforms_1_m0 : packoffset(c0);
};

Texture2D<float4> foam_texture : register(t1);
SamplerState water_sampler : register(s2);

static float4 gl_FragCoord;
static float3 world_position;
static float3 world_normal;
static float4 color;
static float2 wave_position;
static float4 _415;

struct SPIRV_Cross_Input
{
    float3 world_position : TEXCOORD0;
    float3 world_normal : TEXCOORD1;
    float4 color : TEXCOORD2;
    float2 wave_position : TEXCOORD3;
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _415 : SV_Target0;
};

float gerstner_height(float4 wave, float speed, float2 position, float time)
{
    return sin((dot(wave.xy, position) * wave.z) + (time * speed)) * wave.w;
}

float hash21(float2 p)
{
    float3 p3 = 0.0f.xxx;
    p3 = frac(float3(p.xyx) * 0.103100001811981201171875f);
    p3 += dot(p3, p3.yzx + 33.3300018310546875f.xxx).xxx;
    return frac((p3.x + p3.y) * p3.z);
}

float value_noise(float2 p)
{
    float2 _72 = floor(p);
    float2 _73 = frac(p);
    float2 _77 = (_73 * _73) * (3.0f.xx - (_73 * 2.0f));
    return lerp(lerp(hash21(_72), hash21(_72 + float2(1.0f, 0.0f)), _77.x), lerp(hash21(_72 + float2(0.0f, 1.0f)), hash21(_72 + 1.0f.xx), _77.x), _77.y);
}

float capillary_height(float2 position, float time, float footprint)
{
    float2 _158 = float2(time * 0.02999999932944774627685546875f, (-time) * 0.02099999971687793731689453125f);
    float2 _169 = position + ((float2(value_noise((position * 0.04500000178813934326171875f) + _158), value_noise(((position * 0.05200000107288360595703125f) - _158) + float2(7.30000019073486328125f, 2.099999904632568359375f))) - 0.5f.xx) * 5.0f);
    return (((((value_noise(float2(_169.x * 0.1599999964237213134765625f, _169.y * 0.23000000417232513427734375f) + float2(time * 0.04500000178813934326171875f, (-time) * 0.0280000008642673492431640625f)) - 0.5f) * 0.949999988079071044921875f) * (1.0f - smoothstep(1.2000000476837158203125f, 4.0f, footprint))) + (((value_noise(float2(_169.x * 0.519999980926513671875f, _169.y * 0.439999997615814208984375f) + float2((-time) * 0.0900000035762786865234375f, time * 0.070000000298023223876953125f)) - 0.5f) * 0.5f) * (1.0f - smoothstep(0.5f, 1.60000002384185791015625f, footprint)))) + (((value_noise(float2(_169.x * 1.60000002384185791015625f, _169.y * 1.2999999523162841796875f) + float2(time * 0.20000000298023223876953125f, (-time) * 0.1599999964237213134765625f)) - 0.5f) * 0.2199999988079071044921875f) * (1.0f - smoothstep(0.180000007152557373046875f, 0.60000002384185791015625f, footprint)))) + (((value_noise(float2(_169.x * 4.30000019073486328125f, _169.y * 3.7000000476837158203125f) + float2((-time) * 0.37999999523162841796875f, time * 0.300000011920928955078125f)) - 0.5f) * 0.100000001490116119384765625f) * (1.0f - smoothstep(0.070000000298023223876953125f, 0.23999999463558197021484375f, footprint)));
}

float2 capillary_slope(float2 position, float time, float footprint)
{
    float _239 = capillary_height(position, time, footprint);
    return float2((capillary_height(position + float2(0.0599999986588954925537109375f, 0.0f), time, footprint) - _239) / 0.0599999986588954925537109375f, (capillary_height(position + float2(0.0f, 0.0599999986588954925537109375f), time, footprint) - _239) / 0.0599999986588954925537109375f) * 0.60000002384185791015625f;
}

Tangents gerstner_tangents(float4 wave, float speed, float choppiness, float2 position, float time)
{
    Tangents result = _278;
    float _285 = (dot(wave.xy, position) * wave.z) + (time * speed);
    float _286 = sin(_285);
    float _287 = cos(_285);
    float _293 = min(wave.w * choppiness, 0.2199999988079071044921875f / max(wave.z, 9.9999997473787516355514526367188e-05f));
    result.tx = float3(1.0f + ((((_293 * wave.x) * wave.x) * wave.z) * _286), ((wave.w * wave.z) * wave.x) * _287, (((_293 * wave.x) * wave.y) * wave.z) * _286);
    result.tz = float3((((_293 * wave.x) * wave.y) * wave.z) * _286, ((wave.w * wave.z) * wave.y) * _287, 1.0f + ((((_293 * wave.y) * wave.y) * wave.z) * _286));
    return result;
}

float fbm2(float2 p)
{
    return (value_noise(p) * 0.64999997615814208984375f) + (value_noise((p * 2.1700000762939453125f) + float2(13.69999980926513671875f, 7.099999904632568359375f)) * 0.3499999940395355224609375f);
}

void frag_main()
{
    float foam = 0.0f;
    float3 color_1 = 0.0f.xxx;
    float3 base_normal = 0.0f.xxx;
    float crest = 0.0f;
    float wake_foam = 0.0f;
    float3 reflection = 0.0f.xxx;
    float2 ripple = 0.0f.xx;
    float spray = 0.0f;
    float3 body = 0.0f.xxx;
    float2 wake_ripple = 0.0f.xx;
    VertexOutput _404 = { gl_FragCoord, world_position, world_normal, color, wave_position };
    float3 _524 = normalize(uniforms_1_m0.sun_direction.xyz);
    float3 _530 = uniforms_1_m0.camera_position.xyz - _404.world_position;
    float _531 = length(_530);
    float3 _534 = _530 / max(_531, 9.9999997473787516355514526367188e-05f).xxx;
    float2 _537 = fwidth(_404.world_position.xz);
    float _539 = max(length(_537), 0.0005000000237487256526947021484375f);
    crest = clamp(_404.color.w, 0.0f, 1.0f);
    if (uniforms_1_m0.effect_params.z > 9.9999997473787516355514526367188e-05f)
    {
        crest = clamp((((((gerstner_height(uniforms_1_m0.wave0, uniforms_1_m0.wave_speeds.x, _404.wave_position, uniforms_1_m0.water_params.x) + gerstner_height(uniforms_1_m0.wave1, uniforms_1_m0.wave_speeds.y, _404.wave_position, uniforms_1_m0.water_params.x)) + gerstner_height(uniforms_1_m0.wave2, uniforms_1_m0.wave_speeds.z, _404.wave_position, uniforms_1_m0.water_params.x)) + gerstner_height(uniforms_1_m0.wave3, uniforms_1_m0.wave_speeds.w, _404.wave_position, uniforms_1_m0.water_params.x)) / uniforms_1_m0.effect_params.z) * 0.5f) + 0.5f, 0.0f, 1.0f);
    }
    ripple = capillary_slope(_404.wave_position, uniforms_1_m0.water_params.x, _539) * uniforms_1_m0.water_extra.z;
    float _588 = 1.0f - smoothstep(120.0f, 320.0f, _531);
    float _594 = max(uniforms_1_m0.focus_position.w, 0.001000000047497451305389404296875f);
    float2 _600 = _404.world_position.xz - uniforms_1_m0.focus_position.xz;
    float _601 = length(_600);
    float _608 = (1.0f - smoothstep(_594, _594 * 4.5f, _601)) * uniforms_1_m0.effect_params.x;
    bool _609 = _608 > 0.0030000000260770320892333984375f;
    if (_609)
    {
        wake_ripple = (_600 / max(_601, 9.9999997473787516355514526367188e-05f).xx) * ((sin(((_601 * 2.2000000476837158203125f) - (uniforms_1_m0.water_params.x * 4.19999980926513671875f)) + ((value_noise((_404.world_position.xz * 0.550000011920928955078125f) + float2(uniforms_1_m0.water_params.x * 0.119999997317790985107421875f, 0.0f)) - 0.5f) * 2.599999904632568359375f)) * _608) * 0.20000000298023223876953125f);
    }
    ripple += wake_ripple;
    base_normal = normalize(_404.world_normal);
    if ((((uniforms_1_m0.wave0.w + uniforms_1_m0.wave1.w) + uniforms_1_m0.wave2.w) + uniforms_1_m0.wave3.w) > 9.9999999747524270787835121154785e-07f)
    {
        Tangents _654 = gerstner_tangents(uniforms_1_m0.wave0, uniforms_1_m0.wave_speeds.x, uniforms_1_m0.water_extra.w, _404.wave_position, uniforms_1_m0.water_params.x);
        Tangents _659 = gerstner_tangents(uniforms_1_m0.wave1, uniforms_1_m0.wave_speeds.y, uniforms_1_m0.water_extra.w, _404.wave_position, uniforms_1_m0.water_params.x);
        Tangents _664 = gerstner_tangents(uniforms_1_m0.wave2, uniforms_1_m0.wave_speeds.z, uniforms_1_m0.water_extra.w, _404.wave_position, uniforms_1_m0.water_params.x);
        Tangents _669 = gerstner_tangents(uniforms_1_m0.wave3, uniforms_1_m0.wave_speeds.w, uniforms_1_m0.water_extra.w, _404.wave_position, uniforms_1_m0.water_params.x);
        base_normal = normalize(cross(((_654.tz + _659.tz) + _664.tz) + _669.tz, ((_654.tx + _659.tx) + _664.tx) + _669.tx));
    }
    float _692 = length(base_normal.xz) / max(base_normal.y, 9.9999997473787516355514526367188e-05f);
    float3 _706 = normalize(float3(base_normal.x - ripple.x, base_normal.y, base_normal.z - ripple.y));
    float3 _724 = reflect(-_534, _706);
    float _726 = clamp(_724.y, 0.0f, 1.0f);
    reflection = lerp(uniforms_1_m0.fog_color.xyz, uniforms_1_m0.sky_color.xyz, pow(_726, 0.550000011920928955078125f).xxx);
    float _749 = max(dot(_724.xz / max(length(_724.xz), 9.9999997473787516355514526367188e-05f).xx, normalize(uniforms_1_m0.sun_direction.xz)), 0.0f);
    reflection += (((float3(0.07500000298023223876953125f, 0.0419999994337558746337890625f, 0.017999999225139617919921875f) * pow(_749, 5.0f)) * exp((-_726) * 5.0f)) * smoothstep(0.0f, 0.100000001490116119384765625f, _726));
    float _761 = max(dot(_724, _524), 0.0f);
    reflection += (float3(1.0f, 0.7799999713897705078125f, 0.519999980926513671875f) * ((pow(_761, 24.0f) * 0.0199999995529651641845703125f) + (pow(_761, 900.0f) * 0.300000011920928955078125f)));
    float _773 = smoothstep(0.0199999995529651641845703125f, 0.100000001490116119384765625f, _726) * (1.0f - smoothstep(0.699999988079071044921875f, 0.949999988079071044921875f, _726));
    if (_773 > 0.001000000047497451305389404296875f)
    {
        reflection += ((float3(0.0350000001490116119384765625f, 0.0379999987781047821044921875f, 0.0439999997615814208984375f) * smoothstep(0.4600000083446502685546875f, 0.699999988079071044921875f, value_noise(((_724.xz / max(_726 + 0.1599999964237213134765625f, 0.119999997317790985107421875f).xx) * 2.2000000476837158203125f) + float2(uniforms_1_m0.water_params.x * 0.006000000052154064178466796875f, uniforms_1_m0.water_params.x * 0.00200000009499490261077880859375f)))) * _773);
    }
    float _794 = max(dot(_706, _524), 0.0f);
    body = lerp(uniforms_1_m0.deep_color.xyz, uniforms_1_m0.shallow_color.xyz, clamp((((crest * 0.819999992847442626953125f) + ((length(_706.xz) / max(_706.y, 9.9999997473787516355514526367188e-05f)) * 0.2199999988079071044921875f)) + 0.02999999932944774627685546875f) + (clamp(uniforms_1_m0.water_params.y, 0.0f, 1.0f) * 0.1500000059604644775390625f), 0.0f, 1.0f).xxx);
    body *= (0.2599999904632568359375f + (0.7400000095367431640625f * _794));
    body += (uniforms_1_m0.ambient.xyz * 0.0500000007450580596923828125f);
    body += (uniforms_1_m0.sky_color.xyz * 0.1599999964237213134765625f);
    body += (((uniforms_1_m0.shallow_color.xyz * crest) * (pow(clamp(dot(_534, _524), 0.0f, 1.0f), 2.0f) * smoothstep(0.039999999105930328369140625f, 0.14000000059604644775390625f, _692))) * 0.550000011920928955078125f);
    float _849 = max(dot(_706, normalize(_524 + _534)), 0.0f);
    color_1 = lerp(body, reflection, clamp((uniforms_1_m0.water_extra.x + ((1.0f - uniforms_1_m0.water_extra.x) * pow(1.0f - clamp(dot(_706, _534), 0.0f, 1.0f), 5.0f))) * uniforms_1_m0.sky_color.w, 0.0f, 1.0f).xxx);
    color_1 += (uniforms_1_m0.light_color.xyz * ((((pow(_849, 12.0f) * 0.02199999988079071044921875f) + (pow(_849, 64.0f) * 0.07500000298023223876953125f)) + ((pow(_849, 700.0f) * 0.75f) * lerp(1.0f, 0.1500000059604644775390625f + (0.85000002384185791015625f * smoothstep(0.4199999868869781494140625f, 0.680000007152557373046875f, value_noise((_404.world_position.xz * 5.0f) + float2(uniforms_1_m0.water_params.x * 0.89999997615814208984375f, (-uniforms_1_m0.water_params.x) * 0.800000011920928955078125f)))), 1.0f - smoothstep(0.07999999821186065673828125f, 0.3499999940395355224609375f, _539)))) * lerp(0.300000011920928955078125f, 1.0f, pow(_749, 3.0f))));
    if (_609)
    {
        float2 _908 = (_404.world_position.xz * 2.400000095367431640625f) + float2(uniforms_1_m0.water_params.x * 0.550000011920928955078125f, (-uniforms_1_m0.water_params.x) * 0.4199999868869781494140625f);
        wake_foam = ((((smoothstep(_594 * 0.920000016689300537109375f, _594 * 1.0f, _601) * (1.0f - smoothstep(_594 * 1.019999980926513671875f, _594 * 1.4500000476837158203125f, _601))) * smoothstep(0.550000011920928955078125f, 0.800000011920928955078125f, (fbm2(_908) * 0.7200000286102294921875f) + (value_noise((_908 * 3.7000000476837158203125f) + float2(uniforms_1_m0.water_params.x * 1.10000002384185791015625f, (-uniforms_1_m0.water_params.x) * 0.89999997615814208984375f)) * 0.2800000011920928955078125f))) * lerp(0.449999988079071044921875f, 1.0f, smoothstep(0.300000011920928955078125f, 0.7200000286102294921875f, value_noise((_404.world_position.xz * 0.37999999523162841796875f) + float2(uniforms_1_m0.water_params.x * 0.0599999986588954925537109375f, uniforms_1_m0.water_params.x * 0.039999999105930328369140625f))))) * uniforms_1_m0.effect_params.x) * _588;
        if (_849 > 0.87999999523162841796875f)
        {
            spray = ((pow(_849, 420.0f) * (_608 * (1.0f - smoothstep(_594 * 0.800000011920928955078125f, _594 * 3.0f, _601)))) * 3.0f) * smoothstep(0.14000000059604644775390625f, 0.519999980926513671875f, value_noise((_404.world_position.xz * 6.5f) + float2(uniforms_1_m0.water_params.x * 0.89999997615814208984375f, (-uniforms_1_m0.water_params.x) * 0.699999988079071044921875f)) * value_noise((_404.world_position.xz * 15.0f) - float2(uniforms_1_m0.water_params.x * 1.2000000476837158203125f, uniforms_1_m0.water_params.x * 0.800000011920928955078125f)));
        }
    }
    color_1 += (uniforms_1_m0.light_color.xyz * spray);
    float4 _974 = foam_texture.Sample(water_sampler, _404.wave_position * 0.0599999986588954925537109375f);
    if (_588 > 0.00200000009499490261077880859375f)
    {
        float _987 = 1.0f - smoothstep(0.25f, 0.89999997615814208984375f, _539);
        foam = clamp(((smoothstep(0.14000000059604644775390625f, 0.319999992847442626953125f, (smoothstep(0.579999983310699462890625f, 0.800000011920928955078125f, crest) * smoothstep(0.0599999986588954925537109375f, 0.1599999964237213134765625f, _692)) * smoothstep(0.4699999988079071044921875f, 0.579999983310699462890625f, (((value_noise((_404.wave_position * 1.14999997615814208984375f) + float2(uniforms_1_m0.water_params.x * 0.10999999940395355224609375f, (-uniforms_1_m0.water_params.x) * 0.07999999821186065673828125f)) * 0.4600000083446502685546875f) + (lerp(0.5f, value_noise((_404.wave_position * 3.099999904632568359375f) - float2(uniforms_1_m0.water_params.x * 0.23999999463558197021484375f, uniforms_1_m0.water_params.x * 0.180000007152557373046875f)), _987) * 0.23999999463558197021484375f)) + (lerp(0.5f, value_noise((_404.wave_position * 9.0f) + float2(uniforms_1_m0.water_params.x * 0.300000011920928955078125f, (-uniforms_1_m0.water_params.x) * 0.2199999988079071044921875f)), 1.0f - smoothstep(0.07999999821186065673828125f, 0.300000011920928955078125f, _539)) * 0.20000000298023223876953125f)) + ((pow(1.0f - abs((value_noise((_404.wave_position * 1.89999997615814208984375f) + float2(uniforms_1_m0.water_params.x * 0.17000000178813934326171875f, (-uniforms_1_m0.water_params.x) * 0.12999999523162841796875f)) * 2.0f) - 1.0f), 3.0f) * _987) * 0.100000001490116119384765625f))) * uniforms_1_m0.water_params.z) * _588) + (wake_foam * 0.3499999940395355224609375f), 0.0f, 1.0f);
        foam = clamp(foam * lerp(1.0f, _974.x * 2.0f, uniforms_1_m0.water_params.w), 0.0f, 1.0f);
    }
    color_1 = lerp(color_1, lerp(float3(0.4199999868869781494140625f, 0.5f, 0.579999983310699462890625f), float3(0.949999988079071044921875f, 0.9700000286102294921875f, 1.0f), clamp(0.300000011920928955078125f + (0.699999988079071044921875f * _794), 0.0f, 1.0f).xxx), foam.xxx);
    color_1 = lerp(color_1, uniforms_1_m0.fog_color.xyz, clamp(1.0f - exp(-pow(_531 * uniforms_1_m0.fog_color.w, 1.35000002384185791015625f)), 0.0f, 1.0f).xxx);
    _415 = float4(color_1, 1.0f);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    world_position = stage_input.world_position;
    world_normal = stage_input.world_normal;
    color = stage_input.color;
    wave_position = stage_input.wave_position;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._415 = _415;
    return stage_output;
}
