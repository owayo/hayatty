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

#[cfg(all(windows, feature = "store"))]
#[test]
fn store_build_rejects_installer_verbs_and_passes_msix_validation() {
    for args in [
        &["--folder-menu", "on"][..],
        &["--folder-menu", "off"],
        &["--remove-batch-handler"],
    ] {
        let output = Command::new(CLI).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../packaging/store/package.ps1");
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(script)
        .args(["-Binary", CLI, "-TestOnly"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[cfg(any(all(windows, not(feature = "store")), target_os = "macos"))]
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

    let installer = |action: &str| {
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
        command
    };
    let run = |action: &str, success: bool| {
        let output = installer(action).output().unwrap();
        assert_eq!(output.status.success(), success, "{action}: {output:?}");
        output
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
        {
            let resources = app.join("Contents/Resources");
            assert!(resources.join("app.icns").is_file());
            let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../assets/fonts");
            for file in [
                "FiraCode-Regular.ttf",
                "FiraCode-Bold.ttf",
                "SymbolsNerdFontMono-Regular.ttf",
                "NOTICES.txt",
                "SHA256SUMS",
            ] {
                let bundled = fs::read(resources.join("fonts").join(file)).unwrap();
                assert!(
                    !bundled.is_empty() && bundled == fs::read(source.join(file)).unwrap(),
                    "{file}"
                );
            }
        }
        run("verify", true);
    }
    #[cfg(windows)]
    {
        use std::process::Stdio;

        let bundle = root.join("ConPTY");
        let license = fs::read_to_string(bundle.join("LICENSE.txt")).unwrap();
        let version = license
            .lines()
            .next()
            .unwrap()
            .strip_prefix("Microsoft.Windows.Console.ConPTY ")
            .unwrap()
            .strip_suffix(" (x64)")
            .unwrap();
        let props = include_str!("../../../../packaging/Directory.Packages.props");
        assert!(props.contains(&format!(r#"Version="{version}""#)));
        assert!(hayatty_pty::pinned_bundle(&bundle).is_ok());
        for name in ["conpty.dll", "OpenConsole.exe"] {
            let file = bundle.join(name);
            let original = fs::read(&file).unwrap();
            fs::write(&file, b"changed").unwrap();
            assert!(hayatty_pty::pinned_bundle(&bundle).is_err());
            for action in ["verify", "install", "uninstall"] {
                run(action, false);
                assert_eq!(fs::read(&file).unwrap(), b"changed");
            }
            fs::write(&file, original).unwrap();
        }

        // Reproduce the short interval when an exiting process still prevents
        // replacement. Wait for the first sharing violation, not a fixed delay.
        use std::io::{BufRead, BufReader};
        use std::os::windows::fs::OpenOptionsExt;
        for (release, changed) in [(true, false), (false, false), (true, true)] {
            let lock = fs::File::options()
                .read(true)
                .share_mode(3)
                .open(&bin)
                .unwrap();
            let mut child = installer("install")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdout = BufReader::new(child.stdout.take().unwrap());
            let mut line = Vec::new();
            let mut blocked = false;
            while stdout.read_until(b'\n', &mut line).unwrap() != 0 {
                if line.starts_with(b"Waiting for file release") {
                    blocked = true;
                    break;
                }
                line.clear();
            }
            if changed {
                fs::write(&bin, b"changed during update").unwrap();
            }
            let held = (!release).then_some(lock);
            let result = child.wait_with_output().unwrap();
            drop(held);
            assert!(blocked, "{result:?}");
            assert_eq!(result.status.success(), release && !changed, "{result:?}");
            if changed {
                assert_eq!(fs::read(&bin).unwrap(), b"changed during update");
                fs::copy(CLI, &bin).unwrap();
            }
            run("verify", true);
        }

        let start_bridge = |path: &Path| {
            Command::new(path)
                .arg("--mcp")
                .stdin(Stdio::piped())
                .spawn()
                .unwrap()
        };
        let mut other_bridge = start_bridge(Path::new(CLI));
        let mut installed = start_bridge(&bin);
        // Windows can report the same executable with the extended path prefix.
        let mut canonical = start_bridge(&bin.canonicalize().unwrap());
        run("verify", true);
        assert!(installed.try_wait().unwrap().is_none());
        assert!(canonical.try_wait().unwrap().is_none());
        run("install", true);
        assert!(installed.try_wait().unwrap().is_some());
        assert!(canonical.try_wait().unwrap().is_some());
        assert!(other_bridge.try_wait().unwrap().is_none());
        drop(other_bridge.stdin.take());
        assert!(other_bridge.wait().unwrap().success());
    }
    #[cfg(target_os = "macos")]
    {
        use std::{os::unix::fs::MetadataExt, process::Stdio};

        // Hold the installed executable open without launching a GUI or a shell.
        let mut child = Command::new(&bin)
            .arg("--mcp")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let identity = || {
            [app.as_path(), &bin, &root.join(".hayatty.sha256")]
                .map(|path| fs::metadata(path).unwrap().ino())
        };
        let original = identity();
        for action in ["install", "uninstall"] {
            let output = run(action, false);
            let reason = String::from_utf8_lossy(&output.stderr);
            assert!(
                reason.contains("終了") && reason.contains("再実行"),
                "{reason}"
            );
            assert!(child.try_wait().unwrap().is_none());
            assert_eq!(identity(), original);
        }
        run("verify", true);
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        run("install", true);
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

#[test]
fn mcp_flag_responds_over_stdio_without_a_window() {
    use std::{io::Write, process::Stdio};

    let mut child = Command::new(CLI)
        .arg("--mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_shared_tabs","arguments":{}}}
"#).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<serde_json::Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "hayatty");
    assert_eq!(lines[1]["result"]["tools"][0]["name"], "connect_tab");
    assert_eq!(lines[2]["result"]["content"][0]["text"], r#"{"tabs":[]}"#);
}
