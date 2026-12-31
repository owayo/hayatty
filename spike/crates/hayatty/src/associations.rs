//! Explorer のユーザー別の動詞を管理する。フォルダの既定動作と UserChoice は変更しない。
use std::io;
use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE},
};

const VERB: &str = "Hayatty.Run";
const TYPES: [&str; 2] = ["batfile", "cmdfile"];
const FOLDERS: [(&str, &str); 2] = [
    (r"Directory\shell\Hayatty.OpenHere", "%1"),
    (r"Directory\Background\shell\Hayatty.OpenHere", "%V"),
];

fn folder_command(exe: &str, placeholder: &str) -> String {
    // A root such as C:\ must not escape the closing quote.
    format!(r#""{exe}" --directory "{placeholder}\.""#)
}

fn folder_owner(root: &RegKey, path: &str, cmd: &str) -> io::Result<Option<bool>> {
    match root.open_subkey(path) {
        Ok(key) => Ok(Some(
            key.open_subkey("command")
                .and_then(|c| c.get_value::<String, _>(""))
                .is_ok_and(|value| value == cmd),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// Refresh only verbs owned by this executable. Do not register anything or
// change the user's default command when the display language changes.
#[cfg(not(feature = "store"))]
pub fn refresh_titles() -> io::Result<()> {
    let root = classes()?;
    let exe = std::env::current_exe()?;
    let cmd = command()?;
    let mut changed = false;
    let mut update = |path: &str, title: &str| -> io::Result<()> {
        let key = root.open_subkey_with_flags(path, KEY_READ | KEY_WRITE)?;
        if key.get_value::<String, _>("").as_deref().ok() != Some(title) {
            key.set_value("", &title)?;
            changed = true;
        }
        Ok(())
    };
    for (path, arg) in FOLDERS {
        if folder_owner(&root, path, &folder_command(&exe.to_string_lossy(), arg))? == Some(true) {
            update(path, tr!("Hayatty で開く", "Open with Hayatty"))?;
        }
    }
    for class in TYPES {
        let shell = format!(r"{class}\shell");
        if root.open_subkey(&shell).is_ok_and(|key| owns(&key, &cmd)) {
            update(
                &format!(r"{shell}\{VERB}"),
                tr!("Hayatty で実行", "Run with Hayatty"),
            )?;
        }
    }
    if changed {
        notify_explorer();
    }
    Ok(())
}

pub fn folder_menu_enabled() -> bool {
    let (Ok(root), Ok(exe)) = (classes(), std::env::current_exe()) else {
        return false;
    };
    FOLDERS.iter().any(|(path, arg)| {
        matches!(
            folder_owner(&root, path, &folder_command(&exe.to_string_lossy(), arg)),
            Ok(Some(true))
        )
    })
}

fn folder_change(root: &RegKey, exe: &str, entry: (&str, &str), on: bool) -> io::Result<bool> {
    let (path, arg) = entry;
    let cmd = folder_command(exe, arg);
    match (on, folder_owner(root, path, &cmd)?) {
        (false, Some(true)) => {
            root.delete_subkey_all(path)?;
            return Ok(true);
        }
        (false, _) => return Ok(false),
        (true, Some(true)) => {
            // Upgrade the previous label without touching a different installation's verb.
            root.open_subkey_with_flags(path, KEY_WRITE)?
                .set_value("", &tr!("Hayatty で開く", "Open with Hayatty"))?;
            return Ok(false);
        }
        (true, Some(false)) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                tr!(
                    "別の Hayatty のフォルダメニューが登録されています。",
                    "Another copy of Hayatty owns the folder menu."
                ),
            ));
        }
        (true, None) => {}
    }
    let key = root.create_subkey(path)?.0;
    let register = || -> io::Result<()> {
        key.set_value("", &tr!("Hayatty で開く", "Open with Hayatty"))?;
        key.set_value("Icon", &format!(r#""{exe}",0"#))?;
        key.create_subkey("command")?.0.set_value("", &cmd)
    };
    if let Err(error) = register() {
        let _ = root.delete_subkey_all(path);
        return Err(error);
    }
    Ok(true)
}

fn folder_pair(root: &RegKey, exe: &str, on: bool) -> io::Result<()> {
    let changed = folder_change(root, exe, FOLDERS[0], on)?;
    if let Err(error) = folder_change(root, exe, FOLDERS[1], on) {
        if changed {
            let _ = folder_change(root, exe, FOLDERS[0], !on);
        }
        return Err(error);
    }
    Ok(())
}

pub fn set_folder_menu(on: bool) -> io::Result<()> {
    let root = match classes() {
        Err(e) if !on && e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    folder_pair(&root, &std::env::current_exe()?.to_string_lossy(), on)?;
    notify_explorer();
    Ok(())
}

/// Windows 11 blocks script files by default. The policy in the arguments applies to this process only.
fn register(script: &std::path::Path) -> io::Result<std::process::Command> {
    use std::os::windows::process::CommandExt;
    let windows = std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("Windows"))?;
    let shell =
        std::path::Path::new(&windows).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = std::process::Command::new(shell);
    command
        .args(["-NoProfile", "-NonInteractive"])
        .args(["-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
        .arg("-Interactive")
        .creation_flags(0x08000000);
    Ok(command)
}

// Settings can be used after a silent installation or a declined Windows consent prompt.
pub fn enable_primary_menu() -> io::Result<()> {
    let script = std::env::current_exe()?.with_file_name("Hayatty.Explorer.ps1");
    register_primary_menu(&script)
}

pub(crate) fn register_primary_menu(script: &std::path::Path) -> io::Result<()> {
    if !script.is_file() {
        return Err(io::Error::other(tr!(
            "「その他のオプションを確認」から開けます。",
            "Available under “Show more options”."
        )));
    }
    let mut command = register(script)?;
    let mut child = {
        // The script may wait for consent, so it must not hold the pipe of a Git command.
        let _inheriting = hayatty_pty::inheritance_lock();
        command.spawn()?
    };
    registration_result(child.wait()?.code())
}

fn registration_result(code: Option<i32>) -> io::Result<()> {
    match code {
        Some(0) => Ok(()),
        Some(1223) => Err(io::Error::other(tr!(
            "登録をキャンセルしました。「その他のオプションを確認」から開けます。",
            "Canceled. Use “Show more options”."
        ))),
        _ => Err(io::Error::other(tr!(
            "登録に失敗しました。「その他のオプションを確認」から開けます。",
            "Registration failed. Use “Show more options”."
        ))),
    }
}

fn command() -> io::Result<String> {
    Ok(format!(
        r#""{}" --batch "%1""#,
        std::env::current_exe()?.display()
    ))
}
fn classes() -> io::Result<RegKey> {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(r"Software\Classes", KEY_READ | KEY_WRITE)
}
fn default_verb(key: &RegKey) -> io::Result<Option<String>> {
    match key.get_value::<String, _>("") {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn owns(shell: &RegKey, cmd: &str) -> bool {
    shell
        .open_subkey(format!(r"{VERB}\command"))
        .and_then(|c| c.get_value::<String, _>(""))
        .is_ok_and(|s| s == cmd)
}
pub fn enabled() -> bool {
    let (Ok(root), Ok(cmd)) = (classes(), command()) else {
        return false;
    };
    TYPES.iter().any(|t| {
        root.open_subkey(format!(r"{t}\shell"))
            .is_ok_and(|k| owns(&k, &cmd))
    })
}

fn change(root: &RegKey, class: &str, cmd: &str, on: bool) -> io::Result<bool> {
    let path = format!(r"{class}\shell");
    let shell = match root.open_subkey_with_flags(&path, KEY_READ | KEY_WRITE) {
        Ok(key) => key,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if !on {
                return Ok(false);
            }
            root.create_subkey(&path)?.0
        }
        Err(e) => return Err(e),
    };
    let current = default_verb(&shell)?;
    if !on {
        if !owns(&shell, cmd) {
            return Ok(false);
        }
        if current.as_deref() == Some(VERB) {
            let key = shell.open_subkey(VERB)?;
            if let Ok(old) = key.get_value::<String, _>("PreviousVerb") {
                shell.set_value("", &old)?;
            } else {
                shell.delete_value("")?;
            }
        }
        shell.delete_subkey_all(VERB)?;
        return Ok(true);
    }
    if owns(&shell, cmd) {
        return Ok(false);
    }
    if shell.open_subkey(VERB).is_ok() || current.as_deref() == Some(VERB) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            tr!(
                "別の Hayatty の設定が残っています。先にそのアプリで解除してください。",
                "Remove the settings in the other copy of Hayatty first."
            ),
        ));
    }
    let key = shell.create_subkey(VERB)?.0;
    let setup = || -> io::Result<()> {
        if let Some(old) = current {
            key.set_value("PreviousVerb", &old)?;
        }
        key.set_value("", &tr!("Hayatty で実行", "Run with Hayatty"))?;
        key.set_value(
            "Icon",
            &format!(r#""{}",0"#, std::env::current_exe()?.display()),
        )?;
        key.create_subkey("command")?.0.set_value("", &cmd)?;
        shell.set_value("", &VERB)
    };
    if let Err(e) = setup() {
        let _ = shell.delete_subkey_all(VERB);
        return Err(e);
    }
    Ok(true)
}
pub fn set(on: bool) -> io::Result<()> {
    let root = match classes() {
        Err(e) if !on && e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    let cmd = command()?;
    let changed = change(&root, TYPES[0], &cmd, on)?;
    if let Err(e) = change(&root, TYPES[1], &cmd, on) {
        if on && changed {
            let _ = change(&root, TYPES[0], &cmd, false);
        }
        return Err(e);
    }
    notify_explorer();
    Ok(())
}

fn notify_explorer() {
    // SAFETY: association change notifications do not take item pointers.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_registration_distinguishes_canceling_consent_from_a_failure() {
        registration_result(Some(0)).unwrap();
        let canceled = registration_result(Some(1223)).unwrap_err();
        let failed = registration_result(Some(1)).unwrap_err();
        assert!(canceled.to_string().contains(tr!("キャンセル", "Canceled")));
        assert!(failed.to_string().contains(tr!("失敗", "failed")));
    }

    #[test]
    fn the_explorer_script_runs_under_the_default_policy_of_windows_11() {
        let name = format!("hayatty-explorer-{}.ps1", std::process::id());
        let script = std::env::temp_dir().join(name);
        std::fs::write(
            &script,
            "param([switch] $Interactive)\nif ($Interactive) { exit 41 }",
        )
        .unwrap();
        let mut command = register(&script).unwrap();
        let status = command
            .env("PSExecutionPolicyPreference", "Restricted")
            .status();
        std::fs::remove_file(&script).unwrap();
        assert_eq!(status.unwrap().code(), Some(41));
    }

    #[test]
    fn folder_verbs_are_paired_and_never_take_over_another_install() -> io::Result<()> {
        let hive = RegKey::predef(HKEY_CURRENT_USER);
        let path = format!(r"Software\HayattyFolderTest-{}", std::process::id());
        let root = hive.create_subkey(&path)?.0;
        let exe = r"C:\アプリ & Tools\hayatty.exe";
        let shell = root.create_subkey(r"Directory\shell")?.0;
        shell.set_value("", &"open")?;
        folder_pair(&root, exe, true)?;
        folder_pair(&root, exe, true)?;
        folder_pair(&root, r"C:\other\hayatty.exe", false)?;
        for (path, placeholder) in FOLDERS {
            let verb = root.open_subkey(path)?;
            assert_eq!(default_verb(&verb)?.unwrap(), "Hayatty で開く");
            assert_eq!(
                default_verb(&verb.open_subkey("command")?)?.unwrap(),
                format!(r#""{exe}" --directory "{placeholder}\.""#)
            );
            assert_eq!(
                verb.get_value::<String, _>("Icon")?,
                format!(r#""{exe}",0"#)
            );
        }
        folder_pair(&root, exe, false)?;
        assert_eq!(default_verb(&shell)?.as_deref(), Some("open"));
        assert!(
            FOLDERS
                .iter()
                .all(|(key, _)| root.open_subkey(key).is_err())
        );
        let foreign = root.create_subkey(FOLDERS[1].0)?.0;
        foreign.set_value("", &"keep")?;
        assert!(folder_pair(&root, exe, true).is_err());
        assert!(root.open_subkey(FOLDERS[0].0).is_err());
        assert_eq!(default_verb(&foreign)?.as_deref(), Some("keep"));
        hive.delete_subkey_all(&path)
    }

    #[test]
    fn isolated_verbs_restore_prior_choices_and_leave_open_alone() -> io::Result<()> {
        let hive = RegKey::predef(HKEY_CURRENT_USER);
        let path = format!(r"Software\HayattyTest-{}", std::process::id());
        let root = hive.create_subkey(&path)?.0;
        let key = root.create_subkey(r"sample\shell")?.0;
        key.set_value("", &"edit")?;
        key.create_subkey(r"open\command")?
            .0
            .set_value("", &"original")?;
        let cmd = command()?;
        assert!(change(&root, "sample", &cmd, true)?);
        assert_eq!(default_verb(&key)?.as_deref(), Some(VERB));
        assert!(!change(&root, "sample", "other", false)?);
        assert!(change(&root, "sample", &cmd, false)?);
        assert_eq!(default_verb(&key)?.as_deref(), Some("edit"));
        assert_eq!(
            default_verb(&key.open_subkey(r"open\command")?)?.as_deref(),
            Some("original")
        );
        hive.delete_subkey_all(&path)
    }
}
