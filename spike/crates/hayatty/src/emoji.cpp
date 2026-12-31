// DirectWrite shapes the entire grapheme, including joiners and skin tones.
// Draw the color layers into a small GDI bitmap without initializing a GPU device.
#include <windows.h>
#include <dwrite_2.h>
#include <wrl/implements.h>

using Microsoft::WRL::ComPtr;

namespace {
COLORREF color(UINT32 rgb) {
    return RGB(rgb >> 16, rgb >> 8, rgb);
}

struct EmojiRenderer final : Microsoft::WRL::RuntimeClass<
    Microsoft::WRL::RuntimeClassFlags<Microsoft::WRL::ClassicCom>,
    Microsoft::WRL::ChainInterfaces<IDWriteTextRenderer, IDWritePixelSnapping>> {
    ComPtr<IDWriteFactory2> writer;
    ComPtr<IDWriteTextFormat> format;
    ComPtr<IDWriteBitmapRenderTarget> target;
    ComPtr<IDWriteRenderingParams> params;
    COLORREF ink = 0;

    bool prepare(HDC dc, UINT width, UINT height) {
        if (!writer && FAILED(DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED,
                __uuidof(IDWriteFactory2), reinterpret_cast<IUnknown**>(writer.GetAddressOf()))))
            return false;
        if (!format) {
            if (FAILED(writer->CreateTextFormat(L"Segoe UI Emoji", nullptr,
                    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL, 19.f, L"en-US", &format))) return false;
            format->SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            format->SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            format->SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        }
        if (!params && FAILED(writer->CreateRenderingParams(&params))) return false;
        if (!target) {
            ComPtr<IDWriteGdiInterop> gdi;
            if (FAILED(writer->GetGdiInterop(&gdi)) ||
                FAILED(gdi->CreateBitmapRenderTarget(dc, width, height, &target))) return false;
        }
        SIZE size;
        if (FAILED(target->GetSize(&size))) return false;
        if ((size.cx != static_cast<LONG>(width) || size.cy != static_cast<LONG>(height))
            && FAILED(target->Resize(width, height))) return false;
        return SUCCEEDED(target->SetPixelsPerDip(width / 24.f));
    }

    IFACEMETHOD(IsPixelSnappingDisabled)(void*, BOOL* disabled) override {
        *disabled = FALSE;
        return S_OK;
    }
    IFACEMETHOD(GetCurrentTransform)(void*, DWRITE_MATRIX* matrix) override {
        return target->GetCurrentTransform(matrix);
    }
    IFACEMETHOD(GetPixelsPerDip)(void*, FLOAT* value) override {
        *value = target->GetPixelsPerDip();
        return S_OK;
    }
    IFACEMETHOD(DrawGlyphRun)(void*, FLOAT x, FLOAT y, DWRITE_MEASURING_MODE mode,
            const DWRITE_GLYPH_RUN* run, const DWRITE_GLYPH_RUN_DESCRIPTION* desc, IUnknown*) override {
        ComPtr<IDWriteColorGlyphRunEnumerator> layers;
        HRESULT hr = writer->TranslateColorGlyphRun(x, y, run, desc, mode, nullptr, 0, &layers);
        if (hr == DWRITE_E_NOCOLOR)
            return target->DrawGlyphRun(x, y, mode, run, params.Get(), ink);
        if (FAILED(hr)) return hr;
        for (;;) {
            BOOL more;
            hr = layers->MoveNext(&more);
            if (FAILED(hr) || !more) return hr;
            const DWRITE_COLOR_GLYPH_RUN* layer;
            hr = layers->GetCurrentRun(&layer);
            if (FAILED(hr)) return hr;
            const auto& c = layer->runColor;
            COLORREF fg = layer->paletteIndex == 0xffff ? ink :
                RGB(c.r * 255 + .5f, c.g * 255 + .5f, c.b * 255 + .5f);
            hr = target->DrawGlyphRun(layer->baselineOriginX, layer->baselineOriginY,
                mode, &layer->glyphRun, params.Get(), fg);
            if (FAILED(hr)) return hr;
        }
    }
    IFACEMETHOD(DrawUnderline)(void*, FLOAT, FLOAT, const DWRITE_UNDERLINE*, IUnknown*) override {
        return E_NOTIMPL;
    }
    IFACEMETHOD(DrawStrikethrough)(void*, FLOAT, FLOAT, const DWRITE_STRIKETHROUGH*, IUnknown*) override {
        return E_NOTIMPL;
    }
    IFACEMETHOD(DrawInlineObject)(void*, FLOAT, FLOAT, IDWriteInlineObject*, BOOL, BOOL, IUnknown*) override {
        return E_NOTIMPL;
    }
};
}

