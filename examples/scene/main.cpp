// Tide is a tiny fixed-step sailing scene. No third-party assets or window required.
#include <chrono>
#include <cstdint>
#include <csignal>
#include <cstdlib>
#include <fstream>
#include <iostream>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

using uint = std::uint32_t;
using Bytes = std::vector<unsigned char>;
constexpr int width = 640, height = 360;
std::vector<uint> image(width * height);
struct Scene { int sail, drift; uint seed; int variation; };
#include "tide.hlsl"

// PNG with uncompressed DEFLATE blocks so the executable is the complete package.
void put32(Bytes& data, uint v) {
    for (int i = 24; i >= 0; i -= 8) data.push_back(static_cast<unsigned char>(v >> i));
}
void chunk(Bytes& out, const char* type, const Bytes& data) {
    put32(out, uint(data.size()));
    const auto start = out.size();
    out.insert(out.end(), type, type + 4);
    out.insert(out.end(), data.begin(), data.end());
    uint crc = ~0u;
    for (auto i = start; i < out.size(); ++i) {
        crc ^= out[i];
        for (int bit = 0; bit < 8; ++bit) crc = (crc >> 1) ^ ((crc & 1) ? 0xedb88320u : 0u);
    }
    put32(out, ~crc);
}
void capture() {
    Bytes out{137,80,78,71,13,10,26,10}, header, data{120,1};
    put32(header, width);
    put32(header, height);
    header.insert(header.end(), {8,6,0,0,0});
    chunk(out, "IHDR", header);
    uint a = 1, b = 0;
    auto push = [&](unsigned char v) {
        data.push_back(v);
        a = (a + v) % 65521;
        b = (b + a) % 65521;
    };
    for (int y = 0; y < height; ++y) {
        constexpr uint len = 1 + width * 4;
        data.push_back(y == height - 1);
        for (auto n : {len, ~len}) {
            data.push_back(static_cast<unsigned char>(n));
            data.push_back(static_cast<unsigned char>(n >> 8));
        }
        push(0);
        for (int x = 0; x < width; ++x)
            for (int s = 0; s < 32; s += 8)
                push(static_cast<unsigned char>(image[y * width + x] >> s));
    }
    put32(data, (b << 16) | a);
    chunk(out, "IDAT", data);
    chunk(out, "IEND", {});
    std::ofstream file("screen.png", std::ios::binary);
    file.write(reinterpret_cast<const char*>(out.data()), out.size());
    if (!file) throw std::runtime_error("screenshot write failed");
}

#ifdef _WIN32
#include "hardware.hpp"
#else
#include <sys/resource.h>
#endif

double reference(const Scene& scene) {
    using namespace std::chrono;
    const auto begin = steady_clock::now();
    for (int y = 0; y < height; ++y)
        for (int x = 0; x < width; ++x)
            image[y * width + x] = ocean(x,y,scene.sail,scene.drift,scene.seed,scene.variation);
    return duration<double, std::milli>(steady_clock::now() - begin).count();
}

int setting(const char* key, int fallback) {
    const char* text = std::getenv(key);
    return text ? std::stoi(text) : fallback;
}
int main(int argc, char** argv) try {
    const std::string mode = argc > 1 ? argv[1] : "pass";
    const bool hardware = argc > 2 && std::string(argv[2]) == "gpu";
    if (mode == "shaders") {
#ifdef _WIN32
        compileShader();
#endif
        return 0;
    }
    if (mode == "crash") {
#ifdef _WIN32
        SetErrorMode(SEM_NOGPFAULTERRORBOX);
        SetUnhandledExceptionFilter(writeDump);
        RaiseException(EXCEPTION_ILLEGAL_INSTRUCTION, EXCEPTION_NONCONTINUABLE, 0, nullptr);
#else
        const rlimit limit{0,0};
        setrlimit(RLIMIT_CORE, &limit);
        std::raise(SIGSEGV);
#endif
        return 2;
    }
    if (mode == "timeout") std::this_thread::sleep_for(std::chrono::minutes(2));
    const int warmup = setting("SMELTER_GAME_WARMUP", 5);
    const int time = setting("SMELTER_GAME_TIME_MS", 1000);
    const auto seed = uint(setting("SMELTER_GAME_SEED", 42));
    if (time < 0 || time > 60000 || warmup < 0 || warmup > 1000) return 3;
    Scene state{138,0,seed,mode == "visual"};
    for (int tick = 0; tick < time / 10; ++tick) {
        state.sail = (state.sail + 1) % width;
        state.drift = abs(tick % 28 - 14) / 3;
    }
    std::ofstream frames("frames.jsonl");
    if (hardware) {
#ifdef _WIN32
        Device gpu(state);
        for (int i = -warmup; i < 15; ++i) {
            double ms = gpu.frame();
            if (i >= 0) frames << "{\"event\":\"frame\",\"ms\":" << ms << "}\n";
        }
        gpu.read();
#else
        throw std::runtime_error("The Direct3D probe requires Windows");
#endif
    } else {
        for (int i = -warmup; i < 15; ++i) {
            double ms = reference(state);
            if (i >= 0) frames << "{\"event\":\"frame\",\"ms\":" << ms << "}\n";
        }
    }
    capture();
    std::cout << "Tide at " << time << " ms, seed " << seed << ", warmup " << warmup << '\n';
    return frames ? 0 : 1;
} catch (const std::exception& e) {
    std::cerr << e.what() << '\n';
    return 1;
}
