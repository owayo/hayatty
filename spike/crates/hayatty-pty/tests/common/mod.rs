use std::path::PathBuf;

use hayatty_pty::{Backend, pinned_bundle};

pub fn backends() -> Vec<Backend> {
    let mut all = vec![Backend::Inbox];
    let dir = match std::env::var_os("HAYATTY_CONPTY_DIR") {
        Some(path) => PathBuf::from(path),
        None => {
            let path =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/conpty-pkg/x64");
            if !path.exists() {
                eprintln!("同梱版は未配置のため省略");
                return all;
            }
            path
        }
    };
    all.push(Backend::Bundled(
        pinned_bundle(&dir).expect("同梱版のファイルを照合できる"),
    ));
    all
}
