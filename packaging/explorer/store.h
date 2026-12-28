// Package-local state is shared by the full-trust app and its Explorer COM surrogate.
// Never resolve through the execution alias or touch the unpackaged installation.
#pragma once
#include <appmodel.h>
#include <memory>
#include <string>
#include <vector>

namespace store {
using File = std::unique_ptr<void, decltype(&CloseHandle)>;
using Bytes = std::vector<BYTE>;
constexpr size_t maxLink = 128 * 1024;
constexpr wchar_t appsFolder[] = L"shell:AppsFolder\\";

inline HRESULT package(std::wstring& app, std::wstring& state) {
    wchar_t family[PACKAGE_FAMILY_NAME_MAX_LENGTH];
    UINT32 length = ARRAYSIZE(family);
    LONG error = GetCurrentPackageFamilyName(&length, family);
    if (error != ERROR_SUCCESS) return HRESULT_FROM_WIN32(error);
    PWSTR local = nullptr;
    HRESULT hr = SHGetKnownFolderPath(FOLDERID_LocalAppData,
        KF_FLAG_NO_PACKAGE_REDIRECTION, nullptr, &local);
    if (FAILED(hr)) return hr;
    std::unique_ptr<wchar_t, decltype(&CoTaskMemFree)> owned(local, CoTaskMemFree);
    state = std::wstring(local) + L"\\Packages\\" + family + L"\\LocalState\\";
    app = std::wstring(family) + L"!Hayatty";
    return S_OK;
}

// Read and delete through one handle. Removal keeps writers and renames out until it is done.
// Never follow a symlink or junction. Cloud files are reparse points too, but this handle reads
// them and fetches missing data. S_FALSE with an open file or folder means the name is taken.
inline HRESULT read(const std::wstring& path, bool remove, File& file, Bytes& data) {
    HANDLE h = CreateFileW(path.c_str(), GENERIC_READ | (remove ? DELETE : 0),
        FILE_SHARE_READ | (remove ? 0 : FILE_SHARE_WRITE | FILE_SHARE_DELETE), nullptr, OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    if (h == INVALID_HANDLE_VALUE) {
        DWORD error = GetLastError();
        if (error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND) return S_FALSE;
        return HRESULT_FROM_WIN32(error);
    }
    file.reset(h);
    BY_HANDLE_FILE_INFORMATION info{};
    if (!GetFileInformationByHandle(h, &info)) return HRESULT_FROM_WIN32(GetLastError());
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) {
        FILE_ATTRIBUTE_TAG_INFO tag{};
        if (!GetFileInformationByHandleEx(h, FileAttributeTagInfo, &tag, sizeof(tag)))
            return HRESULT_FROM_WIN32(GetLastError());
        if (IsReparseTagNameSurrogate(tag.ReparseTag)) return S_FALSE;
    }
    if ((info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) || info.nFileSizeHigh ||
        !info.nFileSizeLow || info.nFileSizeLow > maxLink) return S_FALSE;
    data.resize(info.nFileSizeLow);
    DWORD count;
    if (!ReadFile(h, data.data(), info.nFileSizeLow, &count, nullptr))
        return HRESULT_FROM_WIN32(GetLastError());
    return count == info.nFileSizeLow ? S_OK : E_FAIL;
}

// POSIX semantics free the name at once, even while another program still reads the file.
// Fall back on file systems that do not support them.
inline HRESULT erase(HANDLE h) {
    FILE_DISPOSITION_INFO_EX posix{FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS};
    if (SetFileInformationByHandle(h, FileDispositionInfoEx, &posix, sizeof(posix))) return S_OK;
    FILE_DISPOSITION_INFO disposition{TRUE};
    return SetFileInformationByHandle(h, FileDispositionInfo, &disposition, sizeof(disposition))
        ? S_OK : HRESULT_FROM_WIN32(GetLastError());
}

inline HRESULT write(HANDLE h, const Bytes& data) {
    DWORD count;
    if (!WriteFile(h, data.data(), static_cast<DWORD>(data.size()), &count, nullptr))
        return HRESULT_FROM_WIN32(GetLastError());
    return count == data.size() ? S_OK : HRESULT_FROM_WIN32(ERROR_DISK_FULL);
}

// One byte in LocalState. 0 follows Windows, 1 is Japanese, 2 is English.
// The extension never opens the user's TOML or starts the terminal.
inline DWORD displayLanguage(const std::wstring& state) {
    File file(nullptr, CloseHandle);
    Bytes data;
    return read(state + L"display-language", false, file, data) == S_OK &&
        data.size() == 1 && data.front() <= 2 ? data.front() : 0;
}

inline HRESULT saveLanguage(const std::wstring& state, DWORD choice) {
    if (choice > 2) return E_INVALIDARG;
    if (displayLanguage(state) == choice) return S_FALSE;
    const auto path = state + L"display-language";
    const auto temp = path + L"." + std::to_wstring(GetCurrentProcessId()) + L".tmp";
    HANDLE h = CreateFileW(temp.c_str(), GENERIC_WRITE | DELETE, 0, nullptr, CREATE_NEW, 0, nullptr);
    if (h == INVALID_HANDLE_VALUE) return HRESULT_FROM_WIN32(GetLastError());
    File file(h, CloseHandle);
    const auto hr = write(h, Bytes{static_cast<BYTE>(choice)});
    if (FAILED(hr)) {
        erase(h);
        return hr;
    }
    file.reset();
    if (MoveFileExW(temp.c_str(), path.c_str(), MOVEFILE_REPLACE_EXISTING)) return S_OK;
    const auto failure = HRESULT_FROM_WIN32(GetLastError());
    DeleteFileW(temp.c_str());
    return failure;
}

inline HRESULT menu(const std::wstring& state, DWORD action) {
    const auto path = state + L"explorer-menu.enabled";
    const Bytes marker{'H','a','y','a','t','t','y'};
    File file(nullptr, CloseHandle);
    Bytes data;
    HRESULT hr = read(path, action == 2, file, data);
    if (FAILED(hr)) return hr;
    if (hr == S_OK && data == marker) return action == 2 ? erase(file.get()) : S_OK;
    if (action != 1) return S_FALSE;
    file.reset();
    HANDLE h = CreateFileW(path.c_str(), GENERIC_WRITE | DELETE, 0, nullptr, CREATE_NEW, 0, nullptr);
    if (h == INVALID_HANDLE_VALUE) return HRESULT_FROM_WIN32(GetLastError());
    file.reset(h);
    hr = write(h, marker);
    if (FAILED(hr)) erase(h);
    return hr;
}

inline HRESULT shortcutBytes(const std::wstring& target, Bytes& data) {
    ComPtr<IShellLinkW> link;
    HRESULT hr = CoCreateInstance(CLSID_ShellLink, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&link));
    if (FAILED(hr)) return hr;
    PIDLIST_ABSOLUTE pidl = nullptr;
    hr = SHParseDisplayName(target.c_str(), nullptr, &pidl, 0, nullptr);
    if (FAILED(hr)) return hr;
    hr = link->SetIDList(pidl);
    CoTaskMemFree(pidl);
    if (FAILED(hr)) return hr;
    ComPtr<IPersistStream> persist;
    hr = link.As(&persist);
    if (FAILED(hr)) return hr;
    ComPtr<IStream> stream;
    stream.Attach(SHCreateMemStream(nullptr, 0));
    if (!stream) return E_OUTOFMEMORY;
    hr = persist->Save(stream.Get(), TRUE);
    if (FAILED(hr)) return hr;
    STATSTG stat{};
    hr = stream->Stat(&stat, STATFLAG_NONAME);
    if (FAILED(hr)) return hr;
    if (!stat.cbSize.QuadPart || stat.cbSize.QuadPart > maxLink) return E_FAIL;
    data.resize(stat.cbSize.LowPart);
    hr = stream->Seek({}, STREAM_SEEK_SET, nullptr);
    if (FAILED(hr)) return hr;
    ULONG count;
    hr = stream->Read(data.data(), stat.cbSize.LowPart, &count);
    return hr == S_OK && count == data.size() ? S_OK : E_FAIL;
}

