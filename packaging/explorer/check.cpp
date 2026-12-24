#include <windows.h>
#include <shlobj.h>
#include <wrl.h>
#include <cstdio>
#include "language.h"
using Microsoft::WRL::ComPtr;
#ifdef HAYATTY_STORE
#include <shlwapi.h>
#include <filesystem>
#include <fstream>
#include "store.h"
namespace fs = std::filesystem;

// Packaging only sees the exit code, so one run names every broken rule.
static const char* group = "";
static const char* scenario = "";
static bool failed = false;

static void expect(bool ok, const char* rule) {
    if (ok) return;
    printf("Store check failed: %s, %s: %s\n", group, scenario, rule);
    failed = true;
}

static bool present(const fs::path& path) {
    return GetFileAttributesW(path.c_str()) != INVALID_FILE_ATTRIBUTES;
}

static store::File openFile(const fs::path& path, DWORD access) {
    HANDLE h = CreateFileW(path.c_str(), access, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        nullptr, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    return store::File(h == INVALID_HANDLE_VALUE ? nullptr : h, CloseHandle);
}

static store::Bytes contents(const fs::path& path) {
    const auto file = openFile(path, GENERIC_READ);
    store::Bytes data(file ? GetFileSize(file.get(), nullptr) : 0);
    DWORD count = 0;
    if (!data.empty()) ReadFile(file.get(), data.data(), static_cast<DWORD>(data.size()), &count, nullptr);
    data.resize(count);
    return data;
}

static bool newLink(ComPtr<IShellLinkW>& link, ComPtr<IPersistFile>& file) {
    return SUCCEEDED(CoCreateInstance(CLSID_ShellLink, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&link))) &&
        SUCCEEDED(link.As(&file));
}

static bool pointsAt(const fs::path& path, const std::wstring& target) {
    ComPtr<IShellLinkW> link;
    ComPtr<IPersistFile> file;
    PIDLIST_ABSOLUTE actual = nullptr, wanted = nullptr;
    const bool same = newLink(link, file) && SUCCEEDED(file->Load(path.c_str(), STGM_READ)) &&
        link->GetIDList(&actual) == S_OK &&
        SUCCEEDED(SHParseDisplayName(target.c_str(), nullptr, &wanted, 0, nullptr)) && ILIsEqual(actual, wanted);
    CoTaskMemFree(actual);
    CoTaskMemFree(wanted);
    return same;
}

// Create a shortcut without going through the setting.
static bool save(const fs::path& path, const std::wstring& target) {
    ComPtr<IShellLinkW> link;
    ComPtr<IPersistFile> file;
    PIDLIST_ABSOLUTE item = nullptr;
    const bool saved = newLink(link, file) &&
        SUCCEEDED(SHParseDisplayName(target.c_str(), nullptr, &item, 0, nullptr)) &&
        SUCCEEDED(link->SetIDList(item)) && SUCCEEDED(file->Save(path.c_str(), TRUE));
    CoTaskMemFree(item);
    return saved;
}

// Change the icon and comment, as the Properties dialog does.
static bool edit(const fs::path& path) {
    ComPtr<IShellLinkW> link;
    ComPtr<IPersistFile> file;
    const auto before = contents(path);
    return newLink(link, file) && SUCCEEDED(file->Load(path.c_str(), STGM_READWRITE)) &&
        SUCCEEDED(link->SetIconLocation(L"%SystemRoot%\\System32\\shell32.dll", 3)) &&
        SUCCEEDED(link->SetDescription(L"Edited")) && SUCCEEDED(file->Save(nullptr, TRUE)) &&
        contents(path) != before;
}

// The actions of HayattyIntegration.
enum Action : DWORD { query, enable, disable };

// The managed name in a temporary folder that stands in for the desktop.
struct Shortcut {
    const fs::path path;
    const std::wstring target;

