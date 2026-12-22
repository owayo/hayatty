// Same ordered, language-subtag match as the terminal, without changing the
// Explorer surrogate's locale. Unsupported preferences fall back to English.
#pragma once
#include <vector>

namespace language {
inline bool japanese(const wchar_t* tags) {
    for (auto tag = tags; *tag; tag += wcslen(tag) + 1) {
        if (wcscspn(tag, L"-_") != 2) continue;
        if (_wcsnicmp(tag, L"ja", 2) == 0) return true;
        if (_wcsnicmp(tag, L"en", 2) == 0) return false;
    }
    return false;
}

inline bool automatic() {
    ULONG count = 0, size = 0;
    if (!GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &count, nullptr, &size) || !size)
        return false;
    std::vector<wchar_t> tags(size);
    return GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &count, tags.data(), &size)
        && japanese(tags.data());
}
}
