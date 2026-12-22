//! Windows の PTY 作成開始から cmd のプロンプトを受け取るまで。画面描画の時間を含まない。
#[cfg(not(windows))]
fn main() {
    eprintln!("Windows で実行してください。");
}

#[cfg(windows)]
fn main() {
    use std::sync::Barrier;
    use std::thread;
    use std::time::{Duration, Instant};

    use hayatty_bench::measure::private_bytes;
    use hayatty_pty::{Backend, EnvPlan, Session, SessionOptions, pinned_bundle, self_cpu_times};

    const PROMPT: &str = "HayattyReady";
    let backend = match std::env::var_os("HAYATTY_CONPTY_DIR") {
        Some(path) => Backend::Bundled(pinned_bundle(std::path::Path::new(&path)).unwrap()),
        None => Backend::Inbox,
    };
    let mut env = EnvPlan::product();
    env.set.push(("PROMPT".into(), PROMPT.into()));
    let mut options = SessionOptions::new(&backend, "cmd.exe /d /k", &env);
    options.track_host = match std::env::args().nth(1).as_deref() {
        Some("track") => true,
        Some("normal") => false,
        _ => panic!("normal または track を指定してください"),
    };
    let count = match std::env::args().nth(2).as_deref() {
        Some("1") => 1,
        Some("20") => 20,
        _ => panic!("1 または 20 を指定してください"),
    };
    let start = Barrier::new(count);
    let sessions = thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..count {
            workers.push(scope.spawn(|| {
                start.wait();
                let now = Instant::now();
                let session = Session::start(&options).unwrap();
                let found = session.pump_until(&mut Vec::new(), Duration::from_secs(15), |bytes| {
                    bytes.windows(PROMPT.len()).any(|w| w == PROMPT.as_bytes())
                });
                let elapsed = now.elapsed();
                assert!(found, "プロンプトを受信できない");
                assert_eq!(session.host().is_some(), options.track_host);
                (elapsed, session)
            }));
        }
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<Vec<_>>()
    });
    let cpu = self_cpu_times();
    thread::sleep(Duration::from_secs(2));
    let idle_ms = self_cpu_times().since(&cpu).total_secs() * 1000.0;
    let private = private_bytes();
    let mut times: Vec<_> = sessions.iter().map(|(t, _)| t.as_micros()).collect();
    times.sort_unstable();
    println!(
        "backend={} track={} tabs={count} prompt_us={times:?} idle_2s_cpu_ms={idle_ms:.3} private_bytes={private:?}",
        backend.name(),
        options.track_host
    );
    for (_, session) in sessions {
        session.write(b"exit 0\r").unwrap();
        assert_eq!(
            session.finish(Duration::from_secs(10)).unwrap().exit_code,
            Some(0)
        );
    }
}
