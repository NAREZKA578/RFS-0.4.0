struct Uniforms
{
    row_major float4x4 mvp;
    float4 light_dir;
    float4 light_color;
    float4 ambient;
};

struct VsIn
{
    float3 position;
    float3 normal;
    float2 tex_coord;
    float4 color;
};

struct VsOut
{
    float4 clip;
    float3 normal;
    float2 tex_coord;
    float4 color;
    float3 light_dir;
};

static const VsOut _44 = { 0.0f.xxxx, 0.0f.xxx, 0.0f.xx, 0.0f.xxxx, 0.0f.xxx };

cbuffer uniforms : register(b0)
{
    Uniforms uniforms_1_m0 : packoffset(c0);
};


static float4 gl_Position;
static float3 position;
static float3 normal;
static float2 tex_coord;
static float4 color;
static float3 normal_1;
static float2 tex_coord_1;
static float4 color_1;
static float3 light_dir;

struct SPIRV_Cross_Input
{
    float3 position : TEXCOORD0;
    float3 normal : TEXCOORD1;
    float2 tex_coord : TEXCOORD3;
    float4 color : TEXCOORD4;
};

struct SPIRV_Cross_Output
{
    float3 normal_1 : TEXCOORD0;
    float2 tex_coord_1 : TEXCOORD1;
    float4 color_1 : TEXCOORD2;
    float3 light_dir : TEXCOORD3;
    float4 gl_Position : SV_Position;
};

void vert_main()
{
    VsOut _out = _44;
    VsIn _15 = { position, normal, tex_coord, color };
    _out.clip = mul(float4(_15.position, 1.0f), uniforms_1_m0.mvp);
    _out.normal = _15.normal;
    _out.tex_coord = _15.tex_coord;
    _out.color = _15.color;
    _out.light_dir = normalize(uniforms_1_m0.light_dir.xyz);
    gl_Position = _out.clip;
    gl_Position.y = -gl_Position.y;
    normal_1 = _out.normal;
    tex_coord_1 = _out.tex_coord;
    color_1 = _out.color;
    light_dir = _out.light_dir;
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    position = stage_input.position;
    normal = stage_input.normal;
    tex_coord = stage_input.tex_coord;
    color = stage_input.color;
    vert_main();
    SPIRV_Cross_Output stage_output;
    stage_output.gl_Position = gl_Position;
    stage_output.normal_1 = normal_1;
    stage_output.tex_coord_1 = tex_coord_1;
    stage_output.color_1 = color_1;
    stage_output.light_dir = light_dir;
    return stage_output;
}
