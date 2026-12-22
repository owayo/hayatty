//! ConPTY の振る舞いを調べる道具。
//!
//! OS 標準と同梱版のそれぞれで、決まった子プロセス（`hayatty-ptychild`）を動かし、端末の側に
//! 何が届くかと、子プロセスの側に何が見えるかを、Markdown の表にして出す。2 つは速さの違う
//! 同じ物ではなく、別々の接続先である。その違いを、この機械で確かめるための道具である。
//!
//! 使い方: `hayatty-ptyprobe [--conpty-dir DIR] [--only inbox|bundled] [--skip NAME]...`
//!
//! `--conpty-dir` は、同梱版（`conpty.dll` と `OpenConsole.exe`）のあるディレクトリ。指定が無ければ
//! `target/conpty-pkg/x64` を見る。無ければ、OS 標準だけを調べる。

#[cfg(not(windows))]
fn main() {
    eprintln!("hayatty-ptyprobe は Windows でだけ動く");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    std::process::exit(win::run());
}

#[cfg(windows)]
mod win {
    use std::collections::HashMap;
    use std::fmt::Write as _;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use hayatty_pty::{
        Backend, ClosePath, EnvPlan, Finished, ReaderEvent, Session, SessionOptions, command_line,
        os_version_string, pinned_bundle, qpc_frequency,
    };

    /// 端末の側が、届いた問い合わせにどう振る舞うか。
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Host {
        /// 何も答えない。
        Silent,
        /// 届いた問い合わせに、見分けの付く値で答える。
        Answering,
    }

    /// 端末の側が答える問い合わせと、その応答。応答は、疑似コンソールが自分で作る応答と
    /// 見分けが付く値にしてある。
    const HOST_ANSWERS: [(&[u8], &[u8]); 9] = [
        (b"\x1b[>0q", b"\x1bP>|probe-host\x1b\\"),
        (b"\x1b[c", b"\x1b[?62;22c"),
        (b"\x1b[>c", b"\x1b[>1;777;0c"),
        (b"\x1b[6n", b"\x1b[7;9R"),
        (b"\x1b[?u", b"\x1b[?0u"),
        (b"\x1b]10;?", b"\x1b]10;rgb:1111/2222/3333\x1b\\"),
        (b"\x1b]11;?", b"\x1b]11;rgb:4444/5555/6666\x1b\\"),
        (b"\x1b[14t", b"\x1b[4;777;999t"),
        (b"\x1b[?996n", b"\x1b[?997;1n"),
    ];

    struct Outcome {
        report: HashMap<String, String>,
        /// 端末の側に届いた出力。読み取りが戻った時点の、高精度カウンタの値つき。
        chunks: Vec<(i64, Vec<u8>)>,
        finished: Finished,
        released: bool,
        /// 端末の側が書いた応答の数。
        answers: usize,
    }

    impl Outcome {
        fn output(&self) -> Vec<u8> {
            self.chunks.iter().flat_map(|(_, b)| b.clone()).collect()
        }

        fn get(&self, key: &str) -> &str {
            self.report.get(key).map_or("-", String::as_str)
        }
    }

    struct Probe {
        child_exe: String,
        tmp: PathBuf,
        serial: u32,
    }

    impl Probe {
        fn report_path(&mut self) -> PathBuf {
            self.serial += 1;
            self.tmp.join(format!(
                "ptyprobe-{}-{}.report",
                std::process::id(),
                self.serial
            ))
        }

