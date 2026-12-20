#include <windows.h>
#include <shlobj.h>
#include <wrl.h>
#include <cstdio>
using Microsoft::WRL::ComPtr;

// Test the extension directly on CI and via the registered COM server on Windows 11.
int wmain(int argc, wchar_t** argv) {
    if (FAILED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED))) return 1;
    CLSID id;
    CLSIDFromString(L"{C47963D6-58D5-4ACF-A249-D2ED0A084018}", &id);
    ComPtr<IExplorerCommand> command;
    HRESULT hr;
    if (argc == 2) {
        HMODULE lib = LoadLibraryW(argv[1]);
        if (!lib) {
            printf("DLL load failed: %lu\n", GetLastError());
            return 2;
        }
        auto getClass = reinterpret_cast<decltype(&DllGetClassObject)>(GetProcAddress(lib, "DllGetClassObject"));
        if (!getClass) return 3;
        ComPtr<IClassFactory> factory;
        hr = getClass(id, IID_PPV_ARGS(&factory));
        if (SUCCEEDED(hr)) hr = factory->CreateInstance(nullptr, IID_PPV_ARGS(&command));
    } else {
        hr = CoCreateInstance(id, nullptr, CLSCTX_ALL, IID_PPV_ARGS(&command));
    }
    if (FAILED(hr)) {
        printf("Explorer command activation failed: 0x%08lx\n", hr);
        return 4;
    }
    PWSTR title = nullptr;
    if (FAILED(command->GetTitle(nullptr, &title)) || !title || wcscmp(title, L"Hayatty で開く")) return 5;
    CoTaskMemFree(title);
    PWSTR icon = nullptr;
    if (FAILED(command->GetIcon(nullptr, &icon)) || !icon || !wcsstr(icon, L"hayatty.exe,0")) return 6;
    CoTaskMemFree(icon);
    EXPCMDSTATE state;
    if (FAILED(command->GetState(nullptr, FALSE, &state))) return 7;
    printf("Hayatty command activated, state=%lu\n", static_cast<unsigned long>(state));
    command.Reset();
    CoUninitialize();
    return 0;
}
