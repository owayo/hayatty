// One HWND root and one read-only document for its selected pane. Use the UI
// thread's STA so that UIA marshals calls back to the thread that owns App.
#define NOMINMAX
#include <windows.h>
#include <UIAutomation.h>
#include <wrl/implements.h>
#include <algorithm>
#include <cmath>
#include <type_traits>

using namespace Microsoft::WRL;
using std::min;
using std::max;

namespace {
struct Position { int offset, row, column; };
extern "C" void hayatty_uia_release(void*);

// Mirrors View in accessibility.rs. A snapshot lives for one query only.
struct ViewData {
    void* owner = nullptr;
    const WCHAR* text;
    const Position* positions;
    size_t workspace, tab;
    int length, count, caret, left, top;
    double width;
    int height, columns, rows, focused;
};
enum Query { Geometry, Name, Text };
extern "C" bool hayatty_uia_view(ViewData*, int);

struct View : ViewData {
    View() = default;
    View(const View&) = delete;
    View& operator=(const View&) = delete;
    ~View() { if (owner) hayatty_uia_release(owner); }

    UiaRect bounds(HWND hwnd) const {
        POINT point{left, top};
        ClientToScreen(hwnd, &point);
        return {double(point.x), double(point.y), width * columns, double(height * rows)};
    }
};

// A provider is live only while it is one of these exact interfaces. Clients
// may hold old ranges after WM_DESTROY or HWND reuse. No Rust or C++ window
// state can be reached through such a range or from another thread.
struct Providers {
    HWND hwnd;
    IRawElementProviderSimple* root;
    IRawElementProviderSimple* terminal;
    bool queued;
};
thread_local Providers active{};
thread_local bool busy = false;

bool read(IRawElementProviderSimple* terminal, View& view, Query query) {
    return active.terminal == terminal && terminal && hayatty_uia_view(&view, query);
}

HRESULT stringProperty(VARIANT* out, const WCHAR* text, UINT length) {
    auto str = SysAllocStringLen(text, length);
    if (!str) return E_OUTOFMEMORY;
    out->vt = VT_BSTR;
    out->bstrVal = str;
    return S_OK;
}

HRESULT intArray(SAFEARRAY** out, int first, int second) {
    auto array = SafeArrayCreateVector(VT_I4, 0, 2);
    if (!array) return E_OUTOFMEMORY;
    auto values = static_cast<LONG*>(array->pvData);
    values[0] = first;
    values[1] = second;
    *out = array;
    return S_OK;
}

template<class Pattern>
struct Fragment : RuntimeClass<RuntimeClassFlags<ClassicCom>,
        IRawElementProviderSimple, IRawElementProviderFragment, Pattern> {
    static constexpr bool root = std::is_same_v<Pattern, IRawElementProviderFragmentRoot>;
    bool available() const {
        return static_cast<const IRawElementProviderSimple*>(this) ==
            (root ? active.root : active.terminal);
    }

    IFACEMETHODIMP get_ProviderOptions(ProviderOptions* out) override {
        *out = static_cast<ProviderOptions>(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading);
        return S_OK;
    }
    IFACEMETHODIMP get_HostRawElementProvider(IRawElementProviderSimple** out) override {
        *out = nullptr;
        if (!available()) return UIA_E_ELEMENTNOTAVAILABLE;
        return root ? UiaHostProviderFromHwnd(active.hwnd, out) : S_OK;
    }
    IFACEMETHODIMP GetPatternProvider(PATTERNID id, IUnknown** out) override {
        *out = nullptr;
        if (!available()) return UIA_E_ELEMENTNOTAVAILABLE;
        if (!root && id == UIA_TextPatternId) {
            *out = static_cast<Pattern*>(this);
            (*out)->AddRef();
        }
        return S_OK;
    }
    IFACEMETHODIMP GetPropertyValue(PROPERTYID id, VARIANT* out) override {
        VariantInit(out);
        if (!available()) return UIA_E_ELEMENTNOTAVAILABLE;
        if (root) return S_OK; // retain the native window's name and capabilities
        View view;
        switch (id) {
        case UIA_ControlTypePropertyId:
            out->vt = VT_I4;
            out->lVal = UIA_DocumentControlTypeId;
            break;
        case UIA_NamePropertyId:
            if (!read(this, view, Name)) return UIA_E_ELEMENTNOTAVAILABLE;
            return stringProperty(out, view.text, view.length);
        case UIA_AutomationIdPropertyId:
            return stringProperty(out, L"Terminal", 8);
        case UIA_IsKeyboardFocusablePropertyId:
        case UIA_IsEnabledPropertyId:
        case UIA_IsContentElementPropertyId:
        case UIA_IsControlElementPropertyId:
            out->vt = VT_BOOL;
            out->boolVal = VARIANT_TRUE;
            break;
        case UIA_HasKeyboardFocusPropertyId:
            if (!read(this, view, Geometry)) return UIA_E_ELEMENTNOTAVAILABLE;
            out->vt = VT_BOOL;
            out->boolVal = view.focused ? VARIANT_TRUE : VARIANT_FALSE;
            break;
        }
        return S_OK;
    }
    IFACEMETHODIMP Navigate(NavigateDirection direction, IRawElementProviderFragment** out) override {
        *out = nullptr;
        if (!available()) return UIA_E_ELEMENTNOTAVAILABLE;
        if (root && (direction == NavigateDirection_FirstChild || direction == NavigateDirection_LastChild))
            return active.terminal->QueryInterface(IID_PPV_ARGS(out));
        if (!root && direction == NavigateDirection_Parent)
            return active.root->QueryInterface(IID_PPV_ARGS(out));
        return S_OK;
    }
    IFACEMETHODIMP get_FragmentRoot(IRawElementProviderFragmentRoot** out) override {
        *out = nullptr;
        if (!available()) return UIA_E_ELEMENTNOTAVAILABLE;
        return active.root->QueryInterface(IID_PPV_ARGS(out));
    }
    IFACEMETHODIMP GetRuntimeId(SAFEARRAY** out) override {
        *out = nullptr;
        if (!available()) return UIA_E_ELEMENTNOTAVAILABLE;
        return root ? S_OK : intArray(out, UiaAppendRuntimeId, 1);
    }
    IFACEMETHODIMP get_BoundingRectangle(UiaRect* out) override {
        *out = {};
        if (!available()) return UIA_E_ELEMENTNOTAVAILABLE;
        if (root) {
            RECT r;
            if (!GetWindowRect(active.hwnd, &r)) return UIA_E_ELEMENTNOTAVAILABLE;
            *out = {double(r.left), double(r.top), double(r.right - r.left), double(r.bottom - r.top)};
        } else {
            View view;
            if (!read(this, view, Geometry)) return UIA_E_ELEMENTNOTAVAILABLE;
            *out = view.bounds(active.hwnd);
        }
        return S_OK;
    }
    IFACEMETHODIMP SetFocus() override {
        if (!available()) return UIA_E_ELEMENTNOTAVAILABLE;
        ::SetFocus(active.hwnd);
        return S_OK;
    }
    IFACEMETHODIMP GetEmbeddedFragmentRoots(SAFEARRAY** out) override {
        *out = nullptr;
        return S_OK;
    }
};

struct Root final : Fragment<IRawElementProviderFragmentRoot> {
    IFACEMETHODIMP ElementProviderFromPoint(double x, double y, IRawElementProviderFragment** out) override {
        *out = nullptr;
        View view;
        if (!available() || !read(active.terminal, view, Geometry)) return UIA_E_ELEMENTNOTAVAILABLE;
        auto rect = view.bounds(active.hwnd);
        if (x >= rect.left && x < rect.left + rect.width &&
            y >= rect.top && y < rect.top + rect.height)
            return active.terminal->QueryInterface(IID_PPV_ARGS(out));
        return S_OK;
    }
    IFACEMETHODIMP GetFocus(IRawElementProviderFragment** out) override {
        *out = nullptr;
        View view;
        if (!available() || !read(active.terminal, view, Geometry)) return UIA_E_ELEMENTNOTAVAILABLE;
        return view.focused ? active.terminal->QueryInterface(IID_PPV_ARGS(out)) : S_OK;
    }
};

struct Endpoints {
    int start, end;
    int at(TextPatternRangeEndpoint which) const {
        return which == TextPatternRangeEndpoint_Start ? start : end;
    }
    void set(TextPatternRangeEndpoint which, int value) {
        if (which == TextPatternRangeEndpoint_Start) {
            start = value;
            end = max(start, end);
        } else {
            end = value;
            start = min(start, end);
        }
    }
};

// Do not downcast an arbitrary ITextRangeProvider received from a client.
struct __declspec(uuid("147a056d-efd6-4784-a66e-08798ccf49bc")) IEndpoints : IUnknown {
    virtual HRESULT STDMETHODCALLTYPE GetEndpoints(Endpoints* out) = 0;
};

struct Range final : RuntimeClass<RuntimeClassFlags<ClassicCom>, ITextRangeProvider, IEndpoints> {
    ComPtr<IRawElementProviderSimple> terminal;
    size_t workspace, tab;
    Endpoints bounds;

