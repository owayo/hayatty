use std::collections::BTreeMap;
use std::fs;

fn main() {
    const PROPS: &str = "../../../packaging/Directory.Packages.props";
    println!("cargo:rerun-if-changed={PROPS}");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let xml = fs::read_to_string(PROPS).expect("read Directory.Packages.props");
    let doc = roxmltree::Document::parse(&xml).expect("parse Directory.Packages.props");
    let mut pins = doc.descendants().filter(|node| {
        node.has_tag_name("PackageVersion")
            && node.attribute("Include") == Some("Microsoft.Windows.Console.ConPTY")
    });
    let pin = pins.next().expect("missing ConPTY package");
    assert!(pins.next().is_none(), "duplicate ConPTY package");
    let list = pin
        .children()
        .find(|n| n.has_tag_name("DepupSha256"))
        .and_then(|n| n.text())
        .expect("missing ConPTY checksums");
    let mut hashes = BTreeMap::new();
    for line in list.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let (hash, path) = line
            .split_once(char::is_whitespace)
            .expect("expected SHA-256 and path");
        assert!(
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid ConPTY checksum"
        );
        assert!(
            hashes.insert(path.trim(), hash).is_none(),
            "duplicate ConPTY checksum"
        );
    }
    assert!(hashes.contains_key("."), "missing ConPTY package checksum");
    for (key, path) in [
        (
            "HAYATTY_CONPTY_DLL_SHA256",
            "runtimes/win-x64/native/conpty.dll",
        ),
        (
            "HAYATTY_OPENCONSOLE_SHA256",
            "build/native/runtimes/x64/OpenConsole.exe",
        ),
    ] {
        let hash = hashes
            .get(path)
            .unwrap_or_else(|| panic!("missing checksum for {path}"));
        println!("cargo:rustc-env={key}={}", hash.to_ascii_lowercase());
    }
}
