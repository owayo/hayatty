use std::process::Command;

const CLI: &str = env!("CARGO_BIN_EXE_hayatty");

/// The integration tests launch the real executable, built without cfg(test).
#[cfg(windows)]
struct RelayData(std::path::PathBuf);

#[cfg(windows)]
impl RelayData {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("hayatty-mcp-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

#[cfg(windows)]
impl Drop for RelayData {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(windows)]
fn packaging_script(name: &str) -> Command {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packaging");
    let mut command = Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(folder.join(name));
    command
}

#[test]
fn checks_all_three_behaviors_and_rejects_unknown_options() {
    let result = Command::new(CLI).arg("--check").output().unwrap();
    let report = String::from_utf8(result.stdout).unwrap();
    assert!(result.status.success(), "{report}");
    // The explicit language overrides are covered in translations.rs.
    let labels = if report.contains("日本語") {
        ["日本語", "折り返し", "履歴"]
    } else {
        ["Japanese", "Wrapping", "Scrollback"]
    };
    assert_eq!(report.lines().count(), labels.len(), "{report}");
    for (line, label) in report.lines().zip(labels) {
        assert!(line.starts_with("OK") && line.contains(label), "{report}");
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
    let output = packaging_script("store/package.ps1")
        .args(["-Binary", CLI, "-TestOnly"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[cfg(windows)]
#[test]
fn setup_version_defaults_to_the_binary_and_accepts_a_numeric_release() {
    let version = |release: Option<&str>| {
        let mut command = packaging_script("windows-version.ps1");
        command.arg(CLI).env_remove("HAYATTY_VERSION");
        if let Some(value) = release {
            command.env("HAYATTY_VERSION", value);
        }
        command.output().unwrap()
    };
    for (release, expected) in [
        (
            None,
            option_env!("HAYATTY_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
        ),
        (Some("27.1.2"), "27.1.2"),
    ] {
        let output = version(release);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), expected);
    }
    assert!(!version(Some("27.1.2-beta")).status.success());
}

#[cfg(windows)]
fn failure(command: &mut Command) -> Option<String> {
    let output = command.output().unwrap();
    // PowerShell can break an error message in the middle of a word.
    let error = String::from_utf8_lossy(&output.stderr).replace("\r\n", "");
    (!output.status.success()).then_some(error)
}

#[cfg(windows)]
#[test]
fn installer_distinguishes_the_hosting_terminal_from_a_reused_pid() {
    let error = failure(&mut packaging_script("tests/installer-host.ps1"));
    assert_eq!(error, None);
}

/// Holds only what the import check reads, so it cannot run.
#[cfg(windows)]
fn executable(is_64_bit: bool, imports: &[&str], delayed: &[&str]) -> Vec<u8> {
    const ADDRESS: u32 = 0x1000;
    const OFFSET: u32 = 0x200;
    // The only section contains both tables and the names.
    let mut section = Vec::new();
    let tables = [(imports, 20, 12), (delayed, 32, 4)].map(|(names, row_size, name_at)| {
        let table = section.len();
        section.resize(table + row_size * (names.len() + 1), 0);
        for (row, name) in names.iter().enumerate() {
            let address = ADDRESS + section.len() as u32;
            section.extend_from_slice(name.as_bytes());
            section.push(0);
            let field = table + row_size * row + name_at;
            section[field..field + 4].copy_from_slice(&address.to_le_bytes());
        }
        ADDRESS + table as u32
    });

    let mut file = vec![0; OFFSET as usize];
    let mut put = |at: usize, value: u32| file[at..at + 4].copy_from_slice(&value.to_le_bytes());
    let (magic, directories) = if is_64_bit { (0x20b, 112) } else { (0x10b, 96) };
    let header_size = directories + 16 * 8;
    put(0, u32::from_le_bytes(*b"MZ\0\0"));
    put(0x3c, 0x40);
    put(0x40, u32::from_le_bytes(*b"PE\0\0"));
    put(0x44, 1 << 16); // the number of sections
    put(0x54, header_size as u32);
    put(0x58, magic);
    put(0x58 + directories + 8, tables[0]);
    put(0x58 + directories + 13 * 8, tables[1]);
    let section_header = 0x58 + header_size;
    put(section_header + 12, ADDRESS);
    put(section_header + 16, section.len() as u32);
    put(section_header + 20, OFFSET);
    file.extend(section);
    file
}

#[cfg(windows)]
#[test]
fn the_app_needs_only_dlls_that_windows_includes() {
    use std::{env, fs, path::Path};

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packaging/imports.ps1");
    let check = |file: &Path| {
        failure(
            Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(". $env:SCRIPT; Assert-HayattyImport $env:FILE")
                .env("SCRIPT", &script)
                .env("FILE", file),
        )
    };
    assert_eq!(check(Path::new(CLI)), None);

    let file = env::temp_dir().join(format!("hayatty imports {}.exe", std::process::id()));
    for (is_64_bit, imports, delayed, missing) in [
        (
            true,
            &["KERNEL32.dll", "api-ms-win-crt-heap-l1-1-0.dll"][..],
            &["icu.dll"][..],
            "",
        ),
        (
            true,
            &["VCRUNTIME140.dll", "kernel32.dll", "ucrtbased.dll"],
            &[],
            "VCRUNTIME140.dll, ucrtbased.dll",
        ),
        (
            true,
            &["kernel32.dll"],
            &["user32.dll", "MSVCP140.dll"],
            "MSVCP140.dll",
        ),
        // The setup program is a 32-bit file.
        (
            false,
            &["KERNEL32.dll", "CONCRT140.dll"],
            &["vcomp140.dll"],
            "CONCRT140.dll, vcomp140.dll",
        ),
    ] {
        fs::write(&file, executable(is_64_bit, imports, delayed)).unwrap();
        match check(&file) {
            None => assert_eq!(missing, ""),
            Some(error) => {
                assert!(error.contains(&format!(" needs {missing}. ")), "{error}");
            }
        }
    }
    fs::remove_file(file).unwrap();
}

#[cfg(windows)]
#[test]
fn packages_refuse_an_app_that_needs_the_visual_cpp_runtime() {
    use std::{env, fs};

    let root = env::temp_dir().join(format!("hayatty runtime {}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let app = root.join("hayatty.exe");
    let imports = ["KERNEL32.dll", "VCRUNTIME140.dll"];
    fs::write(&app, executable(true, &imports, &[])).unwrap();
    let target = root.join("installed");
    for (script, args) in [
        ("local-windows.ps1", &["install"][..]),
        ("package-windows.ps1", &[]),
        ("store/package.ps1", &["-TestOnly"]),
    ] {
        let mut command = packaging_script(script);
        let error = failure(command.args(args).arg(&app).env("INSTALL_DIR", &target)).unwrap();
        assert!(error.contains(" needs VCRUNTIME140.dll. "), "{error}");
    }
    assert!(!target.exists());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(all(windows, not(feature = "store")))]
#[test]
fn updates_only_an_intact_conpty_bundle() {
    use std::{env, fs, io::Write, os::windows::fs::OpenOptionsExt, path::Path};

    let root = env::temp_dir().join(format!("hayatty upgrade {}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packaging");
    for name in [
        "local-windows.ps1",
        "installer-host.ps1",
        "imports.ps1",
        "conpty.ps1",
        "conpty-LICENSE.txt",
        "Directory.Packages.props",
    ] {
        fs::copy(scripts.join(name), root.join(name)).unwrap();
    }
    // Supply two offline packages in the isolated copy. Keep the real receipt,
    // license, member validation and file replacement paths.
    fs::OpenOptions::new()
        .append(true)
        .open(root.join("conpty.ps1"))
        .unwrap()
        .write_all(
            br#"
$fixture = Join-Path $PSScriptRoot $env:TEST_VERSION
$conptyPackage.Version = $env:TEST_VERSION
$conptyPackage.License = [IO.File]::ReadAllText("$PSScriptRoot\conpty-LICENSE.txt").Replace('{version}', $env:TEST_VERSION)
foreach ($member in @($conptyFiles.Keys)) {
    $conptyFiles[$member] = (Get-FileHash -LiteralPath (Join-Path $fixture $member)).Hash
}
function New-HayattyConPty([string] $Folder) {
    [void][IO.Directory]::CreateDirectory($Folder)
    foreach ($member in $conptyFiles.Keys) {
        [IO.File]::Copy((Join-Path $fixture $member), (Join-Path $Folder $member))
    }
    [IO.File]::WriteAllText("$Folder\LICENSE.txt", $conptyPackage.License)
    Assert-HayattyConPty $Folder
}
"#,
        )
        .unwrap();
    let old = "1.0.0";
    let new = "2.0.0";
    for version in [old, new] {
        let package = root.join(version);
        fs::create_dir(&package).unwrap();
        for name in ["conpty.dll", "OpenConsole.exe"] {
            fs::write(package.join(name), format!("{name} {version}")).unwrap();
        }
    }
    let previous = root.join("previous.exe");
    fs::copy(CLI, &previous).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&previous)
        .unwrap()
        .write_all(b"previous build")
        .unwrap();
    let target = root.join("installed");
    let run = |version: &str, action: &str, success: bool| {
        let mut command = Command::new("powershell.exe");
        command
            .args(["-NoProfile", "-NonInteractive", "-File"])
            .arg(root.join("local-windows.ps1"))
            .arg(action)
            .env("TEST_VERSION", version)
            .env("INSTALL_DIR", &target);
        if action == "install" {
            command.arg(if version == old {
                &previous
            } else {
                Path::new(CLI)
            });
        }
        let output = command.output().unwrap();
        assert_eq!(
            output.status.success(),
            success,
            "{version} {action}: {output:?}"
        );
    };
    let app = target.join("hayatty.exe");
    let receipt = target.join(".hayatty.exe.sha256");
    let bundle = target.join("ConPTY");
    let dll = bundle.join("conpty.dll");
    let host = bundle.join("OpenConsole.exe");
    let license = bundle.join("LICENSE.txt");
    run(old, "install", true);
    let record = fs::read_to_string(&receipt).unwrap();
    let check_old = || {
        assert_eq!(fs::read(&app).unwrap(), fs::read(&previous).unwrap());
        assert_eq!(fs::read_to_string(&receipt).unwrap(), record);
        assert_eq!(fs::read_dir(&target).unwrap().count(), 3);
        assert_eq!(fs::read_dir(&bundle).unwrap().count(), 3);
        run(old, "verify", true);
    };
    // A hash-only receipt cannot claim arbitrary files, even at the current pins.
    fs::write(&receipt, record.lines().next().unwrap()).unwrap();
    run(old, "install", false);
    fs::write(&receipt, record.replace(old, new)).unwrap();
    run(new, "install", false);
    fs::write(&receipt, &record).unwrap();
    let link = root.join("linked.dll");
    fs::hard_link(&dll, &link).unwrap();
    run(new, "install", false);
    assert_eq!(fs::read(&link).unwrap(), b"conpty.dll 1.0.0");
    fs::remove_file(link).unwrap();
    for member in [&dll, &host, &license] {
        let saved = fs::read(member).unwrap();
        fs::write(member, "edited").unwrap();
        run(new, "install", false);
        assert_eq!(fs::read(member).unwrap(), b"edited");
        fs::write(member, saved).unwrap();
    }
    let extra = bundle.join("keep.txt");
    fs::write(&extra, "keep").unwrap();
    run(new, "install", false);
    assert_eq!(fs::read(&extra).unwrap(), b"keep");
    fs::remove_file(extra).unwrap();
    let lock = |file: &Path| {
        fs::File::options()
            .read(true)
            .share_mode(3)
            .open(file)
            .unwrap()
    };
    for file in [&license, &receipt] {
        let held = lock(file);
        run(new, "install", false);
        drop(held);
        check_old();
    }
    // An unchanged bundle needs no replacement.
    let held = lock(&dll);
    run(old, "install", true);
    drop(held);
    check_old();
    run(new, "install", true);
    run(new, "verify", true);
    assert_eq!(fs::read(app).unwrap(), fs::read(CLI).unwrap());
    assert_eq!(fs::read(dll).unwrap(), b"conpty.dll 2.0.0");
    assert_eq!(fs::read(host).unwrap(), b"OpenConsole.exe 2.0.0");
    assert!(fs::read_to_string(license).unwrap().contains(new));
    assert!(fs::read_to_string(receipt).unwrap().contains(new));
    assert_eq!(fs::read_dir(&target).unwrap().count(), 3);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn interrupted_install_restores_the_bundle_and_receipt_together() {
    use std::{env, fs, os::unix::fs::MetadataExt, path::Path};

    let root = env::temp_dir().join(format!("hayatty interrupt {}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packaging");
    let target = root.join("install");
    let run = |dir: &Path, action: &str, mode: &str| {
        Command::new("/bin/bash")
            .arg(dir.join("local-macos.sh"))
            .args([action, CLI])
            .env("INSTALL_DIR", &target)
            .env("CHECK_MODE", mode)
            .output()
            .unwrap()
    };
    // Only replace the bundle builder. Send SIGINT from inside the installed --check.
    fs::copy(scripts.join("local-macos.sh"), root.join("local-macos.sh")).unwrap();
    fs::write(
        root.join("bundle-macos.sh"),
        r#"set -eu
mkdir -p "$2/Contents/MacOS"
cat > "$2/Contents/MacOS/hayatty" <<'CHECK'
#!/bin/bash
[[ "$1" == --check ]] || exit 2
if [[ "$CHECK_MODE" == interrupt ]]; then
    kill -INT "$PPID"
    exit 0
fi
exit 1
CHECK
chmod +x "$2/Contents/MacOS/hayatty"
"#,
    )
    .unwrap();
    let normal = |action| {
        let out = run(&scripts, action, "");
        assert!(out.status.success(), "{action}: {out:?}");
    };
    let interrupted = || {
        let out = run(&root, "install", "interrupt");
        assert_eq!(out.status.code(), Some(130), "{out:?}");
    };
    interrupted();
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    normal("install");
    let identity = || {
        ["Hayatty.app", ".hayatty.sha256"]
            .map(|name| fs::metadata(target.join(name)).unwrap().ino())
    };
    let original = identity();
    interrupted();
    assert_eq!(identity(), original);
    normal("verify");
    assert!(!run(&root, "install", "fail").status.success());
    assert_eq!(identity(), original);
    normal("verify");
    normal("install");
    normal("uninstall");
    fs::remove_dir(target).unwrap();
    fs::remove_dir_all(root).unwrap();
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
        #[cfg(windows)]
        let mut command = packaging_script("local-windows.ps1");
        #[cfg(target_os = "macos")]
        let mut command = {
            let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packaging");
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
            let expected = option_env!("HAYATTY_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
            for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
                let output = Command::new("/usr/libexec/PlistBuddy")
                    .arg("-c")
                    .arg(format!("Print :{key}"))
                    .arg(app.join("Contents/Info.plist"))
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{output:?}");
                assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), expected);
            }
            let resources = app.join("Contents/Resources");
            assert!(resources.join("app.icns").is_file());
            for lang in ["en", "ja"] {
                let file = resources.join(format!("{lang}.lproj/InfoPlist.strings"));
                let text = fs::read_to_string(file).unwrap();
                assert!(text.contains("NSLocalNetworkUsageDescription"));
                assert!(text.contains("ssh") && text.contains("curl"));
                assert!(text.contains("NSAppleEventsUsageDescription"));
            }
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
        // Only this signed pair shipped before the receipt included ConPTY.
        if version == "1.25.261109001" {
            let receipt = root.join(".hayatty.exe.sha256");
            let record = fs::read_to_string(&receipt).unwrap();
            fs::write(&receipt, record.lines().next().unwrap()).unwrap();
            run("verify", true);
            run("install", true);
            assert_eq!(fs::read_to_string(receipt).unwrap(), record);
        }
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

        // Permit the ownership checks to read every file, but deny deletion.
        // Both the app and the bundle must be intact after either failure.
        let kept = bundle.join("keep.txt");
        let contents = || {
            [&root, &bundle].map(|dir| {
                fs::read_dir(dir)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect::<std::collections::BTreeSet<_>>()
            })
        };
        for locked in [bundle.join("LICENSE.txt"), root.join(".hayatty.exe.sha256")] {
            fs::write(&kept, "keep in bundle").unwrap();
            let before = contents();
            let lock = fs::File::options()
                .read(true)
                .share_mode(3)
                .open(&locked)
                .unwrap();
            run("uninstall", false);
            drop(lock);
            assert_eq!(contents(), before, "{locked:?}");
            run("verify", true);

            run("uninstall", true);
            assert_eq!(fs::read(&kept).unwrap(), b"keep in bundle");
            fs::remove_file(&kept).unwrap();
            fs::remove_dir(&bundle).unwrap();
            assert_eq!(fs::read(&other).unwrap(), b"keep");
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
            run("install", true);
        }

        let data = RelayData::new();
        let start_bridge = |path: &Path| {
            Command::new(path)
                .arg("--mcp")
                .env("LOCALAPPDATA", &data.0)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap()
        };
        let mut other_bridge = start_bridge(Path::new(CLI));
        let mut installed = start_bridge(&bin);
        // Windows can report the same executable with the extended path prefix.
        let mut canonical = start_bridge(&bin.canonicalize().unwrap());
        run("uninstall", false);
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

    let mut bridge = Command::new(CLI);
    #[cfg(windows)]
    let data = RelayData::new();
    #[cfg(windows)]
    bridge.env("LOCALAPPDATA", &data.0);
    let mut child = bridge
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
    #[cfg(windows)]
    assert!(data.0.join("Hayatty/mcp").is_dir());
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

#[cfg(windows)]
#[test]
fn the_mcp_relay_does_not_load_dlls_for_the_window() {
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Write},
        process::Stdio,
    };

    let data = RelayData::new();
    let mut relay = Command::new(CLI)
        .arg("--mcp")
        .env("LOCALAPPDATA", &data.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = relay.stdin.take().unwrap();
    let mut output = BufReader::new(relay.stdout.take().unwrap());
    for (method, params) in [
        (
            "initialize",
            json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
        ),
        ("tools/list", json!({})),
        (
            "tools/call",
            json!({"name":"list_pending_tabs","arguments":{}}),
        ),
        (
            "tools/call",
            json!({"name":"list_shared_tabs","arguments":{}}),
        ),
    ] {
        let request = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        writeln!(input, "{request}").unwrap();
        let mut reply = String::new();
        output.read_line(&mut reply).unwrap();
        assert!(reply.contains(r#""result""#), "{reply}");
    }
    let modules = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!(
            "(Get-Process -Id {}).Modules.ModuleName",
            relay.id()
        ))
        .output()
        .unwrap();
    drop(input);
    assert!(relay.wait().unwrap().success());
    let modules = String::from_utf8_lossy(&modules.stdout).to_lowercase();
    let modules: Vec<_> = modules.lines().collect();
    assert!(modules.contains(&"kernel32.dll"), "{modules:?}");
    for dll in ["user32.dll", "gdi32.dll", "gdiplus.dll", "dwrite.dll"] {
        assert!(!modules.contains(&dll), "{modules:?}");
    }
}

#[cfg(windows)]
#[test]
fn dlls_beside_the_app_are_not_loaded() {
    use std::{env, fs, thread, time::Duration};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetErrorMode(mode: u32) -> u32;
    }
    // SAFETY: this only sets a flag, SEM_FAILCRITICALERRORS. The app inherits it, so a bad DLL
    // ends the start with an exit code instead of a dialog.
    unsafe { SetErrorMode(1) };

    let root = env::temp_dir().join(format!("hayatty dlls {}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let app = root.join("hayatty.exe");
    fs::copy(CLI, &app).unwrap();
    for dll in [
        "bcryptprimitives",
        "dwmapi",
        "dwrite",
        "iphlpapi",
        "msimg32",
        "userenv",
    ] {
        fs::write(root.join(dll).with_extension("dll"), "not a DLL").unwrap();
    }
    let output = Command::new(app)
        .arg("--help")
        // The app then has to ask userenv.dll for the profile folder.
        .env_remove("USERPROFILE")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap();
    // Windows can keep the executable open for a moment after it exits.
    let mut left = 100;
    while let Err(error) = fs::remove_dir_all(&root) {
        left -= 1;
        assert!(left > 0, "{error}");
        thread::sleep(Duration::from_millis(50));
    }
    assert!(output.status.success(), "{output:?}");
}

/// link.exe breaks the delay-load table of a DLL if import libraries spell its name in two ways.
/// Some of the calls then use slots outside the table and crash, so count both.
#[cfg(windows)]
#[test]
fn every_delayed_call_has_a_slot_in_the_table_of_its_dll() {
    use std::collections::HashSet;

    let file = std::fs::read(CLI).unwrap();
    let number = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
    let header = number(0x3c) as usize + 24;
    let sections: Vec<_> = (0..number(header - 18) as usize & 0xffff)
        .map(|i| header + (number(header - 4) as usize & 0xffff) + 40 * i)
        .map(|at| [12, 16, 20].map(|field| number(at + field)))
        .collect();
    // Tables hold memory addresses. Sections map them to positions in the file.
    let find = |address: u32| {
        sections
            .iter()
            .find(|[start, size, _]| (*start..start + size).contains(&address))
            .map(|[start, _, at]| (address - start + at) as usize)
    };

    let (mut tables, mut slots) = (HashSet::new(), 0);
    let mut table = number(header + 112 + 8 * 13);
    while number(find(table).unwrap() + 4) != 0 {
        let names = number(find(table).unwrap() + 16);
        slots += (0..)
            .take_while(|i| number(find(names + 8 * i).unwrap()) != 0)
            .count();
        tables.insert(table);
        table += 32;
    }

    // A call goes through `lea rax, [slot]` and `jmp` to code with `lea rcx, [table]`.
    let [start, size, at] = sections[0].map(|n| n as usize);
    let code = &file[at..at + size];
    // The distance is signed and counts from the end of the instruction.
    let target = |end: usize| ((start + end) as u32).wrapping_add(number(at + end - 4));
    let calls = (12..size)
        .filter(|&end| code[end - 12..].starts_with(&[0x48, 0x8d, 0x05]) && code[end - 5] == 0xe9)
        .filter_map(|end| find(target(end))?.checked_sub(at))
        .filter(|&shared| {
            let load = [0x48, 0x8d, 0x0d];
            (shared..size.min(shared + 96) - 7)
                .find(|&i| code[i..].starts_with(&load))
                .is_some_and(|i| tables.contains(&target(i + 7)))
        })
        .count();
    assert!(slots > 0);
    assert_eq!(calls, slots, "see delay_load in build.rs");
}
