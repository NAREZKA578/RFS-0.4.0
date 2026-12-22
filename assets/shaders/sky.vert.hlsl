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


static float4 gl_Position;
static int gl_VertexIndex;
static float2 uv;

struct SPIRV_Cross_Input
{
    uint gl_VertexIndex : SV_VertexID;
};

struct SPIRV_Cross_Output
{
    float2 uv : TEXCOORD0;
    float4 gl_Position : SV_Position;
};

void vert_main()
{
    VsOut _out = _253;
    _out.clip = float4(_248[uint(gl_VertexIndex)], 0.0f, 1.0f);
    _out.uv = float2((_248[uint(gl_VertexIndex)].x * 0.5f) + 0.5f, (_248[uint(gl_VertexIndex)].y * 0.5f) + 0.5f);
    gl_Position = _out.clip;
    gl_Position.y = -gl_Position.y;
    uv = _out.uv;
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_VertexIndex = int(stage_input.gl_VertexIndex);
    vert_main();
    SPIRV_Cross_Output stage_output;
    stage_output.gl_Position = gl_Position;
    stage_output.uv = uv;
    return stage_output;
}
