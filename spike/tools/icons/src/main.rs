//! アプリの PNG と UI 用の SVG から、README と各 OS 用のアイコンを書き出す。

use std::{error::Error, fs, path::Path};

use icns::{IconElement, IconFamily, IconType};
use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ExtendedColorType, ImageEncoder, RgbaImage, imageops};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn load(dir: &Path, size: u32) -> Result<RgbaImage> {
    let path = dir.join(format!("app_{size}.png"));
    let image = image::open(&path)?.into_rgba8();
    if image.dimensions() != (size, size) {
        return Err(format!("{} must be {size}x{size}", path.display()).into());
    }
    Ok(image)
}

// Windows selects a frame by DPI. AppKit uses the 2x PNG.
fn ui_icon(dir: &Path, name: &str, base: u32, render: impl Fn(u32) -> Vec<u8>) -> Result<()> {
    let mut frames = Vec::new();
    for quarters in [4, 5, 6, 7, 8, 10, 12, 16] {
        let size = base * quarters / 4;
        let pixels = render(size);
        let mut data = Vec::new();
        PngEncoder::new(&mut data).write_image(&pixels, size, size, ExtendedColorType::Rgba8)?;
        if size == 2 * base {
            fs::write(dir.join(format!("{name}.png")), &data)?;
        }
        frames.push(IcoFrame::with_encoded(
            data,
            size,
            size,
            ExtendedColorType::Rgba8,
        )?);
    }
    IcoEncoder::new(fs::File::create(dir.join(format!("{name}.ico")))?).encode_images(&frames)?;
    Ok(())
}

fn titlebar_icon(dir: &Path) -> Result<()> {
    let mut source = image::open(dir.join("app_transparent.png"))?.into_rgba32f();
    if source.dimensions() != (512, 512) {
        return Err("app_transparent.png must be 512x512".into());
    }
    // Filter premultiplied colors so hidden RGB never bleeds into the edge.
    for pixel in source.pixels_mut() {
        let [r, g, b, a] = pixel.0;
        pixel.0 = [r * a, g * a, b * a, a];
    }
    ui_icon(dir, "titlebar", 24, |size| {
        let mut frame = imageops::resize(&source, size, size, imageops::FilterType::Lanczos3);
        for pixel in frame.pixels_mut() {
            let [r, g, b, a] = pixel.0;
            pixel.0 = if a > 0.0 {
                [r / a, g / a, b / a, a]
            } else {
                [0.0; 4]
            };
        }
        DynamicImage::ImageRgba32F(frame).into_rgba8().into_raw()
    })
}

fn status_icon(dir: &Path, name: &str, color: [u8; 3]) -> Result<()> {
    let source = name.trim_end_matches("-light");
    let svg = fs::read(dir.join(format!("{source}-16.svg")))?;
    svg_icon(dir, name, &svg, 16.0, color)
}

fn svg_icon(dir: &Path, name: &str, svg: &[u8], width: f32, color: [u8; 3]) -> Result<()> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default(), &usvg::Resolvers::default())?;
    ui_icon(dir, name, 16, |size| {
        let mut image = tiny_skia::Pixmap::new(size, size).unwrap();
        let scale = size as f32 / width;
        let transform = tiny_skia::Transform::from_scale(scale, scale);
        resvg::render(&tree, transform, &mut image.as_mut());
        // Keep the antialiased coverage and supply straight RGB for PNG.
        let mut pixels = image.take();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[..3].copy_from_slice(&color);
        }
        pixels
    })
}

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let dir = root.join("assets/icons");
    let small = load(&dir, 128)?;
    let large = load(&dir, 512)?;
    let png = |size: u32| -> Result<Vec<u8>> {
        let source = if size <= 128 { &small } else { &large };
        let frame = imageops::resize(source, size, size, imageops::FilterType::Lanczos3);
        let mut data = Vec::new();
        PngEncoder::new_with_quality(&mut data, CompressionType::Default, FilterType::Adaptive)
            .write_image(&frame, size, size, ExtendedColorType::Rgba8)?;
        Ok(data)
    };

    let docs = root.join("docs/images");
    fs::create_dir_all(&docs)?;
    fs::write(docs.join("app.png"), png(256)?)?;

    let mut frames = Vec::new();
    for size in [16, 20, 24, 32, 40, 48, 64, 80, 96, 128, 256] {
        frames.push(IcoFrame::with_encoded(
            png(size)?,
            size,
            size,
            ExtendedColorType::Rgba8,
        )?);
    }
    let mut ico = Vec::new();
    IcoEncoder::new(&mut ico).encode_images(&frames)?;
    fs::write(dir.join("app.ico"), ico)?;

    // ICNS は同じピクセル数でも標準と Retina の枠を区別する。
    let mut family = IconFamily::new();
    for kind in [
        IconType::RGBA32_16x16,
        IconType::RGBA32_16x16_2x,
        IconType::RGBA32_32x32,
        IconType::RGBA32_32x32_2x,
        IconType::RGBA32_128x128,
        IconType::RGBA32_128x128_2x,
        IconType::RGBA32_256x256,
        IconType::RGBA32_256x256_2x,
        IconType::RGBA32_512x512,
    ] {
        let data = match kind.pixel_width() {
            128 => fs::read(dir.join("app_128.png"))?,
            512 => fs::read(dir.join("app_512.png"))?,
            size => png(size)?,
        };
        family.elements.push(IconElement::new(kind.ostype(), data));
    }
    let mut icns = Vec::new();
    family.write(&mut icns)?;
    fs::write(dir.join("app.icns"), icns)?;
    titlebar_icon(&dir)?;
    let mcp = fs::read(dir.join("mcp.svg"))?;
    svg_icon(&dir, "mcp", &mcp, 180.0, [255; 3])?;
    svg_icon(&dir, "mcp-light", &mcp, 180.0, [0; 3])?;
    let octicons = dir.join("octicons");
    status_icon(&octicons, "repo", [0x9e, 0xba, 0xe5])?;
    status_icon(&octicons, "git-branch", [0x63, 0xe6, 0xcb])?;
    status_icon(&octicons, "repo-light", [0x34, 0x52, 0x78])?;
    status_icon(&octicons, "git-branch-light", [0x00, 0x66, 0x5c])?;
    Ok(())
}
