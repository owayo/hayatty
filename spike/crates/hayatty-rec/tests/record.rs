//! 表示を持たない記録。OS に入っている `cmd.exe` を相手に、実際に記録して確かめる。
#![cfg(windows)]

use std::path::PathBuf;
use std::time::Duration;

use hayatty_pty::{Backend, EnvPlan, pinned_bundle};
use hayatty_rec::format::{EventBody, ExitReason, Recording, ReplyKind, completeness};
use hayatty_rec::record::{RecordOptions, RecordOutput, RecordSummary, record_unattended};
use hayatty_rec::script;
use hayatty_rec::tracker::TrackerKind;

fn bundled() -> Option<Backend> {
    let dir = std::env::var_os("HAYATTY_CONPTY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/conpty-pkg/x64")
        });
    pinned_bundle(&dir).ok().map(Backend::Bundled)
}

fn backends() -> Vec<Backend> {
    let mut all = vec![Backend::Inbox];
    all.extend(bundled());
    all
}

fn record(
    backend: &Backend,
    name: &str,
    command: &str,
    script_text: Option<&str>,
    idle_ms: Option<u64>,
) -> (RecordSummary, Recording) {
    record_limited(
        backend,
        name,
        command,
        script_text,
        idle_ms,
        Duration::from_secs(30),
    )
}

fn record_limited(
    backend: &Backend,
    name: &str,
    command: &str,
    script_text: Option<&str>,
    idle_ms: Option<u64>,
    max_duration: Duration,
) -> (RecordSummary, Recording) {
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "{name}-{}-{}.hrec",
        backend.name(),
        std::process::id()
    ));
    let options = RecordOptions {
        backend: backend.clone(),
        cols: 80,
        rows: 24,
        command_line: command.to_string(),
        program: "cmd.exe".to_string(),
        program_path: None,
        cwd: None,
        env: EnvPlan::product(),
        env_name: "product".to_string(),
        script: script_text.map(|t| script::parse(t).expect("台本を読める")),
        label: name.to_string(),
        out: RecordOutput::Explicit(out.clone()),
        idle_timeout: idle_ms.map(Duration::from_millis),
        max_duration,
        clients_timeout: Duration::from_secs(3),
        tracker: TrackerKind::Alacritty,
        pipe_buffer: 0,
        read_buffer: 64 * 1024,
    };
    let summary = record_unattended(&options).expect("記録できる");
    let recording = Recording::open(&out).expect("記録を読める");
    let _ = std::fs::remove_file(&out);
    (summary, recording)
}

fn output_text(rec: &Recording) -> String {
    let mut all = Vec::new();
    for (_, bytes) in rec.outputs() {
        all.extend_from_slice(bytes);
    }
    String::from_utf8_lossy(&all).into_owned()
}

fn exit_of(rec: &Recording) -> (ExitReason, u32, u8) {
    match rec.events.last().map(|e| &e.body) {
        Some(EventBody::Exit {
            reason,
            exit_code,
            completeness,
        }) => (*reason, *exit_code, *completeness),
        other => panic!("最後の出来事が終わりでない: {other:?}"),
    }
}

#[test]
fn info_counts_missing_events_and_bytes_across_gaps() {
    use hayatty_rec::format::{Header, Writer};

    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("info-gaps-{}.hrec", std::process::id()));
    let mut writer = Writer::create(&path, &Header::default()).unwrap();
    for (from_qpc, dropped_events, dropped_bytes) in [(11, 1, 5), (12, 3, 17)] {
        writer
            .write(
                20,
                &EventBody::Gap {
                    dropped_events,
                    dropped_bytes,
                    from_qpc,
                },
            )
            .unwrap();
    }
    writer.flush().unwrap();
    drop(writer);

    let result = std::process::Command::new(env!("CARGO_BIN_EXE_hayatty-rec"))
        .arg("info")
        .arg(&path)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(result.status.success());
    let info = String::from_utf8(result.stdout).unwrap();
    assert!(
        info.contains("gap: 2 区間で 4 個の出来事が抜けた（出力 22 バイト）"),
        "{info}"
    );
}

