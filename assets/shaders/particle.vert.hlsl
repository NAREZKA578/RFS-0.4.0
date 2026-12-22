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

static float4 gl_Position;
static int gl_InstanceIndex;
static float3 corner;
static float2 uv;
static float4 color;

struct SPIRV_Cross_Input
{
    float3 corner : TEXCOORD0;
    uint gl_InstanceIndex : SV_InstanceID;
};

struct SPIRV_Cross_Output
{
    float2 uv : TEXCOORD0;
    float4 color : TEXCOORD1;
    float4 gl_Position : SV_Position;
};

void vert_main()
{
    VsOutput _output = _41;
    Particle _46;
    _46.position = asfloat(particles.Load3(uint(gl_InstanceIndex) * 96 + 0));
    _46.velocity = asfloat(particles.Load3(uint(gl_InstanceIndex) * 96 + 16));
    _46.size = asfloat(particles.Load2(uint(gl_InstanceIndex) * 96 + 32));
    _46.color = asfloat(particles.Load4(uint(gl_InstanceIndex) * 96 + 48));
    _46.lifetime = asfloat(particles.Load(uint(gl_InstanceIndex) * 96 + 64));
    _46.max_lifetime = asfloat(particles.Load(uint(gl_InstanceIndex) * 96 + 68));
    _46.rotation = asfloat(particles.Load(uint(gl_InstanceIndex) * 96 + 72));
    _46.rotation_speed = asfloat(particles.Load(uint(gl_InstanceIndex) * 96 + 76));
    _46.texture_index = particles.Load(uint(gl_InstanceIndex) * 96 + 80);
    _46.emitter_id = particles.Load(uint(gl_InstanceIndex) * 96 + 84);
    _output.clip_position = mul(float4((_46.position + (camera_1_m0.camera_right.xyz * (corner.x * _46.size.x))) + (camera_1_m0.camera_up.xyz * (corner.y * _46.size.y)), 1.0f), camera_1_m0.view_proj);
    _output.uv = (corner.xy * 0.5f) + 0.5f.xx;
    _output.color = _46.color;
    gl_Position = _output.clip_position;
    gl_Position.y = -gl_Position.y;
    uv = _output.uv;
    color = _output.color;
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_InstanceIndex = int(stage_input.gl_InstanceIndex);
    corner = stage_input.corner;
    vert_main();
    SPIRV_Cross_Output stage_output;
    stage_output.gl_Position = gl_Position;
    stage_output.uv = uv;
    stage_output.color = color;
    return stage_output;
}
