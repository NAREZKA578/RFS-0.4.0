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


static float4 gl_FragCoord;
static float3 normal;
static float2 tex_coord;
static float4 color;
static float3 light_dir;
static float4 _94;

struct SPIRV_Cross_Input
{
    float3 normal : TEXCOORD0;
    float2 tex_coord : TEXCOORD1;
    float4 color : TEXCOORD2;
    float3 light_dir : TEXCOORD3;
    float4 gl_FragCoord : SV_Position;
};

struct SPIRV_Cross_Output
{
    float4 _94 : SV_Target0;
};

void frag_main()
{
    float3 n = float3(0.0f, 1.0f, 0.0f);
    VsOut _83 = { gl_FragCoord, normal, tex_coord, color, light_dir };
    float _104 = dot(_83.normal, _83.normal);
    if ((_104 > 9.9999999600419720025001879548654e-13f) && (_104 == _104))
    {
        n = _83.normal * rsqrt(_104);
    }
    _94 = float4(_83.color.xyz * ((uniforms_1_m0.light_color.xyz * ((dot(n, _83.light_dir) * 0.5f) + 0.5f)) + uniforms_1_m0.ambient.xyz), _83.color.w);
}

SPIRV_Cross_Output main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    normal = stage_input.normal;
    tex_coord = stage_input.tex_coord;
    color = stage_input.color;
    light_dir = stage_input.light_dir;
    frag_main();
    SPIRV_Cross_Output stage_output;
    stage_output._94 = _94;
    return stage_output;
}
