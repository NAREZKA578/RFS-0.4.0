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


static float4 gl_Position;
static float2 position;
static float2 tex_coord;
static float4 color;
static float4 params;
static float4 color_1;
static float2 local;
static float2 half_size;
static float radius;
static float thickness;

struct SPIRV_Cross_Input
{
    float2 position : TEXCOORD0;
    float2 tex_coord : TEXCOORD1;
    float4 color : TEXCOORD2;
    float4 params : TEXCOORD3;
};

struct SPIRV_Cross_Output
{
    float4 color_1 : TEXCOORD0;
    float2 local : TEXCOORD1;
    float2 half_size : TEXCOORD2;
    float radius : TEXCOORD3;
    float thickness : TEXCOORD4;
    float4 gl_Position : SV_Position;
};

void vert_main()
{
    VsOut _out = _67;
    VsIn _35 = { position, tex_coord, color, params };
    _out.clip_position = mul(float4(_35.position, 0.0f, 1.0f), uniforms_1_m0.projection);
    _out.color = _35.color;
    _out.half_size = _35.params.xy;
    _out.radius = _35.params.z;
    _out.thickness = _35.params.w;
    _out.local = ((_35.tex_coord - 0.5f.xx) * _35.params.xy) * 2.0f;
    gl_Position = _out.clip_position;
    gl_Position.y = -gl_Position.y;
    color_1 = _out.color;
    local = _out.local;
    half_size = _out.half_size;
    radius = _out.radius;
    thickness = _out.thickness;
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    position = stage_input.position;
    tex_coord = stage_input.tex_coord;
    color = stage_input.color;
    params = stage_input.params;
    vert_main();
    SPIRV_Cross_Output stage_output;
    stage_output.gl_Position = gl_Position;
    stage_output.color_1 = color_1;
    stage_output.local = local;
    stage_output.half_size = half_size;
    stage_output.radius = radius;
    stage_output.thickness = thickness;
    return stage_output;
}
