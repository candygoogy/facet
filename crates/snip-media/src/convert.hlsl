// The frame conversion draw of convert.rs. facet-video embeds it compiled (convert_vs.dxbc,
// convert_ps.dxbc), so it never loads the HLSL compiler; after a change here, write the new
// bytecode with convert.rs's test `the_embedded_bytecode_is_the_sources` (see there).

Texture2D<float4> src : register(t0);
SamplerState smooth : register(s0);
cbuffer Params : register(b0) {
    float2 origin;     // source texel at the content's top-left corner
    float2 step;       // source texels per destination pixel
    float2 dst_origin; // destination pixel of the content's top-left corner
    float2 src_size;   // the source texture's size in texels
    float2 src_end;    // source texel just past the content's bottom-right corner
    float white;       // scRGB value of SDR white; 0 keeps the colours as they are
    float filtered;    // 1: sample with filtering (scaling); 0: one texel per pixel
};

void vs(uint id : SV_VertexID, out float4 pos : SV_Position) {
    float2 uv = float2((id << 1) & 2, id & 2);
    pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
}

float encode(float v) {
    return v <= 0.0031308 ? 12.92 * v : 1.055 * pow(v, 1.0 / 2.4) - 0.055;
}

float4 ps(float4 pos : SV_Position) : SV_Target {
    float2 p = (pos.xy - dst_origin) * step + origin;
    float4 c;
    if (filtered > 0.5) {
        p = clamp(p, origin + 0.5, src_end - 0.5);
        c = src.SampleLevel(smooth, p / src_size, 0);
    } else {
        c = src.Load(int3(p, 0));
    }
    if (white > 0) {
        float3 v = saturate(c.rgb / white);
        c = float4(encode(v.r), encode(v.g), encode(v.b), saturate(c.a));
    }
    return c;
}