    void expect(Action action, HRESULT wanted) const {
        const HRESULT hr = store::desktop(path, target, action);
        if (hr == wanted) return;
        const char* names[] = {"query", "enable", "disable"};
        printf("Store check failed: %s, %s: %s returned 0x%08lx, expected 0x%08lx\n",
            group, scenario, names[action], hr, wanted);
        failed = true;
    }
    // Shown as on, kept by enabling again and removed by disabling.
    void managed() const {
        const auto before = contents(path);
        expect(query, S_OK);
        expect(enable, S_OK);
        ::expect(contents(path) == before, "enabling again keeps the file");
        expect(disable, S_OK);
        ::expect(!present(path), "disabling removes the file");
        expect(query, S_FALSE);
        fs::remove(path); // in case disabling failed
    }
    // Shown as off, in the way of a new shortcut and never touched.
    void foreign() const {
        const auto before = contents(path);
        expect(query, S_FALSE);
        expect(enable, HRESULT_FROM_WIN32(ERROR_FILE_EXISTS));
        expect(disable, S_FALSE);
        ::expect(present(path) && contents(path) == before, "the file is unchanged");
    }
};

static void checkOwnShortcuts(const Shortcut& link, const fs::path& spare) {
    scenario = "new shortcut";
    link.expect(query, S_FALSE);
    link.expect(disable, S_FALSE);
    link.expect(enable, S_OK);
    expect(pointsAt(link.path, link.target), "the file is a shortcut to the target");
    link.managed();

    // Reinstalling the app removes its data but leaves the desktop alone.
    scenario = "shortcut without a record";
    expect(save(link.path, link.target), "save the shortcut");
    link.managed();

    scenario = "edited shortcut";
    link.expect(enable, S_OK);
    expect(edit(link.path), "edit the shortcut");
    link.managed();

    scenario = "shortcut restored from a copy";
    link.expect(enable, S_OK);
    fs::rename(link.path, spare);
    fs::copy_file(spare, link.path);
    link.managed();
    expect(fs::remove(spare), "the original remains");
}

static void checkOtherFiles(const Shortcut& link, const std::wstring& otherTarget) {
    scenario = "shortcut to another target";
    expect(save(link.path, otherTarget), "save the shortcut");
    link.foreign();
    fs::remove(link.path);

    scenario = "damaged shortcut";
    link.expect(enable, S_OK);
    fs::resize_file(link.path, 5);
    link.foreign();
    fs::remove(link.path);

    scenario = "text file";
    std::ofstream(link.path) << "Not a shortcut";
    link.foreign();
    fs::remove(link.path);

    scenario = "folder with the same name";
    fs::create_directory(link.path);
    link.foreign();
    fs::remove(link.path);
}

static void checkOpenFiles(const Shortcut& link) {
    // The name has to be free at once, even though the reader keeps the file open.
    scenario = "shortcut open in a reader";
    link.expect(enable, S_OK);
    const auto reader = openFile(link.path, GENERIC_READ);
    link.managed();

    scenario = "shortcut open in a writer";
    link.expect(enable, S_OK);
    auto writer = openFile(link.path, GENERIC_READ | GENERIC_WRITE);
    link.expect(query, S_OK);
    link.expect(enable, S_OK);
    link.expect(disable, HRESULT_FROM_WIN32(ERROR_SHARING_VIOLATION));
    writer.reset();
    link.managed();
}

// NTFS stores a vendor tag without its driver, so it can stand in for a cloud file.
static bool setTag(const fs::path& path, DWORD tag) {
    REPARSE_GUID_DATA_BUFFER data{};
    data.ReparseTag = tag;
    data.ReparseGuid = {0x8a1f6c52, 0x3d07, 0x4b9e, {0xa6, 0x41, 0x0e, 0x5d, 0x92, 0x7b, 0xc3, 0x18}};
    const auto file = openFile(path, GENERIC_WRITE);
    DWORD count;
    return file && DeviceIoControl(file.get(), FSCTL_SET_REPARSE_POINT, &data,
        REPARSE_GUID_DATA_BUFFER_HEADER_SIZE, nullptr, 0, &count, nullptr);
}