// Frees item. Match targets by this name. ILIsEqual also compares display names, which may change.
inline HRESULT takeName(PIDLIST_ABSOLUTE item, std::wstring& name) {
    PWSTR text = nullptr;
    const HRESULT hr = SHGetNameFromIDList(item, SIGDN_DESKTOPABSOLUTEPARSING, &text);
    CoTaskMemFree(item);
    std::unique_ptr<wchar_t, decltype(&CoTaskMemFree)> owned(text, CoTaskMemFree);
    if (SUCCEEDED(hr)) name = text;
    return hr;
}

inline bool same(const std::wstring& a, const std::wstring& b) {
    return CompareStringOrdinal(a.c_str(), -1, b.c_str(), -1, TRUE) == CSTR_EQUAL;
}

// S_FALSE for damaged shortcuts, other files and other targets. Loading never resolves the target.
inline HRESULT pointsTo(const Bytes& data, const std::wstring& target) {
    ComPtr<IShellLinkW> link;
    HRESULT hr = CoCreateInstance(CLSID_ShellLink, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&link));
    if (FAILED(hr)) return hr;
    ComPtr<IPersistStream> persist;
    hr = link.As(&persist);
    if (FAILED(hr)) return hr;
    ComPtr<IStream> stream;
    stream.Attach(SHCreateMemStream(data.data(), static_cast<UINT>(data.size())));
    if (!stream) return E_OUTOFMEMORY;
    PIDLIST_ABSOLUTE item = nullptr;
    std::wstring actual, wanted;
    if (persist->Load(stream.Get()) != S_OK || link->GetIDList(&item) != S_OK ||
        FAILED(takeName(item, actual))) return S_FALSE;
    // The name of a packaged app is its application ID. Match it before asking the shell, which
    // loads the list of installed apps to find the target.
    if (same(appsFolder + actual, target)) return S_OK;
    hr = SHParseDisplayName(target.c_str(), nullptr, &item, 0, nullptr);
    if (SUCCEEDED(hr)) hr = takeName(item, wanted);
    if (FAILED(hr)) return hr;
    return same(actual, wanted) ? S_OK : S_FALSE;
}

