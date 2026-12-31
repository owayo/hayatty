#[path = "build/emoji.rs"]
mod emoji;
include!("src/emoji_normalize.rs");

fn main() {
    println!("cargo:rerun-if-changed=src/emoji_normalize.rs");
    println!("cargo:rerun-if-changed=build.rs");
    emoji_groups();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/changes/events.c");
        // Only `make check-targets` sets this. It links nothing, so it can run without Apple's
        // headers. Do not decide by the host: a real cross build still needs this C code.
        println!("cargo:rerun-if-env-changed=HAYATTY_CHECK_ONLY");
        if std::env::var("HAYATTY_CHECK_ONLY").as_deref() != Ok("1") {
            cc::Build::new()
                .file("src/changes/events.c")
                .compile("hayatty_events");
        }
        println!("cargo:rustc-link-lib=framework=CoreServices");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    }
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=src/emoji.cpp");
        cc::Build::new()
            .cpp(true)
            .file("src/emoji.cpp")
            .compile("hayatty_emoji");
        println!("cargo:rustc-link-lib=dwrite");
        println!("cargo:rerun-if-changed=src/windows/accessibility.cpp");
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .file("src/windows/accessibility.cpp")
            .compile("hayatty_accessibility");
        println!("cargo:rustc-link-lib=uiautomationcore");
        println!("cargo:rustc-link-lib=ole32");
        println!("cargo:rustc-link-lib=oleaut32");
        println!("cargo:rerun-if-changed=app.rc");
        println!("cargo:rerun-if-changed=app.manifest");
        println!("cargo:rerun-if-changed=../../../assets/icons/app.ico");
        println!("cargo:rerun-if-changed=../../../assets/icons/titlebar.ico");
        println!("cargo:rerun-if-changed=../../../assets/icons/mcp.ico");
        println!("cargo:rerun-if-changed=../../../assets/icons/mcp-light.ico");
        println!("cargo:rerun-if-changed=../../../assets/icons/octicons");
        embed_resource::compile_for("app.rc", ["hayatty"], embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed the Hayatty icons and manifest");
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            delay_load();
        }
    }
}

// The MCP relay and flags such as --version run this executable without a window. Load the DLLs
// they do not use on the first call instead. Windows includes all of these, so that call cannot
// fail because a file is missing. The hook in src/windows/delay_load.rs chooses where to look.
// Leave out ws2_32: std spells it WS2_32.dll and other crates ws2_32.dll. If a delayed DLL has two
// spellings, link.exe breaks its table without a warning.
#[cfg(windows)]
fn delay_load() {
    for dll in [
        "advapi32",
        "comctl32",
        "dwmapi",
        "dwrite",
        "gdi32",
        "gdiplus",
        "imm32",
        "iphlpapi",
        "msimg32",
        "ole32",
        "oleaut32",
        "shell32",
        "uiautomationcore",
        "user32",
        "userenv",
    ] {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}.dll");
    }
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
    // Take the DLLs that still load at startup from System32 (LOAD_LIBRARY_SEARCH_SYSTEM32).
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
}

// Build packed, read-only UTF-8 lists. No JSON parser or lookup table is
// needed in the app. Searching is the only operation that touches keywords.
fn emoji_groups() {
    println!("cargo:rerun-if-changed=build/emoji.rs");
    let mut dictionary = emoji::dictionary();
    let mut keywords = String::new();
    use emojis::Group;
    use std::{collections::BTreeSet, env, fmt::Write, path::PathBuf};
    let windows = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let mut groups = String::from("&[\n");
    // Joiners, variation selectors and tags only change how the others are drawn.
    let mut characters = BTreeSet::new();
    // The picker keeps the names and icons of these categories in the same order.
    for group in [
        Group::SmileysAndEmotion,
        Group::PeopleAndBody,
        Group::AnimalsAndNature,
        Group::FoodAndDrink,
        Group::TravelAndPlaces,
        Group::Activities,
        Group::Objects,
        Group::Symbols,
        Group::Flags,
    ] {
        let mut glyphs = String::new();
        for emoji in group.emojis() {
            let text = emoji.as_str();
            // The Windows font shows pairs of regional indicators as letters.
            if windows
                && group == Group::Flags
                && matches!(text.chars().next(), Some('\u{1f1e6}'..='\u{1f1ff}'))
            {
                continue;
            }
            glyphs.push_str(text);
            glyphs.push(' ');
            characters.extend(
                text.chars()
                    .filter(|c| !matches!(c, '\u{200d}' | '\u{fe0f}' | '\u{e0020}'..='\u{e007f}')),
            );
            dictionary
                .remove(&emoji::plain(text))
                .unwrap_or_default()
                .write(emoji, &mut keywords);
        }
        writeln!(groups, "{glyphs:?},").unwrap();
    }
    groups.push(']');
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("emoji_groups.rs"), groups).unwrap();
    let characters = format!("&{:?}", Vec::from_iter(characters));
    std::fs::write(out.join("emoji_characters.rs"), characters).unwrap();
    std::fs::write(out.join("emoji_keywords.tsv"), keywords).unwrap();
}
