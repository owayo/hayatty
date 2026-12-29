//! 疑似コンソールの基本の動作。OS 標準と同梱版の両方で確かめる。
//!
//! 同梱版は、`target/conpty-pkg/x64` に照合の済んだファイルがあるときだけ試す
//! （場所は環境変数 `HAYATTY_CONPTY_DIR` で変えられる）。無ければ、その旨を出して飛ばす。
#![cfg(windows)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use hayatty_pty::{
    Backend, ClosePath, EnvPlan, Finished, ReaderEvent, Session, SessionOptions, command_line,
    pinned_bundle,
};

const CHILD: &str = env!("CARGO_BIN_EXE_hayatty-ptychild");

mod common;
use common::backends;

fn report_path(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    dir.join(format!("{name}-{}.report", std::process::id()))
}

fn read_report(path: &PathBuf) -> HashMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

struct Run {
    report: HashMap<String, String>,
    output: Vec<u8>,
    finished: Finished,
    released: bool,
}

fn run_child(backend: &Backend, name: &str, args: &[&str], never_release: bool) -> Run {
    let path = report_path(&format!("{name}-{}", backend.name()));
    let _ = std::fs::remove_file(&path);
    let mut full = vec![CHILD.to_string(), path.to_string_lossy().into_owned()];
    full.extend(args.iter().map(|s| s.to_string()));
    let line = command_line(&full);
    let env = EnvPlan::product();
    let mut options = SessionOptions::new(backend, &line, &env);
    options.never_release = never_release;
    let session = Session::start(&options).expect("疑似コンソールと子プロセスを始められる");
    assert!(session.host().is_none());
    let released = session.released();
    let mut output = Vec::new();
    // 子が終わるまでの出力を受け取る。
    loop {
        match session.recv(Duration::from_millis(20)) {
            Some(ReaderEvent::Data { bytes, .. }) => output.extend_from_slice(&bytes),
            Some(ReaderEvent::Eof { .. } | ReaderEvent::Failed { .. }) => break,
            None => {
                if session.child().wait(0).unwrap().is_some() {
                    break;
                }
            }
        }
    }
    let finished = session.finish(Duration::from_secs(20)).expect("終えられる");
    for (_, bytes) in &finished.tail {
        output.extend_from_slice(bytes);
    }
    let report = read_report(&path);
    let _ = std::fs::remove_file(&path);
    Run {
        report,
        output,
        finished,
        released,
    }
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

#[test]
fn the_child_is_attached_to_the_pseudoconsole() {
    for backend in backends() {
        let run = run_child(&backend, "handles", &["handles"], false);
        let name = backend.name();
        assert_eq!(run.finished.exit_code, Some(0), "{name}");
        assert!(!run.finished.killed, "{name}");
        // 親（この試験）の標準入出力がパイプでも、子の 3 つはコンソールになる。
        for std in ["stdin", "stdout", "stderr"] {
            assert_eq!(
                run.report
                    .get(&format!("{std}.console"))
                    .map(String::as_str),
                Some("1"),
                "{name} {std}: {:?}",
                run.report
            );
        }
        // 環境変数の足し引きが届いている。
        assert_eq!(run.report["env.TERM"], "xterm-256color", "{name}");
        assert_eq!(run.report["env.COLORTERM"], "truecolor", "{name}");
        assert_eq!(run.report["env.TERM_PROGRAM"], "hayatty", "{name}");
        assert_eq!(run.report["env.leaked"], "", "{name}");
        assert_eq!(run.report["done"], "0", "{name}");
        // 出力のパイプは、終わりまで読めている。
        assert!(run.finished.eof_qpc.is_some(), "{name}");
        if run.released {
            assert_eq!(
                run.finished.close_path,
                ClosePath::ReleasedThenEof,
                "{name}"
            );
        }
    }
}

#[test]
fn numbered_lines_all_arrive_when_the_child_exits_at_once() {
    for backend in backends() {
        for (label, args) in [
            ("newline", vec!["lines", "3000"]),
            ("nofinal", vec!["lines", "3000", "nofinal"]),
        ] {
            let run = run_child(&backend, &format!("lines-{label}"), &args, false);
            let name = format!("{} {label}", backend.name());
            assert_eq!(run.finished.exit_code, Some(0), "{name}");
            let mut at = 0;
            for i in 1..=3000 {
                let marker = format!("L{i:06}:");
                at = find(&run.output, marker.as_bytes(), at).unwrap_or_else(|| {
                    panic!(
                        "{name}: {marker} が出力に無い（{} バイト）",
                        run.output.len()
                    )
                });
            }
        }
    }
}

#[test]
fn only_the_bundled_host_passes_image_data_to_the_terminal() {
    // 画像のデータ（APC）と、画像を置く文字。前景色が画像の番号、結合文字が行と列を表す。
    let data = "\x1b_Ga=T,U=1,q=2,i=4343848,c=2,r=1,f=24,s=1,v=1;AQID\x1b\\";
    let cells = "\x1b[38;2;66;72;40m\u{10eeee}\u{305}\u{305}\u{10eeee}\u{305}\u{30d}";
    let sent = format!("{data}{cells}");
    let hex: String = sent.bytes().map(|b| format!("{b:02x}")).collect();
    for backend in backends() {
        let name = backend.name();
        let run = run_child(&backend, "image", &["query", "200", &hex], false);
        assert_eq!(run.finished.exit_code, Some(0), "{name}");
        let output = String::from_utf8_lossy(&run.output);
        match name {
            "inbox" => assert!(!output.contains("a=T,U=1"), "{name}: {output:?}"),
            _ => assert!(output.contains(&sent), "{name}: {output:?}"),
        }
    }
}

#[test]
fn closing_while_reading_reaches_the_end_without_release() {
    for backend in backends() {
        let run = run_child(&backend, "norelease", &["lines", "500"], true);
        let name = backend.name();
        assert!(!run.released, "{name}");
        assert_eq!(run.finished.exit_code, Some(0), "{name}");
        assert_eq!(
            run.finished.close_path,
            ClosePath::ClosedWhileReading,
            "{name}"
        );
        assert!(find(&run.output, b"L000500:", 0).is_some(), "{name}");
    }
}

#[test]
fn a_grandchild_keeps_the_console_alive_after_the_child_exits() {
    for backend in backends() {
        let second = report_path(&format!("grand2-{}", backend.name()));
        let _ = std::fs::remove_file(&second);
        let second_text = second.to_string_lossy().into_owned();
        let run = run_child(
            &backend,
            "grand",
            &["grandchild", "200", "400", &second_text, "linger=150"],
            false,
        );
        let name = backend.name();
        assert_eq!(run.finished.exit_code, Some(0), "{name}");
        if run.released {
            // 子が先に終わっても、孫が書き終えるまで、出力は閉じない。
            assert_eq!(
                run.finished.close_path,
                ClosePath::ReleasedThenEof,
                "{name}"
            );
            assert!(
                find(&run.output, b"L000200:", 0).is_some(),
                "{name}: 孫の出力が届いていない（{} バイト）",
                run.output.len()
            );
            assert_eq!(
                read_report(&second).get("done").map(String::as_str),
                Some("0"),
                "{name}"
            );
        }
        let _ = std::fs::remove_file(&second);
    }
}

#[test]
fn resizing_is_accepted_while_the_child_runs() {
    for backend in backends() {
        let path = report_path(&format!("hold-{}", backend.name()));
        let line = command_line(&[CHILD, &path.to_string_lossy(), "hold", "600"]);
        let env = EnvPlan::product();
        let options = SessionOptions::new(&backend, &line, &env);
        let session = Session::start(&options).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        session.resize(100, 30).expect("大きさを変えられる");
        session.resize(132, 50).expect("大きさを変えられる");
        let finished = session.finish(Duration::from_secs(20)).unwrap();
        assert_eq!(finished.exit_code, Some(0), "{}", backend.name());
        assert!(!finished.killed);
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn a_child_that_does_not_exit_is_killed_and_the_session_still_ends() {
    for backend in backends() {
        let path = report_path(&format!("stuck-{}", backend.name()));
        let line = command_line(&[CHILD, &path.to_string_lossy(), "hold", "60000"]);
        let env = EnvPlan::product();
        let options = SessionOptions::new(&backend, &line, &env);
        let session = Session::start(&options).unwrap();
        let finished = session.finish(Duration::from_millis(300)).unwrap();
        assert!(finished.killed, "{}", backend.name());
        assert!(finished.eof_qpc.is_some(), "{}", backend.name());
        let _ = std::fs::remove_file(&path);
    }
}

/// 16 進の文字列を、バイト列に戻す。
fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .filter_map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

#[test]
fn a_host_that_answers_what_reaches_it_gives_the_child_exactly_one_reply() {
    // OSC 52 の通知の有無で、起動時に ConPTY が消費する応答の数は変わらない。
    check_da1_reply(b"\x1b[?62;22c");
    check_da1_reply(b"\x1b[?62;22;52c");
}

fn check_da1_reply(host_reply: &[u8]) {
    // 端末の種類の問い合わせ（DA1）を、子が 1 回送る。端末の側は、届いた問い合わせにだけ答える。
    // OS 標準では、疑似コンソールが自分で答え、端末の側には届かない。同梱版では、端末の側へ届く
    // （同梱版は、始まるときに自分でも 1 回尋ねてくる）。どちらでも、子が受け取る応答は 1 つである。
    for backend in backends() {
        let name = backend.name();
        let path = report_path(&format!("answer-{name}"));
        let _ = std::fs::remove_file(&path);
        let line = command_line(&[
            CHILD.to_string(),
            path.to_string_lossy().into_owned(),
            "query".to_string(),
            "1500".to_string(),
            "1b5b63".to_string(),
        ]);
        let env = EnvPlan::product();
        let options = SessionOptions::new(&backend, &line, &env);
        let session = Session::start(&options).expect("始められる");
        let mut output = Vec::new();
        let mut answered = 0usize;
        let mut scanned = 0usize;
        loop {
            match session.recv(Duration::from_millis(20)) {
                Some(ReaderEvent::Data { bytes, .. }) => {
                    output.extend_from_slice(&bytes);
                    // 届いた問い合わせ 1 つにつき、1 回だけ答える。
                    while let Some(at) = find(&output, b"\x1b[c", scanned) {
                        scanned = at + 3;
                        session.write(host_reply).expect("応答を書ける");
                        answered += 1;
                    }
                }
                Some(ReaderEvent::Eof { .. } | ReaderEvent::Failed { .. }) => break,
                None => {
                    if session.child().wait(0).unwrap().is_some() {
                        break;
                    }
                }
            }
        }
        let finished = session.finish(Duration::from_secs(20)).expect("終えられる");
        assert_eq!(finished.exit_code, Some(0), "{name}");
        let report = read_report(&path);
        let _ = std::fs::remove_file(&path);
        let reply = unhex(report.get("q0.reply").map_or("", String::as_str));
        // 応答は 1 つだけ。ESC は 1 回しか現れない。
        assert_eq!(
            reply.iter().filter(|&&b| b == 0x1B).count(),
            1,
            "{name}: {:?}",
            String::from_utf8_lossy(&reply)
        );
        assert!(reply.starts_with(b"\x1b[?"), "{name}");
        assert_eq!(reply.last(), Some(&b'c'), "{name}");
        match name {
            // 疑似コンソールが自分で答えた。端末の側の応答ではない。
            "inbox" => {
                assert_eq!(answered, 0, "{name}");
                assert_ne!(reply, host_reply, "{name}");
            }
            // 始まるときの問い合わせと、子の問い合わせの 2 つが届く。子に届くのは、端末の側の応答。
            _ => {
                assert_eq!(answered, 2, "{name}");
                assert_eq!(reply, host_reply, "{name}");
            }
        }
    }
}

#[test]
fn finishing_keeps_its_deadline_while_the_child_keeps_writing() {
    // 子は、出力を止めないし、自分では終わらない。終える手順は、出力を受け取り続けながら、
    // 決めた時間で子を終わらせて、戻ってくる。
    for backend in backends() {
        let name = backend.name();
        let path = report_path(&format!("flood-{name}"));
        let line = command_line(&[CHILD, &path.to_string_lossy(), "flood", "120000"]);
        let env = EnvPlan::product();
        let options = SessionOptions::new(&backend, &line, &env);
        let session = Session::start(&options).expect("始められる");
        // 出力が流れ始めるのを待つ。受け取らないので、待ち行列にたまる。
        std::thread::sleep(Duration::from_millis(300));
        let start = std::time::Instant::now();
        let finished = session
            .finish(Duration::from_millis(500))
            .expect("終えられる");
        let _ = std::fs::remove_file(&path);
        assert!(finished.killed, "{name}");
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{name}: {:?}",
            start.elapsed()
        );
        // 出力は、終わりまで読めている。終える手順の間に読めたぶんは、上限の内に収まっている。
        assert!(finished.eof_qpc.is_some(), "{name}");
        assert_eq!(finished.read_error, None, "{name}");
        let bytes: usize = finished.tail.iter().map(|(_, b)| b.len()).sum();
        assert!(bytes > 0, "{name}");
        assert!(bytes <= hayatty_pty::TAIL_MAX_BYTES, "{name}");
        assert_eq!(finished.tail_dropped_bytes, 0, "{name}");
        assert_eq!(finished.tail_dropped_chunks, 0, "{name}");
    }
}

#[test]
fn a_session_dropped_while_the_queue_is_full_still_closes() {
    // 待ち行列を 1 個にして、出力を受け取らない。読むスレッドは、待ち行列がいっぱいで止まる。
    // その状態で捨てても、閉じる処理が戻ってくる。
    for backend in backends() {
        let name = backend.name();
        let path = report_path(&format!("drop-{name}"));
        let line = command_line(&[CHILD, &path.to_string_lossy(), "flood", "120000"]);
        let env = EnvPlan::product();
        let mut options = SessionOptions::new(&backend, &line, &env);
        options.queue_chunks = 1;
        let session = Session::start(&options).expect("始められる");
        let pid = session.child().pid();
        std::thread::sleep(Duration::from_millis(500));
        assert!(session.child().wait(0).unwrap().is_none(), "{name}");
        let start = std::time::Instant::now();
        drop(session);
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{name}: {:?}",
            start.elapsed()
        );
        // 子は、終わらされている。
        let child = hayatty_pty::open_process_for_query(pid);
        if let Ok(handle) = child {
            assert!(
                hayatty_pty::wait_process(&handle, 10_000)
                    .unwrap()
                    .is_some(),
                "{name}: 子が残っている"
            );
        }
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn a_child_that_cannot_be_started_leaves_nothing_behind() {
    // 起動の指定が正しくない。疑似コンソールと読むスレッドは、もう作ってある。受け取る側を
    // 手放してから閉じて、誤りを返す。
    for backend in backends() {
        let name = backend.name();
        let env = EnvPlan::product();
        // コマンドラインの途中の NUL。そこで切れて、別のコマンドになってしまう。
        let line = format!("{CHILD}\0 NUL hold 60000");
        let mut options = SessionOptions::new(&backend, &line, &env);
        options.queue_chunks = 1;
        let start = std::time::Instant::now();
        let err = Session::start(&options).err().expect("起動を断る");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::InvalidInput,
            "{name}: {err}"
        );

        // 環境変数の名前の `=` と、値の NUL。
        for (key, value) in [("A=B", "x"), ("NAME", "a\0b"), ("NA\0ME", "x"), ("", "x")] {
            let mut env = EnvPlan::product();
            env.set.push((key.to_string(), value.to_string()));
            let line = command_line(&[CHILD, "NUL", "hold", "60000"]);
            let mut options = SessionOptions::new(&backend, &line, &env);
            options.queue_chunks = 1;
            let err = Session::start(&options).err().expect("起動を断る");
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::InvalidInput,
                "{name} {key:?}: {err}"
            );
        }

        // 無いプログラム。OS が起動を断る。
        let line = command_line(&["C:\\no-such-directory\\no-such-program.exe"]);
        let mut options = SessionOptions::new(&backend, &line, &env);
        options.queue_chunks = 1;
        assert!(Session::start(&options).is_err(), "{name}");
        // どの場合も、後始末で止まらない。
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{name}: {:?}",
            start.elapsed()
        );
    }
}