    bool refresh(View& view) {
        if (!read(terminal.Get(), view, Text) || view.workspace != workspace || view.tab != tab)
            return false;
        bounds.start = min(bounds.start, view.count);
        bounds.end = min(bounds.end, view.count);
        return true;
    }
    static HRESULT create(const View& view, Endpoints bounds, ITextRangeProvider** out) {
        *out = nullptr;
        auto value = Make<Range>();
        if (!value) return E_OUTOFMEMORY;
        value->terminal = active.terminal;
        value->workspace = view.workspace;
        value->tab = view.tab;
        value->bounds = bounds;
        *out = value.Detach();
        return S_OK;
    }

    IFACEMETHODIMP GetEndpoints(Endpoints* out) override {
        View view;
        if (!refresh(view)) return UIA_E_ELEMENTNOTAVAILABLE;
        *out = bounds;
        return S_OK;
    }
    static HRESULT endpoints(ITextRangeProvider* target, Endpoints& other) {
        ComPtr<IEndpoints> source;
        if (!target || FAILED(target->QueryInterface(IID_PPV_ARGS(&source)))) return E_INVALIDARG;
        auto hr = source->GetEndpoints(&other);
        if (FAILED(hr)) return hr;
        return other.start >= 0 && other.end >= other.start ? S_OK : E_INVALIDARG;
    }
    IFACEMETHODIMP Clone(ITextRangeProvider** out) override {
        View view;
        if (!refresh(view)) return UIA_E_ELEMENTNOTAVAILABLE;
        return create(view, bounds, out);
    }
    IFACEMETHODIMP Compare(ITextRangeProvider* target, BOOL* out) override {
        Endpoints other;
        auto hr = endpoints(target, other);
        if (FAILED(hr)) return hr;
        View view;
        if (!refresh(view)) return UIA_E_ELEMENTNOTAVAILABLE;
        *out = bounds.start == other.start && bounds.end == other.end;
        return S_OK;
    }
    IFACEMETHODIMP CompareEndpoints(TextPatternRangeEndpoint which, ITextRangeProvider* target,
                                  TextPatternRangeEndpoint endpoint, int* out) override {
        Endpoints other;
        auto hr = endpoints(target, other);
        if (FAILED(hr)) return hr;
        View view;
        if (!refresh(view)) return UIA_E_ELEMENTNOTAVAILABLE;
        *out = bounds.at(which) - other.at(endpoint);
        return S_OK;
    }

