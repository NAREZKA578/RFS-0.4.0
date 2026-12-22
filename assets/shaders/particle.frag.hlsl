struct CameraUniforms
{
    row_major float4x4 view_proj;
    float4 camera_right;
    float4 camera_up;
};

struct Particle
{
    float3 position;
    float3 velocity;
    float2 size;
    float4 color;
    float lifetime;
    float max_lifetime;
    float rotation;
    float rotation_speed;
    uint texture_index;
    uint emitter_id;
};

struct VsOutput
{
    float4 clip_position;
    float2 uv;
    float4 color;
};

static const VsOutput _41 = { 0.0f.xxxx, 0.0f.xx, 0.0f.xxxx };

cbuffer camera : register(b0)
{
    CameraUniforms camera_1_m0 : packoffset(c0);
};

ByteAddressBuffer particles : register(t1);

static float4 gl_FragCoord;
static float2 uv;
static float4 color;
static float4 _101;

struct SPIRV_Cross_Input
{
    float2 uv : TEXCOORD0;
    float4 color : TEXCOORD1;
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _101 : SV_Target0;
};

void frag_main()
{
    float4 color_1 = 0.0f.xxxx;
    VsOutput _92 = { gl_FragCoord, uv, color };
    color_1 = _92.color;
    color_1.w *= (1.0f - smoothstep(0.300000011920928955078125f, 0.5f, length((_92.uv - 0.5f.xx) * 2.0f)));
    _101 = color_1;
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    uv = stage_input.uv;
    color = stage_input.color;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._101 = _101;
    return stage_output;
}