static void checkReparsePoints(const Shortcut& link, const fs::path& spare) {
    scenario = "shortcut with a reparse point";
    link.expect(enable, S_OK);
    expect(setTag(link.path, 0x00000346), "set the tag");
    link.managed();

    // Bit 29 marks tags that stand for another file, as symbolic links do.
    scenario = "reparse point that names another file";
    link.expect(enable, S_OK);
    expect(setTag(link.path, 0x20000346), "set the tag");
    link.foreign();
    fs::remove(link.path);

    scenario = "symbolic link";
    link.expect(enable, S_OK);
    fs::rename(link.path, spare);
    if (!CreateSymbolicLinkW(link.path.c_str(), spare.c_str(), SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE)) {
        expect(GetLastError() == ERROR_PRIVILEGE_NOT_HELD, "create the link");
        printf("Store check skipped: symbolic link: needs Developer Mode or administrator rights\n");
        fs::remove(spare);
        return;
    }
    const auto before = contents(spare);
    link.foreign();
    expect(present(spare) && contents(spare) == before, "the target is unchanged");
    fs::remove(spare);
    scenario = "dangling symbolic link";
    link.foreign();
    expect(!present(spare), "the target is not created");
    fs::remove(link.path);
}

static void checkSwitches(const std::wstring& state) {
    group = "app data";
    scenario = "display language";
    for (DWORD choice : {1u, 2u, 0u}) {
        expect(store::saveLanguage(state, choice) == S_OK && store::displayLanguage(state) == choice &&
            store::saveLanguage(state, choice) == S_FALSE, "save each choice once");
    }
    expect(store::saveLanguage(state, 3) == E_INVALIDARG, "reject an unknown choice");

    scenario = "context menu";
    expect(store::menu(state, 0) == S_FALSE, "start off");
    expect(store::menu(state, 1) == S_OK && store::menu(state, 0) == S_OK, "turn on");
    expect(store::menu(state, 2) == S_OK && store::menu(state, 0) == S_FALSE, "turn off");
}

static bool checkStore() try {
    const auto temp = fs::temp_directory_path() / (L"Hayatty 連携 " + std::to_wstring(GetCurrentProcessId()));
    if (!fs::create_directory(temp)) {
        printf("Store check failed: the temporary folder exists\n");
        return false;
    }
    struct Cleanup {
        fs::path temp;
        ~Cleanup() { std::error_code ignored; fs::remove_all(temp, ignored); }
    } cleanup{temp};
    const auto path = temp / L"Hayatty (Microsoft Store).lnk";
    const auto spare = temp / L"Hayatty.lnk";
    checkSwitches(temp.wstring() + L"\\");
    group = "folder";
    const Shortcut folder{path, temp};
    checkOwnShortcuts(folder, spare);
    checkOtherFiles(folder, temp.parent_path());
    checkOpenFiles(folder);
    checkReparsePoints(folder, spare);
    scenario = "target in another case";
    fs::create_directory(temp / L"target");
    expect(save(path, temp / L"target"), "save the shortcut");
    fs::rename(temp / L"target", temp / L"TARGET");
    Shortcut{path, temp / L"TARGET"}.managed();

    // The setting links to a packaged app. Settings comes with Windows, but server images and
    // service accounts may lack it. The folder above still covers the shared rules there.
    group = "packaged app";
    const Shortcut app{path, L"shell:AppsFolder\\windows.immersivecontrolpanel_cw5n1h2txyewy"
                             L"!microsoft.windows.immersivecontrolpanel"};
    PIDLIST_ABSOLUTE item = nullptr;
    const HRESULT hr = SHParseDisplayName(app.target.c_str(), nullptr, &item, 0, nullptr);
    CoTaskMemFree(item);
    if (FAILED(hr)) {
        printf("Store check skipped: packaged app: Settings is not registered (0x%08lx)\n", hr);
    } else {
        checkOwnShortcuts(app, spare);
        checkOtherFiles(app, temp);
    }
    return !failed;
} catch (const std::exception& error) {
    expect(false, error.what());
    return false;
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
        if (!GetProcAddress(lib, "HayattyIntegration")) {
            printf("HayattyIntegration is not exported\n");
            return 8;
        }
        if (!checkStore()) return 8;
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
