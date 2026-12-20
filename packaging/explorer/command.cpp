// Shell command hosted by Windows' COM surrogate. Both menus follow the same per-user switch.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <shlobj.h>
#include <shlwapi.h>
#include <exdisp.h>
#include <shldisp.h>
#include <wrl.h>
#include <wrl/module.h>
#include <memory>
#include <string>

using namespace Microsoft::WRL;
static std::wstring executable() {
    // Only start this user's managed installation.
    PWSTR local = nullptr;
    if (FAILED(SHGetKnownFolderPath(FOLDERID_LocalAppData,
            KF_FLAG_NO_PACKAGE_REDIRECTION | KF_FLAG_DONT_VERIFY, nullptr, &local))) return {};
    std::unique_ptr<wchar_t, decltype(&CoTaskMemFree)> owned(local, CoTaskMemFree);
    return std::wstring(local) + L"\\Programs\\Hayatty\\hayatty.exe";
}

static bool enabled(const std::wstring& exe) {
    if (exe.empty()) return false;
    const auto command = L"\"" + exe + L"\" --directory \"%1\\.\"";
    std::wstring value(command.size() + 1, L'\0');
    DWORD bytes = static_cast<DWORD>(value.size() * sizeof(wchar_t));
    auto status = RegGetValueW(HKEY_CURRENT_USER,
        L"Software\\Classes\\Directory\\shell\\Hayatty.OpenHere\\command",
        nullptr, RRF_RT_REG_SZ, nullptr, value.data(), &bytes);
    return status == ERROR_SUCCESS && _wcsicmp(command.c_str(), value.c_str()) == 0;
}

// Launch through the desktop shell so the window keeps the same taskbar identity as
// the Start menu shortcut. Starting it inside the COM surrogate inherits its MSIX identity.
static HRESULT launch(const std::wstring& exe, const std::wstring& args) {
    ComPtr<IShellWindows> windows;
    HRESULT hr = CoCreateInstance(CLSID_ShellWindows, nullptr, CLSCTX_LOCAL_SERVER,
                                  IID_PPV_ARGS(&windows));
    if (FAILED(hr)) return hr;
    VARIANT empty{};
    long handle = 0;
    ComPtr<IDispatch> desktop;
    hr = windows->FindWindowSW(&empty, &empty, SWC_DESKTOP, &handle, SWFO_NEEDDISPATCH, &desktop);
    if (FAILED(hr) || !desktop) return E_FAIL;
    ComPtr<IShellBrowser> browser;
    hr = IUnknown_QueryService(desktop.Get(), SID_STopLevelBrowser, IID_PPV_ARGS(&browser));
    if (FAILED(hr)) return hr;
    ComPtr<IShellView> view;
    hr = browser->QueryActiveShellView(&view);
    if (FAILED(hr)) return hr;
    ComPtr<IDispatch> background;
    hr = view->GetItemObject(SVGIO_BACKGROUND, IID_PPV_ARGS(&background));
    if (FAILED(hr)) return hr;
    ComPtr<IShellFolderViewDual> folder;
    hr = background.As(&folder);
    if (FAILED(hr)) return hr;
    ComPtr<IDispatch> app;
    hr = folder->get_Application(&app);
    if (FAILED(hr)) return hr;
    ComPtr<IShellDispatch2> shell;
    hr = app.As(&shell);
    if (FAILED(hr)) return hr;
    BSTR file = SysAllocString(exe.c_str());
    VARIANT parameters{};
    parameters.vt = VT_BSTR;
    parameters.bstrVal = SysAllocString(args.c_str());
    hr = (file && parameters.bstrVal)
        ? shell->ShellExecute(file, parameters, empty, empty, empty) : E_OUTOFMEMORY;
    VariantClear(&parameters);
    SysFreeString(file);
    return hr;
}