#[test]
fn a_command_is_recorded_until_it_exits() {
    for backend in backends() {
        let name = backend.name();
        let (summary, rec) = record(&backend, "echo", "cmd /c echo hello-rec", None, None);
        assert!(!rec.truncated, "{name}");
        assert!(output_text(&rec).contains("hello-rec"), "{name}");
        assert_eq!(
            exit_of(&rec),
            (
                ExitReason::ChildExited,
                0,
                completeness::OUTPUT_DRAINED | completeness::CLIENTS_WAITED
            ),
            "{name}"
        );
        assert_eq!(summary.reason, ExitReason::ChildExited, "{name}");
        assert_eq!(summary.output_bytes, rec.output_bytes(), "{name}");
        // 見出し。
        let h = &rec.header;
        assert_eq!((h.cols(), h.rows()), (80, 24), "{name}");
        assert_eq!(h.get("backend"), Some(name));
        assert_eq!(h.get("program"), Some("cmd.exe"));
        assert_eq!(h.get("mode"), Some("unattended"));
        assert_eq!(h.get("pipe_kind"), Some("anonymous"));
        assert_eq!(h.get("env"), Some("product"));
        assert!(h.qpc_frequency() > 1000, "{name}");
        assert_eq!(h.get("host_sha256").map(str::len), Some(64), "{name}");
        assert!(
            h.get("reply_terminal")
                .unwrap()
                .starts_with("alacritty_terminal")
        );
        // 通し番号は 0 から続き、時刻は戻らない。
        for (i, pair) in rec.events.windows(2).enumerate() {
            assert_eq!(pair[1].seq, pair[0].seq + 1, "{name} {i}");
        }
        assert_eq!(rec.events[0].seq, 0);
        let outputs: Vec<i64> = rec.outputs().map(|(qpc, _)| qpc).collect();
        assert!(outputs.windows(2).all(|w| w[0] <= w[1]), "{name}");
        // 最後の画面の写し。
        let screen = std::fs::read_to_string(&summary.screen_path).unwrap();
        assert!(screen.contains("hello-rec"), "{name}");
        let _ = std::fs::remove_file(&summary.screen_path);
    }
}

