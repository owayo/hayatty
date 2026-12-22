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

inline void prependIdentity(Bytes& data, const BY_HANDLE_FILE_INFORMATION& info) {
    const DWORD id[] = {info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow,
                        info.ftCreationTime.dwHighDateTime, info.ftCreationTime.dwLowDateTime};
    const auto start = reinterpret_cast<const BYTE*>(id);
    data.insert(data.begin(), start, start + sizeof(id));
}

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

// Read/delete through one exclusive handle. Never follow a replacement symlink.
inline HRESULT read(const std::wstring& path, bool remove, File& file, Bytes& data, bool identity) {
    HANDLE h = CreateFileW(path.c_str(), GENERIC_READ | (remove ? DELETE : 0), 0,
        nullptr, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    if (h == INVALID_HANDLE_VALUE) {
        DWORD error = GetLastError();
        if (error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND) return S_FALSE;
        return HRESULT_FROM_WIN32(error);
    }
    file.reset(h);
    BY_HANDLE_FILE_INFORMATION info{};
    if (!GetFileInformationByHandle(h, &info)) return HRESULT_FROM_WIN32(GetLastError());
    if ((info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) || info.nFileSizeHigh ||
        info.nFileSizeLow > maxLink + 32) return S_FALSE;
    if (!info.nFileSizeLow) return S_FALSE;
    if (identity) prependIdentity(data, info);
    const auto offset = data.size();
    data.resize(offset + info.nFileSizeLow);
    DWORD count;
    if (!ReadFile(h, data.data() + offset, info.nFileSizeLow, &count, nullptr))
        return HRESULT_FROM_WIN32(GetLastError());
    return count == info.nFileSizeLow ? S_OK : E_FAIL;
}

inline HRESULT erase(HANDLE h) {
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
    return read(state + L"display-language", false, file, data, false) == S_OK &&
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
    HRESULT hr = read(path, action == 2, file, data, false);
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

// Save both file identity and bytes. Even a byte-for-byte copy made by the user
// or a shortcut edited in place must survive switching the option off.
inline HRESULT desktop(const std::wstring& state, const std::wstring& path,
                       const std::wstring& target, DWORD action) {
    const auto record = state + L"desktop-link.bin";
    File link(nullptr, CloseHandle), receipt(nullptr, CloseHandle);
    Bytes actual, expected;
    HRESULT hr = read(path, action == 2, link, actual, true);
    if (FAILED(hr)) return hr;
    if (hr == S_OK) {
        hr = read(record, false, receipt, expected, false);
        if (FAILED(hr)) return hr;
        if (hr == S_OK && actual == expected) return action == 2 ? erase(link.get()) : S_OK;
        return action == 1 ? HRESULT_FROM_WIN32(ERROR_FILE_EXISTS) : S_FALSE;
    }
    if (action != 1) return S_FALSE;
    Bytes data;
    hr = shortcutBytes(target, data);
    if (FAILED(hr)) return hr;
    HANDLE h = CreateFileW(path.c_str(), GENERIC_WRITE | DELETE, 0, nullptr, CREATE_NEW, 0, nullptr);
    if (h == INVALID_HANDLE_VALUE) return HRESULT_FROM_WIN32(GetLastError());
    link.reset(h);
    hr = write(h, data);
    BY_HANDLE_FILE_INFORMATION info{};
    if (SUCCEEDED(hr) && !GetFileInformationByHandle(h, &info)) hr = HRESULT_FROM_WIN32(GetLastError());
    if (SUCCEEDED(hr)) {
        prependIdentity(data, info);
        const auto temp = record + L"." + std::to_wstring(GetCurrentProcessId());
        HANDLE r = CreateFileW(temp.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW, 0, nullptr);
        if (r == INVALID_HANDLE_VALUE) hr = HRESULT_FROM_WIN32(GetLastError());
        else {
            receipt.reset(r);
            hr = write(r, data);
            receipt.reset();
            if (SUCCEEDED(hr) && !MoveFileExW(temp.c_str(), record.c_str(), MOVEFILE_REPLACE_EXISTING))
                hr = HRESULT_FROM_WIN32(GetLastError());
            if (FAILED(hr)) DeleteFileW(temp.c_str());
        }
    }
    if (FAILED(hr)) erase(h);
    return hr;
}
} // namespace store