// The target alone decides whether the shortcut is ours. A record of the file would go stale when
// the app is reinstalled or when the shortcut is edited, restored or synchronized.
inline HRESULT desktop(const std::wstring& folder, const std::wstring& target, DWORD action) {
    const auto path = folder + L"\\Hayatty.lnk";
    File link(nullptr, CloseHandle);
    Bytes data;
    HRESULT hr = read(path, action == 2, link, data);
    if (hr == S_OK) hr = pointsTo(data, target);
    if (FAILED(hr)) return hr;
    if (hr == S_OK) return action == 2 ? erase(link.get()) : S_OK;
    if (action != 1) return S_FALSE;
    if (link) return HRESULT_FROM_WIN32(ERROR_FILE_EXISTS);
    hr = shortcutBytes(target, data);
    if (FAILED(hr)) return hr;
    // Fail instead of creating the target of a symlink that appeared in the meantime.
    HANDLE h = CreateFileW(path.c_str(), GENERIC_WRITE | DELETE, 0, nullptr, CREATE_NEW,
        FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    if (h == INVALID_HANDLE_VALUE) return HRESULT_FROM_WIN32(GetLastError());
    link.reset(h);
    hr = write(h, data);
    if (FAILED(hr)) erase(h);
    return hr;
}
} // namespace store
