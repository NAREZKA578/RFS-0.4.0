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

struct VsOut
{
    float4 clip;
    float2 uv;
};

static const float2 _248[3] = { (-1.0f).xx, float2(3.0f, -1.0f), float2(-1.0f, 3.0f) };
static const VsOut _253 = { 0.0f.xxxx, 0.0f.xx };
static const float _332[16] = { 0.0f, 8.0f, 2.0f, 10.0f, 12.0f, 4.0f, 14.0f, 6.0f, 3.0f, 11.0f, 1.0f, 9.0f, 15.0f, 7.0f, 13.0f, 5.0f };

cbuffer uniforms : register(b0)
{
    Uniforms uniforms_1_m0 : packoffset(c0);
};


static float4 gl_FragCoord;
static float2 uv;
static float4 _284;

struct SPIRV_Cross_Input
{
    float2 uv : TEXCOORD0;
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _284 : SV_Target0;
};

float2 cloud_slab(float3 origin, float3 direction)
{
    if (abs(direction.y) < 9.9999997473787516355514526367188e-05f)
    {
        return float2(1.0f, -1.0f);
    }
    float _225 = 1.0f / direction.y;
    float _228 = (900.0f - origin.y) * _225;
    float _231 = (1800.0f - origin.y) * _225;
    return float2(min(_228, _231), max(_228, _231));
}

float hash31(float3 p)
{
    float3 q = 0.0f.xxx;
    q = frac(p * 0.103100001811981201171875f);
    q += dot(q, q.yzx + 33.3300018310546875f.xxx).xxx;
    return frac((q.x + q.y) * q.z);
}

float value_noise3(float3 p)
{
    float3 _84 = floor(p);
    float3 _85 = frac(p);
    float3 _89 = (_85 * _85) * (3.0f.xxx - (_85 * 2.0f));
    return lerp(lerp(lerp(hash31(_84), hash31(_84 + float3(1.0f, 0.0f, 0.0f)), _89.x), lerp(hash31(_84 + float3(0.0f, 1.0f, 0.0f)), hash31(_84 + float3(1.0f, 1.0f, 0.0f)), _89.x), _89.y), lerp(lerp(hash31(_84 + float3(0.0f, 0.0f, 1.0f)), hash31(_84 + float3(1.0f, 0.0f, 1.0f)), _89.x), lerp(hash31(_84 + float3(0.0f, 1.0f, 1.0f)), hash31(_84 + 1.0f.xxx), _89.x), _89.y), _89.z);
}

float fbm3(float3 p)
{
    float amplitude = 0.5f;
    int octave = 0;
    float total = 0.0f;
    float3 _point = 0.0f.xxx;
    _point = p;
    for (;;)
    {
        if (!(octave < 4))
        {
            break;
        }
        total += (value_noise3(_point) * amplitude);
        _point = (_point * 2.0699999332427978515625f) + float3(11.30000019073486328125f, 7.099999904632568359375f, 5.69999980926513671875f);
        amplitude *= 0.5f;
        octave++;
        continue;
    }
    return total;
}

float cloud_density(float3 p, float time)
{
    float2 _180 = float2(time * 1.10000002384185791015625f, time * 0.449999988079071044921875f);
    float3 _192 = float3((p.x + _180.x) * 0.001150000025518238544464111328125f, (p.y * 0.001150000025518238544464111328125f) * 2.2000000476837158203125f, (p.z + _180.y) * 0.001150000025518238544464111328125f);
    float _200 = clamp((p.y - 900.0f) / 900.0f, 0.0f, 1.0f);
    return smoothstep(0.4600000083446502685546875f, 0.699999988079071044921875f, (fbm3(_192) * 0.819999992847442626953125f) + (value_noise3((_192 * 3.7000000476837158203125f) + float3(11.30000019073486328125f, 7.099999904632568359375f, 5.69999980926513671875f)) * 0.180000007152557373046875f)) * (smoothstep(0.0f, 0.100000001490116119384765625f, _200) * (1.0f - smoothstep(0.550000011920928955078125f, 1.0f, _200)));
}

