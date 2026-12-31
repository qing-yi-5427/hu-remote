// Lossless D3D11 NV12 -> packed R8 atlas. No range, transfer, primaries
// or matrix conversion here. The shared presentation shader does those once.
Texture2D<float> y_plane : register(t0);
Texture2D<float2> uv_plane : register(t1);

cbuffer Crop : register(b0) {
    uint left;
    uint top;
    uint width;
    uint height;
};

float pack_nv12(float4 position : SV_Position) : SV_Target {
    uint2 p = uint2(position.xy);
    if (p.y < height) {
        return y_plane.Load(int3(left + p.x, top + p.y, 0));
    }
    float2 uv = uv_plane.Load(int3((left + p.x) / 2, top / 2 + p.y - height, 0));
    return (p.x & 1) == 0 ? uv.x : uv.y;
}