#[test]
fn the_same_variable_set_twice_reaches_the_child_once_with_the_later_value() {
    for backend in backends() {
        let mut env = EnvPlan::product();
        // 製品の指定（TERM=xterm-256color）の後ろに、大文字と小文字の違う同じ名前を足す。
        env.set.push(("Term".to_string(), "later".to_string()));
        let path = report_path(&format!("dup-{}", backend.name()));
        let line = command_line(&[CHILD, &path.to_string_lossy(), "handles"]);
        let options = SessionOptions::new(&backend, &line, &env);
        let session = Session::start(&options).expect("始められる");
        let finished = session.finish(Duration::from_secs(20)).expect("終えられる");
        assert_eq!(finished.exit_code, Some(0), "{}", backend.name());
        let report = read_report(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(report["env.TERM"], "later", "{}", backend.name());
    }
}

#[test]
fn verified_files_cannot_change_until_the_last_copy_is_dropped() {
    let Some(files) = backends().into_iter().find_map(|b| match b {
        Backend::Bundled(files) => Some(files),
        Backend::Inbox => None,
    }) else {
        return;
    };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("ConPTY 照合 {}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let paths = [dir.join("conpty.dll"), dir.join("OpenConsole.exe")];
    std::fs::copy(files.dll(), &paths[0]).unwrap();
    std::fs::copy(files.host_exe(), &paths[1]).unwrap();

    let first = pinned_bundle(&dir).expect("写しを照合できる");
    let backend = Backend::Bundled(first.clone());
    drop(first);
    for path in &paths {
        let write = std::fs::File::options().write(true).open(path);
        assert!(write.is_err(), "{path:?} を書き換えられる");
        assert!(std::fs::rename(path, path.with_extension("old")).is_err());
        assert!(std::fs::remove_file(path).is_err());
    }
    // 開いたままでも、ほかのプロセスでの照合と、読み込みと起動はできる。
    assert!(pinned_bundle(&dir).is_ok());
    let run = run_child(&backend, "locked", &["lines", "10"], false);
    assert_eq!(run.finished.exit_code, Some(0));
    assert!(find(&run.output, b"L000010:", 0).is_some());

    drop(backend);
    // 実体のプロセスが消えるまでのわずかな間は、まだ書き換えられないことがある。
    let start = std::time::Instant::now();
    for path in &paths {
        while let Err(e) = std::fs::write(path, b"changed") {
            assert!(start.elapsed() < Duration::from_secs(10), "{path:?}: {e}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(pinned_bundle(&dir).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn closing_the_input_pipe_ends_the_session() {
    // 端末の側が入力のパイプを閉じると、疑似コンソールはその場で終わり、動いているクライアントは
    // 終了させられる。だから、出力を読み切るまで、入力のパイプは閉じてはいけない。
    for backend in backends() {
        let name = backend.name();
        let path = report_path(&format!("close-input-{name}"));
        let _ = std::fs::remove_file(&path);
        let line = command_line(&[
            CHILD.to_string(),
            path.to_string_lossy().into_owned(),
            "hold".to_string(),
            "20000".to_string(),
        ]);
        let env = EnvPlan::product();
        let options = SessionOptions::new(&backend, &line, &env);
        let mut session = Session::start(&options).expect("始められる");
        assert!(session.host().is_none());
        // 参照を手放す関数が無い版の OS 標準には、入力と出力の両方が閉じるまで終わらないものがある
        // （Windows Server 2022 の世代のソースで確かめた）。
        if !session.released() {
            continue;
        }
        // 子が標準入出力を調べ、コンソールへの接続を報告するまで待つ。
        let startup = std::time::Instant::now();
        loop {
            let report = read_report(&path);
            if report.contains_key("console.processes") {
                assert_eq!(report["stdin.console"], "1", "{name}");
                assert_eq!(report["stdout.console"], "1", "{name}");
                break;
            }
            assert!(
                startup.elapsed() < Duration::from_secs(15),
                "{name}: 子の接続待ち"
            );
            assert_eq!(
                session.child().wait(20).unwrap(),
                None,
                "{name}: 子が先に終了"
            );
        }
        assert!(session.child().wait(0).unwrap().is_none(), "{name}");
        let start = std::time::Instant::now();
        assert!(session.close_input());
        let finished = session.finish(Duration::from_secs(10)).expect("終えられる");
        let _ = std::fs::remove_file(&path);
        // 子が自分で 20 秒待ち終えるより前に、強制終了せずに出力まで閉じた。
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "{name}: {:?}",
            start.elapsed()
        );
        assert!(!finished.killed, "{name}");
        assert!(finished.eof_qpc.is_some(), "{name}");
        assert_eq!(finished.read_error, None, "{name}");
        assert!(
            matches!(finished.exit_code, Some(code) if code != 0),
            "{name}"
        );
    }
}