    // A character is one displayed grapheme, including a surrogate pair or
    // combining sequence. Unsupported text units use the next larger unit.
    static int next(const View& view, int from, TextUnit unit, bool forward) {
        const int end = view.count;
        if (unit == TextUnit_Character) return forward ? min(from + 1, end) : max(from - 1, 0);
        if (unit > TextUnit_Line) return forward ? end : 0;
        const Position* p = view.positions;
        if (forward) {
            int i = from;
            while (i < end && p[i].row == p[from].row) ++i;
            return i;
        }
        int i = max(from - 1, 0);
        while (i > 0 && p[i - 1].row == p[i].row) --i;
        return i;
    }
    static int move(const View& view, int& pos, TextUnit unit, int count, bool allowEnd) {
        int moved = 0;
        while (moved != count) {
            int dest = next(view, pos, unit, count > 0);
            if (dest == pos || (!allowEnd && dest == view.count)) break;
            pos = dest;
            moved += count > 0 ? 1 : -1;
        }
        return moved;
    }
    void expand(const View& view, TextUnit unit) {
        int from = min(bounds.start + 1, view.count);
        bounds.start = next(view, from, unit, false);
        bounds.end = next(view, bounds.start, unit, true);
    }
    IFACEMETHODIMP ExpandToEnclosingUnit(TextUnit unit) override {
        View view;
        if (!refresh(view)) return UIA_E_ELEMENTNOTAVAILABLE;
        expand(view, unit);
        return S_OK;
    }
    IFACEMETHODIMP Move(TextUnit unit, int count, int* out) override {
        View view;
        if (!refresh(view)) return UIA_E_ELEMENTNOTAVAILABLE;
        bool empty = bounds.start == bounds.end;
        if (!empty) expand(view, unit);
        *out = move(view, bounds.start, unit, count, empty);
        bounds.end = empty ? bounds.start : next(view, bounds.start, unit, true);
        return S_OK;
    }
    IFACEMETHODIMP MoveEndpointByUnit(TextPatternRangeEndpoint which, TextUnit unit,
                                     int count, int* out) override {
        View view;
        if (!refresh(view)) return UIA_E_ELEMENTNOTAVAILABLE;
        int pos = bounds.at(which);
        *out = move(view, pos, unit, count, true);
        bounds.set(which, pos);
        return S_OK;
    }
    IFACEMETHODIMP MoveEndpointByRange(TextPatternRangeEndpoint which, ITextRangeProvider* target,
                                      TextPatternRangeEndpoint endpoint) override {
        Endpoints other;
        auto hr = endpoints(target, other);
        if (FAILED(hr)) return hr;
        View view;
        if (!refresh(view)) return UIA_E_ELEMENTNOTAVAILABLE;
        bounds.set(which, min(view.count, other.at(endpoint)));
        return S_OK;
    }