class __declspec(uuid("C47963D6-58D5-4ACF-A249-D2ED0A084018")) OpenHere final
    : public RuntimeClass<RuntimeClassFlags<ClassicCom>, IExplorerCommand, IObjectWithSite> {
    ComPtr<IUnknown> site;

    HRESULT folder(IShellItemArray* selection, IShellItem** result) {
        DWORD count = 0;
        if (selection) {
            HRESULT hr = selection->GetCount(&count);
            if (FAILED(hr)) return hr;
            if (count > 1) return E_INVALIDARG;
            if (count == 1) return selection->GetItemAt(0, result);
        }
        // Right-clicking empty space supplies the current view instead of a selection.
        if (!site) return E_FAIL;
        ComPtr<IFolderView> view;
        HRESULT hr = IUnknown_QueryService(site.Get(), SID_SFolderView, IID_PPV_ARGS(&view));
        if (FAILED(hr)) return hr;
        ComPtr<IShellFolder> current;
        hr = view->GetFolder(IID_PPV_ARGS(&current));
        if (FAILED(hr)) return hr;
        return SHGetItemFromObject(current.Get(), IID_PPV_ARGS(result));
    }

public:
    IFACEMETHODIMP SetSite(IUnknown* host) override {
        site = host;
        return S_OK;
    }
    IFACEMETHODIMP GetSite(REFIID iid, void** out) override {
        return site ? site->QueryInterface(iid, out) : E_FAIL;
    }
    IFACEMETHODIMP GetTitle(IShellItemArray*, PWSTR* title) override {
        return SHStrDupW(L"Hayatty で開く", title);
    }
    IFACEMETHODIMP GetIcon(IShellItemArray*, PWSTR* icon) override try {
        auto exe = executable();
        return exe.empty() ? E_FAIL : SHStrDupW((exe + L",0").c_str(), icon);
    } catch (...) { return E_OUTOFMEMORY; }
    IFACEMETHODIMP GetToolTip(IShellItemArray*, PWSTR* tip) override {
        *tip = nullptr;
        return E_NOTIMPL;
    }
    IFACEMETHODIMP GetCanonicalName(GUID* id) override {
        *id = __uuidof(OpenHere);
        return S_OK;
    }
    IFACEMETHODIMP GetFlags(EXPCMDFLAGS* flags) override {
        *flags = ECF_DEFAULT;
        return S_OK;
    }
    IFACEMETHODIMP EnumSubCommands(IEnumExplorerCommand** commands) override {
        *commands = nullptr;
        return E_NOTIMPL;
    }
    IFACEMETHODIMP GetState(IShellItemArray* selection, BOOL, EXPCMDSTATE* state) override try {
        *state = ECS_HIDDEN;
        DWORD count = 0;
        if (selection && (FAILED(selection->GetCount(&count)) || count > 1)) return S_OK;
        if (enabled(executable())) *state = ECS_ENABLED;
        return S_OK;
    } catch (...) { return E_OUTOFMEMORY; }
    IFACEMETHODIMP Invoke(IShellItemArray* selection, IBindCtx*) override try {
        auto exe = executable();
        if (!enabled(exe)) return E_ACCESSDENIED;
        ComPtr<IShellItem> item;
        HRESULT hr = folder(selection, &item);
        if (FAILED(hr)) return hr;
        PWSTR path = nullptr;
        hr = item->GetDisplayName(SIGDN_FILESYSPATH, &path);
        if (FAILED(hr)) return hr;
        std::unique_ptr<wchar_t, decltype(&CoTaskMemFree)> owned(path, CoTaskMemFree);
        if (!*path || wcschr(path, L'"')) return E_INVALIDARG;
        // A trailing dot keeps the closing quote unambiguous for a drive root.
        return launch(exe, std::wstring(L"--directory \"") + path + L"\\.\"");
    } catch (...) { return E_OUTOFMEMORY; }
};

CoCreatableClass(OpenHere);

STDAPI DllGetClassObject(REFCLSID clsid, REFIID iid, void** out) {
    return Module<InProc>::GetModule().GetClassObject(clsid, iid, out);
}

STDAPI DllCanUnloadNow() {
    return Module<InProc>::GetModule().GetObjectCount() == 0 ? S_OK : S_FALSE;
}
