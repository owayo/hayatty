// GDI's TextOutW only draws a monochrome outline. Use the Windows color
// font renderer on the small icon rectangle in the existing back buffer.
#include <d2d1_2.h>
#include <new>
#include <dwrite.h>
#include <wrl/client.h>

using Microsoft::WRL::ComPtr;

namespace {
struct EmojiRenderer {
    ComPtr<ID2D1Factory> factory;
    ComPtr<IDWriteFactory> writer;
    ComPtr<ID2D1DCRenderTarget> target;
    ComPtr<IDWriteTextFormat> format;
    ComPtr<ID2D1SolidColorBrush> brush;

    bool prepare() {
        if (!factory && FAILED(D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, factory.GetAddressOf())))
            return false;
        if (!writer && FAILED(DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED,
                __uuidof(IDWriteFactory), reinterpret_cast<IUnknown**>(writer.GetAddressOf()))))
            return false;
        if (!format) {
            if (FAILED(writer->CreateTextFormat(L"Segoe UI Emoji", nullptr,
                    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL, 19.f, L"en-US", &format))) return false;
            format->SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            format->SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            format->SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        }
        if (!target) {
            const auto props = D2D1::RenderTargetProperties(D2D1_RENDER_TARGET_TYPE_DEFAULT,
                D2D1::PixelFormat(DXGI_FORMAT_B8G8R8A8_UNORM, D2D1_ALPHA_MODE_IGNORE));
            if (FAILED(factory->CreateDCRenderTarget(&props, &target))) return false;
        }
        return brush || SUCCEEDED(target->CreateSolidColorBrush(D2D1::ColorF(0u), &brush));
    }
};
}

// Release DirectWrite on the UI thread before it exits. A thread_local
// destructor would release COM objects while the loader lock is held.
extern "C" void* hayatty_emoji_create() noexcept {
    return new (std::nothrow) EmojiRenderer;
}
extern "C" void hayatty_emoji_destroy(void* handle) noexcept {
    delete static_cast<EmojiRenderer*>(handle);
}

extern "C" int hayatty_draw_emoji(void* handle, HDC dc, const RECT* bounds, const wchar_t* text,
                                  UINT32 count, UINT32 ink, UINT32 background) noexcept {
    if (!handle) return 0;
    auto& renderer = *static_cast<EmojiRenderer*>(handle);
    if (!renderer.prepare()) return 0;
    auto* target = renderer.target.Get();
    if (FAILED(target->BindDC(dc, bounds))) return 0;
    const float dpi = 96.f * (bounds->right - bounds->left) / 24.f;
    target->SetDpi(dpi, dpi);
    renderer.brush->SetColor(D2D1::ColorF(ink));
    target->BeginDraw();
    target->Clear(D2D1::ColorF(background));
    target->DrawText(text, count, renderer.format.Get(), D2D1::RectF(0, 0, 24, 24),
        renderer.brush.Get(), D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP);
    const HRESULT hr = target->EndDraw();
    if (hr == D2DERR_RECREATE_TARGET) {
        renderer.brush.Reset();
        renderer.target.Reset();
    }
    return SUCCEEDED(hr);
}
