Texture2DArray<float> atlas : register(t0);

cbuffer Frame : register(b0) {
    uint stripeRows;
    uint fullRange;
    uint matrixId;
    uint primaries;
    uint transferId;
    uint linearOutput;
    float whiteScale;
    uint nv12Width;
    uint4 layers;
    uint4 planeHeights;
};

float4 vertex(uint id : SV_VertexID) : SV_Position {
    return float4(id == 1 ? 3.0 : -1.0, id == 2 ? -3.0 : 1.0, 0.0, 1.0);
}

float3 toLinear(float3 v) {
    if (transferId == 13) {
        float3 magnitude = abs(v);
        return sign(v) * lerp(magnitude / 12.92, pow((magnitude + 0.055) / 1.055, 2.4),
                              step(0.04045, magnitude));
    }
    v = saturate(v);
    return lerp(v / 4.5, pow((v + 0.099) / 1.099, 1.0 / 0.45), step(0.081, v));
}

float2 readChroma(int2 pos, int height, int layer) {
    // Clamp at each stripe's own edge, before looking up either channel.
    pos = clamp(pos, int2(0, 0), int2(int(nv12Width) / 2 - 1, height / 2 - 1));
#ifdef HU_PLANAR_420
    // OpenH264 uploads the unmodified Cb and Cr rows side by side.
    int4 p = int4(pos.x, height + pos.y, layer, 0);
    return float2(atlas.Load(p), atlas.Load(p + int4(int(nv12Width) / 2, 0, 0, 0)));
#else
    int4 p = int4(pos.x * 2, height + pos.y, layer, 0);
    return float2(atlas.Load(p), atlas.Load(p + int4(1, 0, 0, 0)));
#endif
}

// Catmull-Rom at the two quarter-pixel phases of 2x upsampling. Limit
// each axis to its two bracketing samples to prevent colored overshoot.
float2 interpolate(float2 p0, float2 p1, float2 p2, float2 p3, float t) {
    float4 w = float4(-9.0, 111.0, 29.0, -3.0) / 128.0;
    if (t > 0.5) w = w.wzyx;
    float2 value = w.x * p0 + w.y * p1 + w.z * p2 + w.w * p3;
    return clamp(value, min(p1, p2), max(p1, p2));
}

float2 chromaRow(int2 a, int height, int layer, float t) {
    return interpolate(readChroma(a - int2(1, 0), height, layer),
                       readChroma(a, height, layer),
                       readChroma(a + int2(1, 0), height, layer),
                       readChroma(a + int2(2, 0), height, layer), t);
}

float4 color(float4 position : SV_Position) : SV_Target {
    int x = int(position.x), yPosition = int(position.y);
    int stripe = yPosition / stripeRows;
    int row = yPosition - stripe * stripeRows;
    int layer = layers[stripe];
    int planeRows = planeHeights[stripe];
    float y = atlas.Load(int4(x, row, layer, 0));
    float u, v;
    [branch] if (nv12Width > 0) {
        // Preserve the full-resolution luma, reconstruct only the chroma.
        float2 pos = (float2(x, row) - 0.5) * 0.5;
        int2 a = int2(floor(pos));
        float2 f = frac(pos);
        float2 uv = interpolate(chromaRow(a - int2(0, 1), planeRows, layer, f.x),
                                chromaRow(a, planeRows, layer, f.x),
                                chromaRow(a + int2(0, 1), planeRows, layer, f.x),
                                chromaRow(a + int2(0, 2), planeRows, layer, f.x), f.y);
        uv = uv * 255.0 - 128.0;
        u = uv.x;
        v = uv.y;
    } else {
        u = atlas.Load(int4(x, row + planeRows, layer, 0)) * 255.0 - 128.0;
        v = atlas.Load(int4(x, row + 2 * planeRows, layer, 0)) * 255.0 - 128.0;
    }
    if (fullRange != 0) {
        u /= 255.0;
        v /= 255.0;
    } else {
        y = (y * 255.0 - 16.0) / 219.0;
        u /= 224.0;
        v /= 224.0;
    }
    float kr = matrixId == 6 ? 0.299 : matrixId == 9 ? 0.2627 : 0.2126;
    float kb = matrixId == 6 ? 0.114 : matrixId == 9 ? 0.0593 : 0.0722;
    float kg = 1.0 - kr - kb;
    float r = y + (2.0 - 2.0 * kr) * v;
    float b = y + (2.0 - 2.0 * kb) * u;
    float g = (y - kr * r - kb * b) / kg;
    float3 source = float3(r, g, b);
    if (linearOutput != 0 && primaries == 12 && transferId == 13 && matrixId == 1 && fullRange != 0) {
        // The 8-bit Apple SDR desktop is bounded in encoded Display P3.
        // Filter codec overshoot in that gamut before entering linear scRGB.
        source = saturate(source);
    }
    float3 rgb = toLinear(source);
    if (primaries == 12) {
        // Display P3 (D65) in linear sRGB coordinates.
        rgb = mul(float3x3(1.22494, -0.22494, 0.0,
                         -0.04206, 1.04206, 0.0,
                         -0.01964, -0.07865, 1.09829), rgb);
    }
    // The scRGB FP16 swap chain takes extended linear Rec.709, including
    // negative and >1 components which represent colors outside sRGB.
    if (linearOutput != 0) return float4(whiteScale * rgb, 1.0);
    rgb = saturate(rgb);
    return float4(lerp(rgb * 12.92, 1.055 * pow(rgb, 1.0 / 2.4) - 0.055, step(0.0031308, rgb)), 1.0);
}
