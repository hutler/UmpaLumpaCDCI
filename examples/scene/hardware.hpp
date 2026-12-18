#pragma once
#define NOMINMAX
#include <windows.h>
#include <dbghelp.h>
#include <d3d11.h>
#include <d3dcompiler.h>
#include <dxgi1_6.h>
#include <wrl/client.h>
using Microsoft::WRL::ComPtr;

LONG WINAPI writeDump(EXCEPTION_POINTERS* error) {
    HANDLE file = CreateFileW(L"crash.dmp", GENERIC_WRITE, 0, nullptr, CREATE_NEW, 0, nullptr);
    if (file != INVALID_HANDLE_VALUE) {
        MINIDUMP_EXCEPTION_INFORMATION info{GetCurrentThreadId(), error, FALSE};
        MiniDumpWriteDump(GetCurrentProcess(), GetCurrentProcessId(), file, MiniDumpNormal,
                          &info, nullptr, nullptr);
        CloseHandle(file);
    }
    return EXCEPTION_EXECUTE_HANDLER;
}

#include "shader.hpp"
inline void check(HRESULT hr) {
    if (FAILED(hr)) throw std::runtime_error("D3D error " + std::to_string(hr));
}
ComPtr<ID3DBlob> compileShader() {
    ComPtr<ID3DBlob> code, errors;
    auto hr = D3DCompile(shader, sizeof(shader)-1, "tide.hlsl", nullptr, nullptr,
                         "main", "cs_5_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &errors);
    if (errors) std::cerr << static_cast<char*>(errors->GetBufferPointer());
    check(hr);
    return code;
}

class Device {
    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11DeviceContext> ctx;
    ComPtr<ID3D11Buffer> buffer, staging;
    ComPtr<ID3D11Query> begin, end, clock;
    template<class T> T result(ID3D11Query* query) {
        T value{};
        HRESULT hr;
        while ((hr = ctx->GetData(query, &value, sizeof(value), 0)) == S_FALSE)
            std::this_thread::yield();
        check(hr);
        return value;
    }
public:
    explicit Device(const Scene& scene) {
        ComPtr<IDXGIFactory6> factory;
        check(CreateDXGIFactory1(IID_PPV_ARGS(&factory)));
        ComPtr<IDXGIAdapter1> adapter;
        check(factory->EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                                                  IID_PPV_ARGS(&adapter)));
        DXGI_ADAPTER_DESC1 desc{};
        check(adapter->GetDesc1(&desc));
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) throw std::runtime_error("Hardware GPU required");
        check(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0,
                                nullptr, 0, D3D11_SDK_VERSION, &device, nullptr, &ctx));
        LARGE_INTEGER version{};
        check(adapter->CheckInterfaceSupport(__uuidof(IDXGIDevice), &version));
        char name[512]{};
        if (!WideCharToMultiByte(CP_UTF8, 0, desc.Description, -1, name, sizeof(name), nullptr, nullptr))
            throw std::runtime_error("GPU name unavailable");
        for (auto& ch : name) if (ch == '"' || ch == '\\') ch = '_';
        std::ofstream("adapter.json") << "{\"gpu\":\"" << name << "\",\"driver\":\""
            << HIWORD(version.HighPart) << '.' << LOWORD(version.HighPart) << '.'
            << HIWORD(version.LowPart) << '.' << LOWORD(version.LowPart) << "\"}";
        auto bytes = compileShader();
        ComPtr<ID3D11ComputeShader> cs;
        check(device->CreateComputeShader(bytes->GetBufferPointer(),bytes->GetBufferSize(),nullptr,&cs));
        ctx->CSSetShader(cs.Get(), nullptr, 0);
        D3D11_BUFFER_DESC b{};
        b.ByteWidth = sizeof(Scene);
        b.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
        D3D11_SUBRESOURCE_DATA data{&scene,0,0};
        ComPtr<ID3D11Buffer> constants;
        check(device->CreateBuffer(&b, &data, &constants));
        ctx->CSSetConstantBuffers(0,1,constants.GetAddressOf());
        b.ByteWidth = width * height * 4;
        b.BindFlags = D3D11_BIND_UNORDERED_ACCESS;
        b.MiscFlags = D3D11_RESOURCE_MISC_BUFFER_STRUCTURED;
        b.StructureByteStride = 4;
        check(device->CreateBuffer(&b,nullptr,&buffer));
        ComPtr<ID3D11UnorderedAccessView> view;
        check(device->CreateUnorderedAccessView(buffer.Get(),nullptr,&view));
        ctx->CSSetUnorderedAccessViews(0,1,view.GetAddressOf(),nullptr);
        b.Usage = D3D11_USAGE_STAGING;
        b.BindFlags = b.MiscFlags = b.StructureByteStride = 0;
        b.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        check(device->CreateBuffer(&b,nullptr,&staging));
        D3D11_QUERY_DESC q{D3D11_QUERY_TIMESTAMP,0};
        check(device->CreateQuery(&q,&begin));
        check(device->CreateQuery(&q,&end));
        q.Query = D3D11_QUERY_TIMESTAMP_DISJOINT;
        check(device->CreateQuery(&q,&clock));
    }
    double frame() {
        for (int attempt = 0; attempt < 5; ++attempt) {
            ctx->Begin(clock.Get());
            ctx->End(begin.Get());
            ctx->Dispatch(width/8,height/8,1);
            ctx->End(end.Get());
            ctx->End(clock.Get());
            auto stamp = result<D3D11_QUERY_DATA_TIMESTAMP_DISJOINT>(clock.Get());
            auto a = result<UINT64>(begin.Get()), b = result<UINT64>(end.Get());
            if (!stamp.Disjoint && stamp.Frequency && b > a)
                return 1000. * (b-a) / stamp.Frequency;
        }
        throw std::runtime_error("No stable GPU timestamps");
    }
    void read() {
        ctx->CopyResource(staging.Get(),buffer.Get());
        D3D11_MAPPED_SUBRESOURCE mapped{};
        check(ctx->Map(staging.Get(),0,D3D11_MAP_READ,0,&mapped));
        memcpy(image.data(),mapped.pData,image.size() * 4);
        ctx->Unmap(staging.Get(),0);
    }
};