#[test]
fn a_script_drives_an_interactive_shell() {
    let text = "\
wait-text \">\" 15000
type \"echo scripted-42\" 5
key Enter
wait-text \"scripted-42\" 10000
resize 100 30
wait-quiet 200 5000
send \"exit\\r\"
";
    for backend in backends() {
        let name = backend.name();
        let (summary, rec) = record(&backend, "script", "cmd", Some(text), None);
        let _ = std::fs::remove_file(&summary.screen_path);
        assert_eq!(summary.script_timeouts, 0, "{name}");
        assert!(output_text(&rec).contains("scripted-42"), "{name}");
        assert_eq!(exit_of(&rec).0, ExitReason::ChildExited, "{name}");
        assert_eq!(exit_of(&rec).1, 0, "{name}");
        // 大きさの変更と、入力の印（中身なし）と、手順の印が残っている。
        assert!(
            rec.events.iter().any(|e| e.body
                == EventBody::Resize {
                    cols: 100,
                    rows: 30
                }),
            "{name}"
        );
        let typed: u32 = rec
            .events
            .iter()
            .filter_map(|e| match &e.body {
                EventBody::Input { source: 1, bytes } => Some(*bytes),
                _ => None,
            })
            .sum();
        // 16 文字 + Enter + "exit\r"。
        assert_eq!(typed, 16 + 1 + 5, "{name}");
        let markers: Vec<&str> = rec
            .events
            .iter()
            .filter_map(|e| match &e.body {
                EventBody::Marker { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            markers.iter().any(|m| m.starts_with("begin type")),
            "{name}"
        );
        assert!(
            !markers.iter().any(|m| m.contains("timeout")),
            "{name}: {markers:?}"
        );
        // 送った文字列そのものは、印にも、入力の出来事にも入っていない。
        assert!(!markers.iter().any(|m| m.contains("scripted")), "{name}");
    }
}

#[test]
fn queries_that_reach_the_host_are_answered_and_recorded() {
    for backend in backends() {
        let name = backend.name();
        // ピクセルでの大きさの問い合わせは、どちらの版でも端末へ届く。問い合わせた後、キーが押される
        // まで子プロセスを待たせる。すぐ終わる子プロセスでは、応答を書く相手がいなくなる。
        let (summary, rec) = record(
            &backend,
            "query",
            "cmd /c \"echo \x1b[14t& pause\"",
            Some("wait-quiet 300 5000\nkey Enter\n"),
            None,
        );
        let _ = std::fs::remove_file(&summary.screen_path);
        let replies: Vec<(ReplyKind, &[u8], i64, i64)> = rec
            .events
            .iter()
            .filter_map(|e| match &e.body {
                EventBody::Reply {
                    kind,
                    bytes,
                    queued_qpc,
                    written_qpc,
                } => Some((*kind, bytes.as_slice(), *queued_qpc, *written_qpc)),
                _ => None,
            })
            .collect();
        assert!(
            replies
                .iter()
                .any(|(k, b, _, _)| *k == ReplyKind::Size && *b == b"\x1b[4;384;640t"),
            "{name}: {replies:?}"
        );
        assert!(replies.iter().all(|(_, _, q, w)| q <= w), "{name}");
        assert_eq!(summary.replies.get(&ReplyKind::Size), Some(&1), "{name}");
        if name == "bundled" {
            // 同梱版は、始まるときに自分で端末の種類を尋ねる。それにも答えている。
            assert!(
                replies
                    .iter()
                    .any(|(k, _, _, _)| *k == ReplyKind::PrimaryAttributes),
                "{replies:?}"
            );
        }
    }
}

/// 台本が送った入力のバイト数の合計。
fn input_bytes(rec: &Recording) -> u32 {
    rec.events
        .iter()
        .filter_map(|e| match &e.body {
            EventBody::Input { source: 1, bytes } => Some(*bytes),
            _ => None,
        })
        .sum()
}

fn marker_texts(rec: &Recording) -> Vec<&str> {
    rec.events
        .iter()
        .filter_map(|e| match &e.body {
            EventBody::Marker { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn guard_steps_stop_the_recording_before_anything_more_is_sent() {
    for backend in backends() {
        let name = backend.name();

        // 待っていた文字列が出ない。次の入力は送られない。
        let (summary, rec) = record(
            &backend,
            "expect",
            "cmd",
            Some("expect \"no-such-text-in-cmd\" 600\nsend \"echo must-not-run-1\\r\"\n"),
            None,
        );
        let _ = std::fs::remove_file(&summary.screen_path);
        assert_eq!(exit_of(&rec).0, ExitReason::ScriptAbort, "{name}");
        assert_eq!(summary.reason, ExitReason::ScriptAbort, "{name}");
        let reason = summary.script_abort.as_deref().expect("理由が残る");
        assert!(reason.contains("1 行目"), "{name}: {reason}");
        // 理由にも、印にも、待っていた文字列そのものは入らない。
        assert!(!reason.contains("no-such"), "{name}: {reason}");
        assert!(
            marker_texts(&rec).contains(&"abort expect-timeout"),
            "{name}"
        );
        assert!(
            !marker_texts(&rec).iter().any(|m| m.contains("no-such")),
            "{name}"
        );
        assert_eq!(input_bytes(&rec), 0, "{name}");
        assert!(!output_text(&rec).contains("must-not-run-1"), "{name}");
        // こちらの都合で終えたので、子プロセスは強制終了になる。
        assert_ne!(exit_of(&rec).2 & completeness::CHILD_KILLED, 0, "{name}");

        // 出てはいけない文字列が出た。そこから先は送られない。
        let text = "\
expect \">\" 15000
forbid \"stop-here-77\"
send \"echo stop-here-77\\r\"
wait-text \"no-such-text-in-cmd\" 5000
send \"echo must-not-run-2\\r\"
";
        let (summary, rec) = record(&backend, "forbid", "cmd", Some(text), None);
        let _ = std::fs::remove_file(&summary.screen_path);
        assert_eq!(exit_of(&rec).0, ExitReason::ScriptAbort, "{name}");
        let reason = summary.script_abort.as_deref().expect("理由が残る");
        assert!(
            reason.contains("4 行目") && reason.contains("forbid"),
            "{name}: {reason}"
        );
        assert!(!reason.contains("stop-here"), "{name}: {reason}");
        assert!(marker_texts(&rec).contains(&"abort forbid 1"), "{name}");
        // 送ったのは、3 行目の 18 バイトだけである。
        assert_eq!(input_bytes(&rec), 18, "{name}");
        assert!(!output_text(&rec).contains("must-not-run-2"), "{name}");
        // 上限を待たずに終わっている。
        assert!(summary.duration < Duration::from_secs(4), "{name}");

        // 消えるはずの文字列が残っている。
        let (summary, rec) = record(
            &backend,
            "gone",
            "cmd",
            Some("expect \">\" 15000\nexpect-gone \">\" 500\nsend \"echo must-not-run-3\\r\"\n"),
            None,
        );
        let _ = std::fs::remove_file(&summary.screen_path);
        assert_eq!(exit_of(&rec).0, ExitReason::ScriptAbort, "{name}");
        assert!(
            marker_texts(&rec).contains(&"abort expect-gone-timeout"),
            "{name}"
        );
        assert_eq!(input_bytes(&rec), 0, "{name}");
        assert!(!output_text(&rec).contains("must-not-run-3"), "{name}");

        // 想定どおりの画面なら、最後まで進む。
        let text = "\
expect \">\" 15000
expect-gone \"no-such-text-in-cmd\" 1000
forbid \"never-shown-text\"
send \"exit\\r\"
";
        let (summary, rec) = record(&backend, "pass", "cmd", Some(text), None);
        let _ = std::fs::remove_file(&summary.screen_path);
        assert_eq!(exit_of(&rec).0, ExitReason::ChildExited, "{name}");
        assert_eq!(summary.script_abort, None, "{name}");
        assert_eq!(summary.script_timeouts, 0, "{name}");
        assert_eq!(input_bytes(&rec), 5, "{name}");
        assert!(
            !marker_texts(&rec).iter().any(|m| m.starts_with("abort")),
            "{name}"
        );
    }
}

#[test]
fn the_time_limit_holds_while_output_keeps_coming() {
    // 記録の制限時間は cmd の初期化中にも進む。終了処理を含めた試験の上限は 20 秒。
    let limit = Duration::from_secs(5);
    for backend in backends() {
        let name = backend.name();
        // 止まらずに出力を続けるコマンド。出力が途切れなくても、最長の時間で終わる。
        // 待っている文字列も出ないので、台本は先へ進まず、入力は 1 つも送られない。
        let (summary, rec) = record_limited(
            &backend,
            "flood",
            "cmd /d /c \"for /L %i in (1,0,2) do @echo flood-line-%i\"",
            Some("expect \"no-such-text-in-cmd\" 60000\nsend \"must-not-be-sent\\r\"\n"),
            None,
            limit,
        );
        let _ = std::fs::remove_file(&summary.screen_path);
        assert_eq!(exit_of(&rec).0, ExitReason::MaxDuration, "{name}");
        assert!(summary.duration >= limit, "{name}");
        assert!(
            summary.duration < Duration::from_secs(20),
            "{name}: {:?}",
            summary.duration
        );
        assert!(
            summary.output_bytes > 1000,
            "{name}: {} bytes",
            summary.output_bytes
        );
        assert!(output_text(&rec).contains("flood-line-"), "{name}");
        assert_eq!(input_bytes(&rec), 0, "{name}");
        assert_ne!(exit_of(&rec).2 & completeness::CHILD_KILLED, 0, "{name}");
    }
}

#[test]
fn stops_decided_by_the_recorder_are_recorded_as_such() {
    for backend in backends() {
        let name = backend.name();
        let (summary, rec) = record(
            &backend,
            "stop",
            "cmd",
            Some("wait-text \">\" 15000\nstop\n"),
            None,
        );
        let _ = std::fs::remove_file(&summary.screen_path);
        let (reason, _, complete) = exit_of(&rec);
        assert_eq!(reason, ExitReason::ScriptStop, "{name}");
        assert_ne!(complete & completeness::CHILD_KILLED, 0, "{name}");
        assert_ne!(complete & completeness::OUTPUT_DRAINED, 0, "{name}");

        let (summary, rec) = record(&backend, "idle", "cmd", None, Some(400));
        let _ = std::fs::remove_file(&summary.screen_path);
        assert_eq!(exit_of(&rec).0, ExitReason::IdleTimeout, "{name}");
        assert!(summary.duration >= Duration::from_millis(400), "{name}");
        assert!(summary.duration < Duration::from_secs(20), "{name}");
    }
}