void frag_main()
{
    float light = 0.0f;
    float transmittance = 1.0f;
    int i = 0;
    float3 color = 0.0f.xxx;
    float3 sample_color = 0.0f.xxx;
    float3 scattered = 0.0f.xxx;
    VsOut _277 = { gl_FragCoord, uv };
    float3 _358 = normalize(uniforms_1_m0.sun_direction.xyz);
    float2 _361 = (_277.uv * 2.0f) - 1.0f.xx;
    float3 _387 = normalize((uniforms_1_m0.sky_forward.xyz + (uniforms_1_m0.sky_right.xyz * ((_361.x * uniforms_1_m0.sky_right.w) * uniforms_1_m0.sky_up.w))) + (uniforms_1_m0.sky_up.xyz * (_361.y * uniforms_1_m0.sky_up.w)));
    float _389 = clamp(_387.y, 0.0f, 1.0f);
    color = lerp(float3(0.3400000035762786865234375f, 0.4000000059604644775390625f, 0.4600000083446502685546875f), float3(0.100000001490116119384765625f, 0.17000000178813934326171875f, 0.2800000011920928955078125f), pow(_389, 0.550000011920928955078125f).xxx);
    float _394 = max(dot(_387, _358), 0.0f);
    color += (((float3(0.07500000298023223876953125f, 0.0419999994337558746337890625f, 0.017999999225139617919921875f) * pow(max(dot(normalize(float3(_387.x, 0.0f, _387.z)), normalize(float3(_358.x, 0.0f, _358.z))), 0.0f), 5.0f)) * exp((-_389) * 5.0f)) * smoothstep(0.0f, 0.100000001490116119384765625f, _389));
    color += (float3(1.0f, 0.7799999713897705078125f, 0.519999980926513671875f) * ((smoothstep(0.99965000152587890625f, 0.999880015850067138671875f, _394) + ((pow(_394, 220.0f) * 0.550000011920928955078125f) + (pow(_394, 18.0f) * 0.100000001490116119384765625f))) * smoothstep(-0.0199999995529651641845703125f, 0.0599999986588954925537109375f, _387.y)));
    float _430 = smoothstep(0.01200000010430812835693359375f, 0.0900000035762786865234375f, abs(_387.y));
    if (_430 > 0.001000000047497451305389404296875f)
    {
        float2 _438 = cloud_slab(uniforms_1_m0.camera_position.xyz, _387);
        float _440 = max(_438.x, 0.0f);
        float _442 = _438.y - _440;
        if ((_442 > 0.0f) && (_440 < 3000.0f))
        {
            int _450 = clamp(int(_442 / 120.0f), 4, 16);
            float _452 = _442 / float(_450);
            float _457 = hash31(float3(_277.clip.xy, uniforms_1_m0.water_params.x * 60.0f));
            for (;;)
            {
                if (!(i < _450))
                {
                    break;
                }
                float3 _474 = uniforms_1_m0.camera_position.xyz + (_387 * (_440 + ((float(i) + _457) * _452)));
                float _476 = cloud_density(_474, uniforms_1_m0.water_params.x) * _430;
                if (_476 > 0.00200000009499490261077880859375f)
                {
                    light = 0.300000011920928955078125f;
                    if (_476 > 0.100000001490116119384765625f)
                    {
                        light = 0.2199999988079071044921875f + (0.7799999713897705078125f * exp((-cloud_density(_474 + (_358 * 140.0f), uniforms_1_m0.water_params.x)) * 3.2000000476837158203125f));
                    }
                    sample_color = lerp(float3(0.17000000178813934326171875f, 0.20999999344348907470703125f, 0.300000011920928955078125f), float3(0.819999992847442626953125f, 0.790000021457672119140625f, 0.7400000095367431640625f), light.xxx);
                    sample_color += (float3(1.0f, 0.7799999713897705078125f, 0.519999980926513671875f) * ((light * 0.180000007152557373046875f) + ((pow(max(dot(_387, _358), 0.0f), 8.0f) * (1.0f - _476)) * 0.3499999940395355224609375f)));
                    float _510 = 1.0f - exp(((-_476) * _452) * 0.0035000001080334186553955078125f);
                    scattered += (sample_color * (_510 * transmittance));
                    transmittance *= (1.0f - _510);
                    if (transmittance < 0.014999999664723873138427734375f)
                    {
                        break;
                    }
                }
                i++;
                continue;
            }
            color = (color * transmittance) + scattered;
        }
    }
    uint2 _534 = uint2(_277.clip.xy);
    color += (((((_332[((_534.y % 4u) * 4u) + (_534.x % 4u)] + 0.5f) / 16.0f) - 0.5f) * 1.5f) / 255.0f).xxx;
    _284 = float4(color, 1.0f);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    uv = stage_input.uv;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._284 = _284;
    return stage_output;
}
