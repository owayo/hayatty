use std::process::Command;

const CLI: &str = env!("CARGO_BIN_EXE_hayatty");

#[test]
fn checks_all_three_behaviors_and_rejects_unknown_options() {
    let result = Command::new(CLI).arg("--check").output().unwrap();
    let report = String::from_utf8(result.stdout).unwrap();
    assert!(result.status.success(), "{report}");
    for label in ["日本語", "折り返し", "履歴"] {
        assert!(
            report
                .lines()
                .any(|line| line.starts_with("OK") && line.contains(label)),
            "{report}"
        );
    }
    for flag in ["--help", "--version"] {
        let output = Command::new(CLI).arg(flag).output().unwrap();
        assert!(output.status.success());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("hayatty")
        );
    }
    let invalid = Command::new(CLI).arg("--unknown").output().unwrap();
    assert_eq!(invalid.status.code(), Some(2));
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn installs_updates_and_removes_only_the_managed_binary() {
    use std::{env, fs, path::Path};

    let root = env::temp_dir().join(format!("hayatty 導入 {}", std::process::id()));
    fs::create_dir(&root).unwrap();
    #[cfg(windows)]
    let app = root.join("hayatty.exe");
    #[cfg(windows)]
    let bin = app.clone();
    #[cfg(target_os = "macos")]
    let app = root.join("Hayatty.app");
    #[cfg(target_os = "macos")]
    let bin = app.join("Contents/MacOS/hayatty");
    let other = root.join("keep.txt");
    fs::write(&other, "keep").unwrap();

    let run = |action: &str, success: bool| {
        let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packaging");
        #[cfg(windows)]
        let mut command = {
            let mut ps = Command::new("powershell.exe");
            ps.args(["-NoProfile", "-NonInteractive", "-File"])
                .arg(scripts.join("local-windows.ps1"));
            ps
        };
        #[cfg(target_os = "macos")]
        let mut command = {
            let mut bash = Command::new("/bin/bash");
            bash.arg(scripts.join("local-macos.sh"));
            bash
        };
        command.env("INSTALL_DIR", &root).arg(action);
        if action == "install" {
            command.arg(CLI);
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.success(), success, "{action}: {output:?}");
    };

    // A same-named executable without a receipt is not ours to replace.
    fs::write(&app, "other").unwrap();
    run("install", false);
    run("uninstall", false);
    assert_eq!(fs::read(&app).unwrap(), b"other");
    fs::remove_file(&app).unwrap();

    for _ in 0..2 {
        run("install", true);
        #[cfg(windows)]
        assert_eq!(fs::read(&bin).unwrap(), fs::read(CLI).unwrap());
        #[cfg(target_os = "macos")]
        assert!(app.join("Contents/Resources/app.icns").is_file());
        run("verify", true);
    }
    let saved = root.join("saved");
    fs::rename(&bin, &saved).unwrap();
    fs::write(&bin, "changed").unwrap();
    run("verify", false);
    run("uninstall", false);
    assert_eq!(fs::read(&bin).unwrap(), b"changed");
    fs::remove_file(&bin).unwrap();
    fs::rename(saved, &bin).unwrap();
    run("uninstall", true);
    run("uninstall", true);
    assert!(!app.exists());
    assert_eq!(fs::read(&other).unwrap(), b"keep");
    fs::remove_file(other).unwrap();
    // Also catches leftover staging files and receipts.
    fs::remove_dir(root).unwrap();
}