extern "C" void* hayatty_emoji_create() noexcept {
    return Microsoft::WRL::Make<EmojiRenderer>().Detach();
}
extern "C" void hayatty_emoji_destroy(void* handle) noexcept {
    if (handle) static_cast<EmojiRenderer*>(handle)->Release();
}

// The path of the font on this computer, or an empty string.
static void font_path(IDWriteFontFace* face, wchar_t* path, UINT32 capacity) {
    ComPtr<IDWriteFontFile> file;
    ComPtr<IDWriteFontFileLoader> loader;
    ComPtr<IDWriteLocalFontFileLoader> local;
    const void* key = nullptr;
    UINT32 files = 1, size = 0;
    if (FAILED(face->GetFiles(&files, file.GetAddressOf())) || !file
        || FAILED(file->GetReferenceKey(&key, &size))
        || FAILED(file->GetLoader(&loader))
        || FAILED(loader.As(&local))
        || FAILED(local->GetFilePathFromKey(key, size, path, capacity))) path[0] = 0;
}

// Look up the glyph of each code point in the emoji font. Zero means that it has none.
// `refresh` rereads the installed fonts, which can otherwise lag behind a change.
extern "C" int hayatty_emoji_glyphs(const UINT32* codes, UINT32 count, UINT16* glyphs,
                                    BOOL refresh, wchar_t* path, UINT32 capacity) noexcept {
    ComPtr<IDWriteFactory> writer;
    ComPtr<IDWriteFontCollection> fonts;
    ComPtr<IDWriteFontFamily> family;
    ComPtr<IDWriteFont> font;
    ComPtr<IDWriteFontFace> face;
    UINT32 index = 0;
    BOOL found = FALSE;
    const bool known = SUCCEEDED(DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED, __uuidof(IDWriteFactory),
               reinterpret_cast<IUnknown**>(writer.GetAddressOf())))
        && SUCCEEDED(writer->GetSystemFontCollection(&fonts, refresh))
        && SUCCEEDED(fonts->FindFamilyName(L"Segoe UI Emoji", &index, &found)) && found
        && SUCCEEDED(fonts->GetFontFamily(index, &family))
        && SUCCEEDED(family->GetFirstMatchingFont(DWRITE_FONT_WEIGHT_NORMAL,
               DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, &font))
        && SUCCEEDED(font->CreateFontFace(&face))
        && SUCCEEDED(face->GetGlyphIndices(codes, count, glyphs));
    if (known) font_path(face.Get(), path, capacity);
    return known;
}

extern "C" int hayatty_draw_emoji(void* handle, HDC dc, const RECT* bounds, const wchar_t* text,
                                  UINT32 count, UINT32 ink, UINT32 background) noexcept {
    if (!handle) return 0;
    auto& renderer = *static_cast<EmojiRenderer*>(handle);
    const LONG w = bounds->right - bounds->left, h = bounds->bottom - bounds->top;
    if (w <= 0 || h <= 0 || !renderer.prepare(dc, w, h)) return 0;
    const HDC src = renderer.target->GetMemoryDC();
    const RECT rect{0, 0, w, h};
    SetDCBrushColor(src, color(background));
    if (!FillRect(src, &rect, static_cast<HBRUSH>(GetStockObject(DC_BRUSH)))) return 0;
    renderer.ink = color(ink);
    ComPtr<IDWriteTextLayout> layout;
    if (FAILED(renderer.writer->CreateTextLayout(text, count, renderer.format.Get(),
            24.f, 24.f, &layout)) || FAILED(layout->Draw(nullptr, &renderer, 0, 0))) return 0;
    return BitBlt(dc, bounds->left, bounds->top, w, h, src, 0, 0, SRCCOPY);
}