    IFACEMETHODIMP GetText(int maxLength, BSTR* out) override {
        *out = nullptr;
        if (maxLength < -1) return E_INVALIDARG;
        View view;
        if (!refresh(view)) return UIA_E_ELEMENTNOTAVAILABLE;
        int start = view.positions[bounds.start].offset;
        int end = view.positions[bounds.end].offset;
        if (maxLength >= 0 && maxLength < end - start) {
            end = start + maxLength;
            // Never hand the caller only the first half of a surrogate pair.
            if (end > start && IS_HIGH_SURROGATE(view.text[end - 1])) --end;
        }
        *out = SysAllocStringLen(start < end ? view.text + start : nullptr, end - start);
        return *out ? S_OK : E_OUTOFMEMORY;
    }
    IFACEMETHODIMP FindText(BSTR text, BOOL backward, BOOL ignoreCase, ITextRangeProvider** out) override {
        *out = nullptr;
        const UINT length = SysStringLen(text);
        if (!length) return E_INVALIDARG;
        View view;
        if (!refresh(view)) return UIA_E_ELEMENTNOTAVAILABLE;
        const Position* p = view.positions;
        for (int i = 0; i < bounds.end - bounds.start; ++i) {
            int start = backward ? bounds.end - i - 1 : bounds.start + i;
            int offset = p[start].offset;
            if (length > UINT(p[bounds.end].offset - offset)) continue;
            if (CompareStringOrdinal(view.text + offset, length, text, length, ignoreCase) != CSTR_EQUAL)
                continue;
            int end = start + 1;
            while (end < bounds.end && p[end].offset < offset + int(length)) ++end;
            return create(view, {start, end}, out);
        }
        return S_OK;
    }
    IFACEMETHODIMP FindAttribute(TEXTATTRIBUTEID id, VARIANT value, BOOL,
                                ITextRangeProvider** out) override {
        *out = nullptr;
        if (id == UIA_IsReadOnlyAttributeId && value.vt == VT_BOOL && value.boolVal)
            return Clone(out);
        return S_OK;
    }
    IFACEMETHODIMP GetAttributeValue(TEXTATTRIBUTEID id, VARIANT* out) override {
        VariantInit(out);
        if (id == UIA_IsReadOnlyAttributeId) {
            out->vt = VT_BOOL;
            out->boolVal = VARIANT_TRUE;
            return S_OK;
        }
        out->vt = VT_UNKNOWN;
        return UiaGetReservedNotSupportedValue(&out->punkVal);
    }
    IFACEMETHODIMP GetBoundingRectangles(SAFEARRAY** out) override {
        *out = nullptr;
        View view;
        if (!refresh(view)) return UIA_E_ELEMENTNOTAVAILABLE;
        auto rect = view.bounds(active.hwnd);
        auto p = view.positions;
        int lines = bounds.start == bounds.end ? 0 : p[bounds.end - 1].row - p[bounds.start].row + 1;
        auto result = SafeArrayCreateVector(VT_R8, 0, 4 * lines);
        if (!result) return E_OUTOFMEMORY;
        auto values = static_cast<double*>(result->pvData);
        for (int i = bounds.start; i < bounds.end;) {
            int end = min(bounds.end, next(view, i, TextUnit_Line, true));
            int stop = p[end].row == p[i].row ? p[end].column : p[end - 1].column;
            *values++ = rect.left + p[i].column * view.width;
            *values++ = rect.top + p[i].row * view.height;
            *values++ = max(1, stop - p[i].column) * view.width;
            *values++ = view.height;
            i = end;
        }
        *out = result;
        return S_OK;
    }
    IFACEMETHODIMP GetEnclosingElement(IRawElementProviderSimple** out) override {
        *out = nullptr;
        if (active.terminal != terminal.Get()) return UIA_E_ELEMENTNOTAVAILABLE;
        return terminal.CopyTo(out);
    }
    IFACEMETHODIMP GetChildren(SAFEARRAY** out) override {
        *out = SafeArrayCreateVector(VT_UNKNOWN, 0, 0);
        return *out ? S_OK : E_OUTOFMEMORY;
    }
    IFACEMETHODIMP Select() override { return UIA_E_INVALIDOPERATION; }
    IFACEMETHODIMP AddToSelection() override { return UIA_E_INVALIDOPERATION; }
    IFACEMETHODIMP RemoveFromSelection() override { return UIA_E_INVALIDOPERATION; }
    IFACEMETHODIMP ScrollIntoView(BOOL) override { return S_OK; } // only visible rows
};

struct Terminal final : Fragment<ITextProvider> {
    IFACEMETHODIMP get_DocumentRange(ITextRangeProvider** out) override {
        View view;
        if (!read(this, view, Text)) return UIA_E_ELEMENTNOTAVAILABLE;
        return Range::create(view, {0, view.count}, out);
    }
    HRESULT ranges(bool caret, SAFEARRAY** out) {
        *out = nullptr;
        View view;
        if (!read(this, view, Text)) return UIA_E_ELEMENTNOTAVAILABLE;
        ComPtr<ITextRangeProvider> range;
        Endpoints ends = caret ? Endpoints{view.caret, view.caret} : Endpoints{0, view.count};
        auto hr = Range::create(view, ends, &range);
        if (FAILED(hr)) return hr;
        auto array = SafeArrayCreateVector(VT_UNKNOWN, 0, 1);
        if (!array) return E_OUTOFMEMORY;
        LONG index = 0;
        hr = SafeArrayPutElement(array, &index, range.Get());
        if (FAILED(hr)) SafeArrayDestroy(array);
        else *out = array;
        return hr;
    }
    IFACEMETHODIMP GetSelection(SAFEARRAY** out) override { return ranges(true, out); }
    IFACEMETHODIMP GetVisibleRanges(SAFEARRAY** out) override { return ranges(false, out); }
    IFACEMETHODIMP get_SupportedTextSelection(SupportedTextSelection* out) override {
        *out = SupportedTextSelection_None;
        return S_OK;
    }
    IFACEMETHODIMP RangeFromChild(IRawElementProviderSimple*, ITextRangeProvider** out) override {
        *out = nullptr;
        return E_INVALIDARG;
    }
    IFACEMETHODIMP RangeFromPoint(UiaPoint point, ITextRangeProvider** out) override {
        View view;
        if (!read(this, view, Text)) return UIA_E_ELEMENTNOTAVAILABLE;
        auto rect = view.bounds(active.hwnd);
        double row = std::floor((point.y - rect.top) / view.height);
        double col = std::floor((point.x - rect.left) / view.width);
        int i = 0;
        while (i < view.count && view.positions[i].row < row) ++i;
        while (i < view.count && view.positions[i + 1].row == row && view.positions[i + 1].column <= col) ++i;
        return Range::create(view, {i, i}, out);
    }
};
} // namespace

