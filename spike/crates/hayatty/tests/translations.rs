//! Parse both platform variants, including code excluded by the host's cfg.
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::{fs, path::Path};

fn japanese(text: &str) -> bool {
    text.chars().any(|c| matches!(c, 'ぁ'..='ヿ' | '一'..='鿿'))
}

fn check(tokens: TokenStream, path: &Path) {
    let mut previous = String::new();
    let mut before = String::new();
    for token in tokens {
        match token {
            TokenTree::Group(group) => {
                let inner = group.stream();
                if previous == "!"
                    && matches!(before.as_str(), "label" | "tr" | "tr_format" | "tr_wide")
                {
                    let mut args = inner.into_iter();
                    let Some(TokenTree::Literal(ja)) = args.next() else {
                        panic!("missing source in {path:?}")
                    };
                    args.next();
                    let Some(TokenTree::Literal(en)) = args.next() else {
                        panic!("missing translation for {ja}")
                    };
                    let en = en.to_string();
                    assert_ne!(en, "\"\"", "empty translation for {ja}");
                    // The native language name and the Japanese font sample stay visible in English.
                    assert!(
                        !japanese(&en) || en == "\"日本語\"" || en.starts_with("\"日本語 ABC 0123"),
                        "untranslated {en}"
                    );
                } else if !(group.delimiter() == Delimiter::Bracket
                    && (previous == "#" || (before == "#" && previous == "!"))
                    || before == "mod" && previous.ends_with("tests"))
                {
                    check(inner, path);
                }
                previous.clear();
            }
            TokenTree::Literal(literal) => {
                let text = literal.to_string();
                // --check exercises real Japanese cells and has fixed installer output.
                if path.ends_with("main.rs")
                    && matches!(
                        text.trim_matches('"'),
                        "A日本語B"
                            | "本"
                            | "x日本語の行"
                            | "x日本語"
                            | "の行"
                            | "履歴に残す日本語の行"
                            | "日本語  A日本語B は 8 セル"
                            | "折り返し  x日本語の行 を空白や改行なしでコピー"
                            | "履歴  圧縮後に幅を 8 桁から 13 桁に変えて復元"
                    )
                {
                    continue;
                }
                // Font identifiers, a glyph coverage probe, an invariant and a protocol regex.
                if text.contains('"')
                    && japanese(&text)
                    && !matches!(
                        text.as_str(),
                        "\"BIZ UDゴシック\""
                            | "\"システム標準\""
                            | "\"あア水\""
                            | "\"セル単位の UTF-8\""
                    )
                    && !text.starts_with("\"^[!-~ぁ-ゖ")
                {
                    panic!(
                        "UI text needs Japanese and English in {}: {text}",
                        path.display()
                    );
                }
                previous.clear();
            }
            other => {
                before = previous;
                previous = other.to_string();
            }
        }
    }
}

fn visit(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if matches!(
            path.file_stem().unwrap().to_str(),
            Some("tests" | "measure")
        ) {
            continue;
        }
        if path.is_dir() {
            visit(&path);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let source = fs::read_to_string(&path).unwrap();
            check(source.parse().unwrap(), &path);
        }
    }
}

#[test]
fn ui_strings_are_paired() {
    visit(Path::new("src"));
}

#[test]
fn fresh_process_uses_saved_override_without_modifying_config() {
    let root = std::env::temp_dir().join(format!("hayatty-language-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let dir = root.join("hayatty");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    for (key, heading) in [("en", "Open a terminal"), ("ja", "引数なしでターミナル")] {
        let text = format!("display-language = '{key}'\nsidebar = false\n");
        fs::write(&path, &text).unwrap();
        let help = std::process::Command::new(env!("CARGO_BIN_EXE_hayatty"))
            .arg("--help")
            .env("XDG_CONFIG_HOME", &root)
            .output()
            .unwrap();
        assert!(help.status.success());
        assert!(String::from_utf8(help.stdout).unwrap().contains(heading));
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
    fs::remove_dir_all(root).unwrap();
}