        fn run(
            &mut self,
            backend: &Backend,
            flags: u32,
            args: &[&str],
            host: Host,
            never_release: bool,
        ) -> Outcome {
            let path = self.report_path();
            let mut full = vec![self.child_exe.clone(), path.to_string_lossy().into_owned()];
            full.extend(args.iter().map(|s| s.to_string()));
            let line = command_line(&full);
            let env = EnvPlan::product();
            let mut options = SessionOptions::new(backend, &line, &env);
            options.track_host = true;
            options.flags = flags;
            options.never_release = never_release;
            let session = Session::start(&options).expect("疑似コンソールを始められる");
            let released = session.released();
            let mut chunks: Vec<(i64, Vec<u8>)> = Vec::new();
            let mut answers = 0usize;
            // 応答の対象を探すための、直近の出力。
            let mut recent: Vec<u8> = Vec::new();
            loop {
                match session.recv(Duration::from_millis(10)) {
                    Some(ReaderEvent::Data { qpc, bytes }) => {
                        if host == Host::Answering {
                            recent.extend_from_slice(&bytes);
                            // 届いた順に答える。いちばん手前にある問い合わせから、1 つずつ処理する。
                            while let Some((at, answer)) = HOST_ANSWERS
                                .iter()
                                .filter_map(|(query, answer)| {
                                    find(&recent, query).map(|at| (at, *answer))
                                })
                                .min_by_key(|(at, _)| *at)
                            {
                                let _ = session.write(answer);
                                answers += 1;
                                // 同じ問い合わせに 2 回答えないように、見つけた所を潰す。
                                recent[at] = b'#';
                            }
                            if recent.len() > 4096 {
                                recent.drain(..recent.len() - 256);
                            }
                        }
                        chunks.push((qpc, bytes));
                    }
                    Some(ReaderEvent::Eof { .. } | ReaderEvent::Failed { .. }) => break,
                    None => {
                        if session.child().wait(0).ok().flatten().is_some() {
                            break;
                        }
                    }
                }
            }
            let finished = session
                .finish_with(Duration::from_secs(30), Duration::from_secs(5))
                .expect("終えられる");
            chunks.extend(finished.tail.iter().cloned());
            let report = std::fs::read_to_string(&path)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let _ = std::fs::remove_file(&path);
            Outcome {
                report,
                chunks,
                finished,
                released,
                answers,
            }
        }
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    fn hex(bytes: &[u8]) -> String {
        let mut s = String::new();
        for b in bytes {
            let _ = write!(s, "{b:02x}");
        }
        s
    }

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len() / 2)
            .filter_map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok())
            .collect()
    }

    /// バイト列を、表に書ける文字列にする。ESC は `ESC`、ほかの制御文字は `\xNN` にする。
    fn show(bytes: &[u8]) -> String {
        if bytes.is_empty() {
            return "（無し）".to_string();
        }
        let mut s = String::new();
        for chunk in bytes.utf8_chunks() {
            for c in chunk.valid().chars() {
                match c {
                    '\x1b' => s.push_str("ESC"),
                    '\r' => s.push_str("\\r"),
                    '\n' => s.push_str("\\n"),
                    '\x07' => s.push_str("BEL"),
                    '|' => s.push_str("\\|"),
                    '`' => s.push('\''),
                    c if (c as u32) < 0x20 || c as u32 == 0x7F => {
                        let _ = write!(s, "\\x{:02x}", c as u32);
                    }
                    c => s.push(c),
                }
            }
            for b in chunk.invalid() {
                let _ = write!(s, "\\x{b:02x}");
            }
        }
        format!("`{s}`")
    }

    /// 長いバイト列は、先頭だけを見せる。
    fn show_head(bytes: &[u8], limit: usize) -> String {
        if bytes.len() <= limit {
            show(bytes)
        } else {
            // 文字の途中で切らない。
            let mut end = limit;
            while end > 0 && bytes[end] & 0xC0 == 0x80 {
                end -= 1;
            }
            format!("{} …（全 {} バイト）", show(&bytes[..end]), bytes.len())
        }
    }

    /// 2 つの時刻（100 ナノ秒の数）の差を、ミリ秒で書く。
    fn between(from: Option<u64>, to: Option<u64>) -> String {
        match (from, to) {
            (Some(a), Some(b)) => format!("{:.1}", (b as f64 - a as f64) / 1e4),
            _ => "-".to_string(),
        }
    }

    /// 調べる問い合わせ。名前と、送るバイト列。
    fn queries() -> Vec<(&'static str, Vec<u8>)> {
        let q = |name: &'static str, bytes: &[u8]| (name, bytes.to_vec());
        vec![
            q("DA1 `CSI c`", b"\x1b[c"),
            q("DA2 `CSI > c`", b"\x1b[>c"),
            q("DA3 `CSI = c`", b"\x1b[=c"),
            q("DSR 5 `CSI 5 n`", b"\x1b[5n"),
            q("CPR `CSI 6 n`", b"\x1b[6n"),
            q("DECXCPR `CSI ? 6 n`", b"\x1b[?6n"),
            q("XTVERSION `CSI > 0 q`", b"\x1b[>0q"),
            q("Kitty keyboard `CSI ? u`", b"\x1b[?u"),
            q("DECRQM `?7`", b"\x1b[?7$p"),
            q("DECRQM `?25`", b"\x1b[?25$p"),
            q("DECRQM `?1004`", b"\x1b[?1004$p"),
            q("DECRQM `?1049`", b"\x1b[?1049$p"),
            q("DECRQM `?2004`", b"\x1b[?2004$p"),
            q("DECRQM `?2026`", b"\x1b[?2026$p"),
            q("DECRQM `?2027`", b"\x1b[?2027$p"),
            q("DECRQM `?9001`", b"\x1b[?9001$p"),
            q("DECRQM ANSI `4`", b"\x1b[4$p"),
            q("DECRQM ANSI `20`", b"\x1b[20$p"),
            q("`CSI 14 t`", b"\x1b[14t"),
            q("`CSI 16 t`", b"\x1b[16t"),
            q("`CSI 18 t`", b"\x1b[18t"),
            q("OSC 10 の問い合わせ", b"\x1b]10;?\x1b\\"),
            q("OSC 11 の問い合わせ", b"\x1b]11;?\x1b\\"),
            q("OSC 12 の問い合わせ", b"\x1b]12;?\x1b\\"),
            q("OSC 4 の問い合わせ（1 番）", b"\x1b]4;1;?\x1b\\"),
            q("配色の問い合わせ `CSI ? 996 n`", b"\x1b[?996n"),
            q("DECRQSS（SGR）", b"\x1bP$qm\x1b\\"),
            q("XTGETTCAP（TN）", b"\x1bP+q544e\x1b\\"),
        ]
    }

    pub fn run() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut dir: Option<PathBuf> = None;
        let mut only: Option<String> = None;
        let mut skip: Vec<String> = Vec::new();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--conpty-dir" => dir = it.next().map(PathBuf::from),
                "--only" => only = it.next().cloned(),
                "--skip" => skip.extend(it.next().cloned()),
                _ => {
                    eprintln!("知らない引数: {a}");
                    return 2;
                }
            }
        }
        let Ok(me) = std::env::current_exe() else {
            return 3;
        };
        let child_exe = me.with_file_name("hayatty-ptychild.exe");
        if !child_exe.exists() {
            eprintln!(
                "{} が無い。先に `cargo build -p hayatty-pty` を実行する",
                child_exe.display()
            );
            return 3;
        }
        let mut probe = Probe {
            child_exe: child_exe.to_string_lossy().into_owned(),
            tmp: std::env::temp_dir(),
            serial: 0,
        };

        let mut backends: Vec<Backend> = Vec::new();
        if only.as_deref() != Some("bundled") {
            backends.push(Backend::Inbox);
        }
        if only.as_deref() != Some("inbox") {
            let dir = dir.unwrap_or_else(|| PathBuf::from("target/conpty-pkg/x64"));
            match pinned_bundle(&dir) {
                Ok(files) => backends.push(Backend::Bundled(files)),
                Err(e) => eprintln!("同梱版は調べない: {e}"),
            }
        }

        println!("# ConPTY の振る舞いの調査\n");
        println!("| 項目 | 内容 |\n|---|---|");
        println!("| OS | {} |", os_version_string());
        for b in &backends {
            println!(
                "| {} | `{}`（版 {}） |",
                b.name(),
                b.host_exe()
                    .file_name()
                    .map_or(String::new(), |n| n.to_string_lossy().into_owned()),
                b.host_version().unwrap_or_else(|| "不明".to_string())
            );
        }
        println!("| 画面 | 120 列 × 40 行。`CreatePseudoConsole` の指定は、断らない限り 0 |");
        println!(
            "| 子プロセスの環境 | 製品と同じ条件（`TERM=xterm-256color` など。ほかの端末の変数は取り除く） |\n"
        );

        let want = |name: &str| !skip.iter().any(|s| s == name);
        for backend in &backends {
            let started = Instant::now();
            println!("## {}\n", backend.name());
            if want("basics") {
                basics(&mut probe, backend);
            }
            if want("queries") {
                query_table(&mut probe, backend);
            }
            if want("order") {
                reply_order(&mut probe, backend);
            }
            if want("sync") {
                sync_output(&mut probe, backend);
            }
            if want("codepage") {
                code_pages(&mut probe, backend);
            }
            if want("width") {
                widths(&mut probe, backend);
            }
            if want("exit") {
                exits(&mut probe, backend);
            }
            eprintln!(
                "[{}] {:.1} 秒",
                backend.name(),
                started.elapsed().as_secs_f64()
            );
        }
        0
    }

    /// 始まりと終わりに届くもの、子プロセスから見た標準入出力。
    fn basics(probe: &mut Probe, backend: &Backend) {
        let run = probe.run(backend, 0, &["hold", "400"], Host::Silent, false);
        let out = run.output();
        println!("### 始まりと終わり\n");
        println!("子プロセスは何も書かずに 400 ms 待って終わる。端末の側は何も答えない。\n");
        println!("| 項目 | 値 |\n|---|---|");
        let (pid, exe) = {
            // 実体のプロセスは、終えた後では取れないので、別に 1 回作って見る。
            let line = command_line(&[probe.child_exe.as_str(), "NUL", "hold", "50"]);
            let env = EnvPlan::product();
            let mut options = SessionOptions::new(backend, &line, &env);
            options.track_host = true;
            let s = Session::start(&options).expect("始められる");
            let info = s.host().map(|h| (h.pid, h.exe.clone()));
            let dup = s.console().is_some_and(|c| c.has_duplicate_host_handle());
            let can = s.console().is_some_and(|c| c.can_release());
            let _ = s.finish(Duration::from_secs(10));
            println!(
                "| 参照を手放す関数 | {} |",
                if can { "ある" } else { "無い" }
            );
            println!(
                "| 実体のプロセスのハンドルを複製する関数（`ConptyDuplicateHostProcessHandle`） | {} |",
                if dup { "ある" } else { "無い" }
            );
            info.unwrap_or((0, "見つからない".to_string()))
        };
        println!(
            "| 実体のプロセス | `{exe}`。この道具の子プロセスとして見つかった（pid {pid} は実行のたびに変わる） |"
        );
        // 子が何も書かないので、届いたものは全部、疑似コンソールが自分で出したものである。
        println!("| 端末に届いたバイト列の全部 | {} |", show_head(&out, 400));
        for name in ["stdin", "stdout", "stderr"] {
            println!(
                "| 子の {name} | コンソール={}、モード={}、種類={} |",
                run.get(&format!("{name}.console")),
                run.get(&format!("{name}.mode")),
                run.get(&format!("{name}.type"))
            );
        }
        println!(
            "| 子のコードページ（入力／出力） | {}／{} |",
            run.get("cp.in"),
            run.get("cp.out")
        );
        println!(
            "| 終わり方 | {:?}、終了コード {:?} |\n",
            run.finished.close_path, run.finished.exit_code
        );
    }

    /// 問い合わせごとに、端末へ届くか、疑似コンソールが自分で答えるか。
    fn query_table(probe: &mut Probe, backend: &Backend) {
        let list = queries();
        println!("### 問い合わせの行き先\n");
        println!(
            "子プロセスが問い合わせを 1 つずつ送り、400 ms まで応答を待つ。「端末へ届いたもの」は、その間に端末の側が読んだバイト列である。端末が答えない場合と、見分けの付く値で答える場合の 2 通りを調べた。\n"
        );
        println!(
            "| 問い合わせ | 送ったもの | 端末へ届いたもの | 端末が答えないとき、子に届いた応答 | 応答までの時間（ms） | 端末が答えるとき、子に届いた応答 |"
        );
        println!("|---|---|---|---|---:|---|");
        let mut args: Vec<String> = vec!["query".to_string(), "400".to_string()];
        args.extend(list.iter().map(|(_, b)| hex(b)));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let silent = probe.run(backend, 0, &refs, Host::Silent, false);
        let answering = probe.run(backend, 0, &refs, Host::Answering, false);
        for (i, (name, bytes)) in list.iter().enumerate() {
            let sent: i64 = silent
                .get(&format!("q{i}.sent_qpc"))
                .parse()
                .unwrap_or(i64::MAX);
            // 次の問い合わせを送るまで。最後の問い合わせは、待ち時間（400 ms）で区切る。
            let next: i64 = silent
                .get(&format!("q{}.sent_qpc", i + 1))
                .parse()
                .unwrap_or(sent.saturating_add(qpc_frequency() * 2 / 5));
            let seen: Vec<u8> = silent
                .chunks
                .iter()
                .filter(|(qpc, _)| *qpc >= sent && *qpc < next)
                .flat_map(|(_, b)| b.clone())
                .collect();
            println!(
                "| {name} | {} | {} | {} | {} | {} |",
                show(bytes),
                show_head(&seen, 120),
                show(&unhex(silent.get(&format!("q{i}.reply")))),
                silent.get(&format!("q{i}.first_ms")),
                show(&unhex(answering.get(&format!("q{i}.reply")))),
            );
        }
        println!(
            "\n端末が答える場合に、端末の側が書いた応答は {} 個だった。\n",
            answering.answers
        );
    }

    /// 2 つの問い合わせを続けて送ったときの、応答の順。
    fn reply_order(probe: &mut Probe, backend: &Backend) {
        println!("### 応答の順\n");
        println!(
            "子プロセスが、XTVERSION と DA1 を 1 回の書き込みで続けて送る。端末は、届いた問い合わせに、見分けの付く値で答える。\n"
        );
        println!("| 送った順 | 子に届いた順（届いた時刻 ms） | 端末へ届いたもの |\n|---|---|---|");
        for (label, bytes) in [
            ("XTVERSION、DA1", b"\x1b[>0q\x1b[c".to_vec()),
            ("DA1、XTVERSION", b"\x1b[c\x1b[>0q".to_vec()),
            ("XTVERSION、CPR、DA1", b"\x1b[>0q\x1b[6n\x1b[c".to_vec()),
        ] {
            let h = hex(&bytes);
            let run = probe.run(backend, 0, &["order", "700", &h], Host::Answering, false);
            let n: usize = run.get("chunks").parse().unwrap_or(0);
            let mut arrivals = String::new();
            for j in 0..n {
                let _ = write!(
                    arrivals,
                    "{}（{}） ",
                    show(&unhex(run.get(&format!("chunk{j}.hex")))),
                    run.get(&format!("chunk{j}.ms"))
                );
            }
            let sent: i64 = run.get("order.sent_qpc").parse().unwrap_or(0);
            let seen: Vec<u8> = run
                .chunks
                .iter()
                .filter(|(qpc, _)| *qpc >= sent)
                .flat_map(|(_, b)| b.clone())
                .collect();
            println!(
                "| {label} | {} | {} |",
                if arrivals.is_empty() {
                    "（無し）".to_string()
                } else {
                    arrivals
                },
                show_head(&seen, 160)
            );
        }
        println!();
    }

    /// 同期出力の印を含む 1 回の書き込みが、どう届くか。
    fn sync_output(probe: &mut Probe, backend: &Backend) {
        println!("### 同期出力の印と、文字の順\n");
        println!(
            "子プロセスが `X ESC[31m Y ESC[0m Z ESC[?2026h ! ESC[?2026l \\r\\n` を、1 回の書き込みで出す。\n"
        );
        println!("| 書き方 | 端末へ届いたもの（始まりと終わりに届くものを含む） |\n|---|---|");
        for (label, mode) in [("`WriteConsoleW`", "w"), ("`WriteFile`", "a")] {
            let run = probe.run(backend, 0, &["sync", mode], Host::Silent, false);
            println!("| {label} | {} |", show_head(&run.output(), 400));
        }
        println!();
    }

    /// コードページと、日本語の届き方。
    fn code_pages(probe: &mut Probe, backend: &Backend) {
        println!("### コードページ\n");
        println!(
            "子プロセスが、同じ日本語（`あいう漢字ｶﾅ`）を 3 回書く。1 回目は始まったままのコードページで `WriteFile`、2 回目は入力と出力を 65001 に変えてから `WriteFile`、3 回目は `WriteConsoleW` である。\n"
        );
        let run = probe.run(backend, 0, &["codepage"], Host::Silent, false);
        let out = run.output();
        let between = |tag: &[u8]| -> Vec<u8> {
            let Some(at) = find(&out, tag) else {
                return Vec::new();
            };
            let rest = &out[at + tag.len()..];
            let end = find(rest, b":END").unwrap_or(rest.len().min(80));
            rest[..end].to_vec()
        };
        let expected = "あいう漢字ｶﾅ".as_bytes();
        println!("| 項目 | 値 |\n|---|---|");
        println!(
            "| 始まったときのコードページ（入力／出力） | {}／{} |",
            run.get("cp.in"),
            run.get("cp.out")
        );
        println!(
            "| 65001 への変更（入力／出力） | {}／{} |",
            run.get("cp.set.in"),
            run.get("cp.set.out")
        );
        println!(
            "| 変えた後のコードページ（入力／出力） | {}／{} |",
            run.get("cp.after.in"),
            run.get("cp.after.out")
        );
        for (label, tag) in [
            ("1 回目（変える前、`WriteFile`）", &b"CP1:"[..]),
            ("2 回目（65001、`WriteFile`）", &b"CP2:"[..]),
            ("3 回目（`WriteConsoleW`）", &b"CP3:"[..]),
        ] {
            let got = between(tag);
            println!(
                "| {label} | {}。{} |",
                show(&got),
                if got == expected {
                    "書いたとおりに届いた"
                } else {
                    "書いたものと違う"
                }
            );
        }
        println!();
    }

    /// 幅の指定と、疑似コンソールが数える文字の幅。
    fn widths(probe: &mut Probe, backend: &Backend) {
        println!("### 文字の幅と、幅の指定\n");
        println!(
            "子プロセスが文字を 1 つ書いて、カーソルが何桁進んだかをコンソールに尋ねる。`CreatePseudoConsole` の指定を変えて、値が変わるかを見る。\n"
        );
        let flag_sets: [(&str, u32); 5] = [
            ("0", 0),
            ("0x20（曖昧幅を広く）", 0x20),
            ("0x08（書記素）", 0x08),
            ("0x10（wcswidth）", 0x10),
            ("0x18（コンソール）", 0x18),
        ];
        let names = [
            ("ascii", "`a`"),
            ("kanji", "`漢`"),
            ("hiragana", "`あ`"),
            ("half_kana", "`ｶ`"),
            ("circle", "`○`"),
            ("square", "`■`"),
            ("ellipsis", "`…`"),
            ("box", "`─`"),
            ("degree", "`°`"),
            ("greek", "`α`"),
            ("cyrillic", "`д`"),
            ("circled_digit", "`①`"),
            ("emoji", "`😀`"),
            ("emoji_vs16", "ハート + 異体字セレクタ 16"),
            ("zwj_family", "ZWJ でつないだ家族の絵文字"),
            ("flag", "国旗（地域指示記号 2 つ）"),
            ("combining", "`e` + 結合アクセント"),
            ("dakuten", "`か` + 結合濁点"),
        ];
        let runs: Vec<Outcome> = flag_sets
            .iter()
            .map(|(_, flags)| probe.run(backend, *flags, &["width"], Host::Silent, false))
            .collect();
        let mut header = String::from("| 文字 |");
        let mut rule = String::from("|---|");
        for (label, _) in flag_sets {
            let _ = write!(header, " 指定 {label} |");
            rule.push_str("---:|");
        }
        println!("{header}\n{rule}");
        for (key, label) in names {
            let mut row = format!("| {label} |");
            for run in &runs {
                let _ = write!(row, " {} |", run.get(&format!("width.{key}")));
            }
            println!("{row}");
        }
        println!();
    }

    /// 終わり方。
    fn exits(probe: &mut Probe, backend: &Backend) {
        println!("### 終わり方\n");
        println!(
            "「子の終了」から「出力の終わり」までの時間と、終わりに届くバイト列を見る。終了の時刻は OS が記録した値、出力の終わりは、読み取りが戻った時点である。\n"
        );
        println!(
            "| 場面 | 終わり方 | 子の終了から、実体のプロセスの終了まで（ms） | 子の終了から、出力の終わりまで（ms） | 番号つきの行が全部届いたか | 最後に届いたバイト列 |"
        );
        println!("|---|---|---:|---:|---|---|");
        let second = probe.report_path();
        let second_text = second.to_string_lossy().into_owned();
        let cases: Vec<(&str, Vec<&str>, bool, usize)> = vec![
            (
                "`END` を書いて終わる（改行なし）",
                vec!["tail", "0"],
                false,
                0,
            ),
            ("`END` と改行を書いて終わる", vec!["tail", "1"], false, 0),
            (
                "3,000 行を書いて、すぐ終わる",
                vec!["lines", "3000"],
                false,
                3000,
            ),
            (
                "3,000 行を書いて、すぐ終わる（最後の行に改行なし）",
                vec!["lines", "3000", "nofinal"],
                false,
                3000,
            ),
            (
                "3,000 行。参照を手放さず、読みながら閉じる",
                vec!["lines", "3000"],
                true,
                3000,
            ),
            (
                "孫を起こして、子は 150 ms 後に終わる。孫は 500 ms 後に 200 行を書く",
                vec!["grandchild", "200", "500", &second_text, "linger=150"],
                false,
                200,
            ),
            (
                "同じ。参照を手放さず、子が終わったら閉じる",
                vec!["grandchild", "200", "500", &second_text, "linger=150"],
                true,
                200,
            ),
        ];
        for (label, args, never_release, lines) in cases {
            let _ = std::fs::remove_file(&second);
            let run = probe.run(backend, 0, &args, Host::Silent, never_release);
            let out = run.output();
            let complete = if lines == 0 {
                "-".to_string()
            } else {
                let mut at = 0usize;
                let mut found = 0usize;
                for i in 1..=lines {
                    let marker = format!("L{i:06}:");
                    match find(&out[at..], marker.as_bytes()) {
                        Some(p) => {
                            at += p;
                            found += 1;
                        }
                        None => break,
                    }
                }
                if found == lines {
                    "届いた".to_string()
                } else {
                    format!("{found} 行まで")
                }
            };
            let f = &run.finished;
            let path = match f.close_path {
                ClosePath::ReleasedThenEof => "参照を手放してあり、自分から閉じた",
                ClosePath::ClosedWhileReading => "読みながら閉じた",
                ClosePath::EofTimedOut => "出力の終わりが来なかった",
                ClosePath::ReadFailed => "読み取りが失敗した",
            };
            let tail_start = out.len().saturating_sub(60);
            // 文字の途中から始めない。
            let mut from = tail_start;
            while from < out.len() && out[from] & 0xC0 == 0x80 {
                from += 1;
            }
            println!(
                "| {label} | {path}{} | {} | {} | {complete} | {} |",
                if run.released {
                    ""
                } else {
                    "（手放していない）"
                },
                between(f.child_exit_time, f.host_exit_time),
                between(f.child_exit_time, f.eof_time),
                show(&out[from..])
            );
        }
        let _ = std::fs::remove_file(&second);

        // 入力のパイプを閉じたときの動き。
        let line = command_line(&[probe.child_exe.as_str(), "NUL", "hold", "20000"]);
        let env = EnvPlan::product();
        let mut options = SessionOptions::new(backend, &line, &env);
        options.track_host = true;
        let mut session = Session::start(&options).expect("始められる");
        std::thread::sleep(Duration::from_millis(300));
        let t0 = Instant::now();
        let closed = session.close_input();
        let mut exit: Option<(u128, u32)> = None;
        let mut eof: Option<u128> = None;
        while t0.elapsed() < Duration::from_secs(5) && (exit.is_none() || eof.is_none()) {
            if exit.is_none()
                && let Ok(Some(code)) = session.child().wait(0)
            {
                exit = Some((t0.elapsed().as_millis(), code));
            }
            if eof.is_none() {
                while let Some(ev) = session.recv(Duration::from_millis(5)) {
                    if matches!(ev, ReaderEvent::Eof { .. } | ReaderEvent::Failed { .. }) {
                        eof = Some(t0.elapsed().as_millis());
                        break;
                    }
                }
            }
        }
        let _ = session.finish(Duration::from_millis(200));
        println!(
            "\n子プロセスが動いている間に、端末の側が入力のパイプを閉じた場合（閉じられたか: {closed}）: 子の終了は {}、出力の終わりは {}。\n",
            exit.map_or(
                "5 秒のうちには起きなかった".to_string(),
                |(t, code)| format!("{t} ms 後（終了コード {code:#x}）")
            ),
            eof.map_or("5 秒のうちには来なかった".to_string(), |t| format!(
                "{t} ms 後"
            ))
        );
    }
}
