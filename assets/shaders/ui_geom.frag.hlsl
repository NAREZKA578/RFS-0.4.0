struct UiUniforms
{
    row_major float4x4 projection;
};

struct VsIn
{
    float2 position;
    float2 tex_coord;
    float4 color;
    float4 params;
};

struct VsOut
{
    float4 clip_position;
    float4 color;
    float2 local;
    float2 half_size;
    float radius;
    float thickness;
};

static const VsOut _67 = { 0.0f.xxxx, 0.0f.xxxx, 0.0f.xx, 0.0f.xx, 0.0f, 0.0f };

cbuffer uniforms : register(b0)
{
    UiUniforms uniforms_1_m0 : packoffset(c0);
};


static float4 gl_FragCoord;
static float4 color;
static float2 local;
static float2 half_size;
static float radius;
static float thickness;
static float4 _128;

struct SPIRV_Cross_Input
{
    float4 color : TEXCOORD0;
    float2 local : TEXCOORD1;
    float2 half_size : TEXCOORD2;
    float radius : TEXCOORD3;
    float thickness : TEXCOORD4;
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _128 : SV_Target0;
};

float sdf_box(float2 p, float2 _half, float radius_1)
{
    float2 _25 = abs(p) - (_half - radius_1.xx);
    return (length(max(_25, 0.0f.xx)) + min(max(_25.x, _25.y), 0.0f)) - radius_1;
}

void frag_main()
{
    VsOut _114 = { gl_FragCoord, color, local, half_size, radius, thickness };
    if ((_114.radius <= 0.0f) && (_114.thickness <= 0.0f))
    {
        _128 = _114.color;
        return;
    }
    float _143 = sdf_box(_114.local, _114.half_size, _114.radius);
    if (_114.thickness <= 0.0f)
    {
        _128 = float4(_114.color.xyz, _114.color.w * clamp(0.5f - _143, 0.0f, 1.0f));
        return;
    }
    _128 = float4(_114.color.xyz, _114.color.w * (clamp(0.5f - _143, 0.0f, 1.0f) * clamp(0.5f + sdf_box(_114.local, max(_114.half_size - float2(_114.thickness, _114.thickness), 0.0f.xx), max(_114.radius - _114.thickness, 0.0f)), 0.0f, 1.0f)));
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    color = stage_input.color;
    local = stage_input.local;
    half_size = stage_input.half_size;
    radius = stage_input.radius;
    thickness = stage_input.thickness;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._128 = _128;
    return stage_output;
}
