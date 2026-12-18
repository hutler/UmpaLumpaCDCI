// The same integer fragment routine runs on hardware and on headless CI.
uint noise(uint a) {
    a ^= a >> 16;
    a *= 0x7feb352du;
    a ^= a >> 15;
    return a;
}
uint blend(uint a, uint b, int t) {
    uint u = uint(t), v = 256u - u;
    uint rb = ((a & 0xff00ffu) * v + (b & 0xff00ffu) * u) >> 8;
    uint g = ((a & 0x00ff00u) * v + (b & 0x00ff00u) * u) >> 8;
    return (rb & 0xff00ffu) | (g & 0x00ff00u);
}
uint ocean(int x, int y, int boat, int bob, uint seed, int changed) {
    int dx = x - 440;
    int dy = y - 156;
    uint c = y < 130 ? blend(0x111638, 0x935785, y * 255 / 130)
                     : blend(0x935785, 0xffb06b, (y - 130) * 255 / 230);
    if (y < 110 && noise(uint(x + y * 640) + seed) % 491u == 0u) c = 0xffecbc;
    if (dx * dx + dy * dy < 63 * 63) c = 0xffe6a3;
    for (int i = 0; i < 3; i++) {
        int u = x + i * 139;
        int ridge = 216 + i * 12;
        for (int w = 128; w >= 4; w /= 2) {
            uint p = uint(u / w) + seed + uint(i * 151);
            int a = int(noise(p) % uint(w)), b = int(noise(p + 1u) % uint(w));
            ridge -= (a * (w - u % w) + b * (u % w)) / (w * 2);
        }
        if (y >= ridge) c = i == 0 ? 0x955477 : (i == 1 ? 0x503965 : 0x262749);
    }
    if (y >= 227) {
        int d = y - 227;
        c = blend(0x418294, 0x101833, d * 255 / 132);
        uint wave = noise(uint(x / (6 + d / 12) + y * 137 + boat / 3));
        if (wave % 7u == 0u) c = blend(c, 0x80e2d4, 53);
        if (abs(dx) < 14 + d / 3 + int(wave % 49u) && wave % 4u != 0u)
            c = blend(0xffdf80, 0xde6274, d * 255 / 132);
    }
    int s = x - boat, h = 263 + bob - y;
    if (h >= 0 && h <= 19 && abs(s) <= 46 + h) c = 0x11162f;
    if (h >= 17 && h <= 104 && abs(s) < 2) c = 0x191b36;
    if (h >= 27 && h < 99 && s < -3 && -s * 4 < (103 - h) * 3)
        c = changed != 0 ? 0x16e6b2 : 0xff754f;
    if (h >= 27 && h < 89 && s > 3 && s * 4 < (94 - h) * 3) c = 0xffdfac;
    return 0xff000000u | ((c & 255u) << 16) | (c & 65280u) | (c >> 16);
}
#ifndef __cplusplus
cbuffer Scene : register(b0) { int sail; int drift; uint randomSeed; int variation; };
RWStructuredBuffer<uint> pixels : register(u0);
[numthreads(8,8,1)]
void main(uint3 id : SV_DispatchThreadID) {
    pixels[id.y * 640 + id.x] = ocean(int(id.x), int(id.y), sail, drift, randomSeed, variation);
}
#endif