extern "C" LRESULT hayatty_uia_object(HWND hwnd, WPARAM w, LPARAM l) {
    if (busy || (active.hwnd && active.hwnd != hwnd)) return 0;
    busy = true;
    if (!active.hwnd && SUCCEEDED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED))) {
        auto root = Make<Root>();
        auto doc = Make<Terminal>();
        if (root && doc) active = {hwnd, root.Detach(), doc.Detach(), false};
        else CoUninitialize();
    }
    // UIA may reenter the window while marshaling a provider.
    ComPtr<IRawElementProviderSimple> root = active.root;
    LRESULT result = root ? UiaReturnRawElementProvider(hwnd, w, l, root.Get()) : 0;
    busy = false;
    return result;
}

extern "C" void hayatty_uia_queue_name(UINT message) {
    if (active.hwnd && !active.queued)
        active.queued = PostMessageW(active.hwnd, message, 0, 0) != FALSE;
}

extern "C" void hayatty_uia_notify(HWND hwnd) {
    if (active.hwnd != hwnd || !active.queued) return;
    active.queued = false;
    if (!UiaClientsAreListening()) return;
    ComPtr<IRawElementProviderSimple> terminal = active.terminal;
    VARIANT previous{}, name{};
    // Do not retain names or screen content between calls.
    if (terminal && SUCCEEDED(terminal->GetPropertyValue(UIA_NamePropertyId, &name))) {
        UiaRaiseAutomationPropertyChangedEvent(terminal.Get(), UIA_NamePropertyId, previous, name);
        VariantClear(&name);
    }
}

extern "C" void hayatty_uia_disconnect(HWND hwnd) {
    if (active.hwnd != hwnd) return; // no UIA query: never load the DLLs
    auto saved = active;
    active = {};
    busy = true;
    UiaDisconnectProvider(saved.terminal);
    UiaDisconnectProvider(saved.root);
    UiaReturnRawElementProvider(hwnd, 0, 0, nullptr);
    saved.terminal->Release();
    saved.root->Release();
    CoUninitialize();
    busy = false;
}
