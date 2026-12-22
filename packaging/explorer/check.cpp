#include <windows.h>
#include <shlobj.h>
#include <wrl.h>
#include <cstdio>
#include "language.h"
using Microsoft::WRL::ComPtr;
#ifdef HAYATTY_STORE
#include <shlwapi.h>
#include <filesystem>
#include "store.h"

static bool checkStore() {
    namespace fs = std::filesystem;
    const auto temp = fs::temp_directory_path() / (L"Hayatty 連携 " + std::to_wstring(GetCurrentProcessId()));
    if (!fs::create_directory(temp)) return false;
    struct Cleanup {
        fs::path temp;
        ~Cleanup() { fs::remove_all(temp); }
    } cleanup{temp};
    const auto state = temp.wstring() + L"\\";
    const auto path = state + L"Hayatty (Microsoft Store).lnk";
    const auto other = state + L"Hayatty.lnk";
    for (DWORD choice : {1u, 2u, 0u}) {
        if (store::saveLanguage(state, choice) != S_OK || store::displayLanguage(state) != choice ||
            store::saveLanguage(state, choice) != S_FALSE) return false;
    }
    if (store::saveLanguage(state, 3) != E_INVALIDARG) return false;
    auto desktop = [&](DWORD action) { return store::desktop(state, path, temp.wstring(), action); };
    if (desktop(0) != S_FALSE || store::menu(state, 0) != S_FALSE ||
        desktop(1) != S_OK || desktop(0) != S_OK || store::menu(state, 0) != S_FALSE) return false;
    {
        ComPtr<IShellLinkW> link;
        ComPtr<IPersistFile> persist;
        wchar_t target[MAX_PATH];
        if (FAILED(CoCreateInstance(CLSID_ShellLink, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&link))) ||
            FAILED(link.As(&persist)) || FAILED(persist->Load(path.c_str(), STGM_READ)) ||
            link->GetPath(target, ARRAYSIZE(target), nullptr, 0) != S_OK ||
            !fs::equivalent(temp, target)) return false;
    }
    if (store::menu(state, 1) != S_OK || desktop(2) != S_OK || fs::exists(path) ||
        store::menu(state, 0) != S_OK || store::menu(state, 2) != S_OK ||
        store::menu(state, 0) != S_FALSE || desktop(1) != S_OK) return false;
    fs::rename(path, other);
    fs::copy_file(other, path);
    if (desktop(0) != S_FALSE || desktop(1) != HRESULT_FROM_WIN32(ERROR_FILE_EXISTS) ||
        desktop(2) != S_FALSE || !fs::exists(other) || !fs::exists(path)) return false;
    fs::remove(path);
    fs::rename(other, path);
    if (desktop(0) != S_OK) return false;
    fs::resize_file(path, 5);
    return desktop(0) == S_FALSE && desktop(2) == S_FALSE && fs::file_size(path) == 5;
}
#endif

// Test the extension directly on CI and via the registered COM server on Windows 11.
int wmain(int argc, wchar_t** argv) {
    if (FAILED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED))) return 1;
    if (!language::japanese(L"fr\0JA-jp\0en\0") || language::japanese(L"en-US\0ja\0") ||
        language::japanese(L"javanese\0fr\0") || language::japanese(L"")) return 10;
    CLSID id;
#ifdef HAYATTY_STORE
    CLSIDFromString(L"{BA38361A-5C5C-40BA-B8DA-9850502A9979}", &id);
    const auto ja = L"Hayatty で開く (Microsoft Store)";
    const auto en = L"Open with Hayatty (Microsoft Store)";
#else
    CLSIDFromString(L"{C47963D6-58D5-4ACF-A249-D2ED0A084018}", &id);
    const auto ja = L"Hayatty で開く";
    const auto en = L"Open with Hayatty";
#endif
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
#ifdef HAYATTY_STORE
        if (!GetProcAddress(lib, "HayattyIntegration") || !checkStore()) return 8;
#endif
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
    if (FAILED(command->GetTitle(nullptr, &title)) || !title ||
        (wcscmp(title, ja) && wcscmp(title, en))) return 5;
#ifdef HAYATTY_STORE
    if (argc == 2 && wcscmp(title, language::automatic() ? ja : en)) return 11;
#endif
    CoTaskMemFree(title);
    PWSTR icon = nullptr;
    if (FAILED(command->GetIcon(nullptr, &icon)) || !icon || !wcsstr(icon, L"hayatty.exe,0")) return 6;
    CoTaskMemFree(icon);
    EXPCMDSTATE state;
    if (FAILED(command->GetState(nullptr, FALSE, &state))) return 7;
#ifdef HAYATTY_STORE
    if (argc == 2 && (state != ECS_HIDDEN || command->Invoke(nullptr, nullptr) != E_ACCESSDENIED)) return 9;
#endif
    printf("Hayatty command activated, state=%lu\n", static_cast<unsigned long>(state));
    command.Reset();
    CoUninitialize();
    return 0;
}
