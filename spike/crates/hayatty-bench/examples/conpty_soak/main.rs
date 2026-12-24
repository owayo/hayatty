//! 端末を並べて長く動かし、出力の欠けや止まり、メモリの増え続けが無いかを調べる。本体のタブと同じ、
//! 入出力の共有スレッドを通す。画面描画を含まない。
//!
//! 使い方: `conpty_soak <分 | quick> [端末の数] [1 端末の KB/秒]`
//!
//! 同梱版は `HAYATTY_CONPTY_DIR` で場所を指定する。無ければ OS 標準で動かす。`quick` は、わざと起こした
//! 異常を見つけられるかを確かめてから、全部の動作を 30 秒で一巡する。途中の値は標準エラー出力に、
//! まとめの JSON は標準出力に出す。異常があれば、終了コード 1 で終わる。
#[cfg(not(windows))]
fn main() {
    eprintln!("Windows で実行してください。");
}

#[cfg(windows)]
mod console;
#[cfg(windows)]
mod stream;
#[cfg(windows)]
mod terminal;
#[cfg(windows)]
mod usage;
#[cfg(windows)]
mod writer;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == writer::ARG) {
        return writer::run(&args[1..]).into();
    }
    soak::main(&args)
}

#[cfg(windows)]
mod soak {
    use std::mem::ManuallyDrop;
    use std::process::ExitCode;
    use std::sync::atomic::Ordering::Relaxed;
    use std::thread;
    use std::time::{Duration, Instant};

    use hayatty_bench::json::Json;
    use hayatty_bench::measure::{CpuSample, cpu_sample, fmt_bytes};
    use hayatty_pty::hub::Hub;
    use hayatty_pty::{Backend, os_version_string, pinned_bundle, system_time_100ns};
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };

    use crate::stream::mix;
    use crate::terminal::{Beat, Plan, Totals, run};
    use crate::usage::{Job, Latency, Snapshot, Summary, keeps_growing, snapshot};
    use crate::writer::faults;

    /// 異常がこの数になったら、時間の途中でも終える。
    const MAX_FAILURES: usize = 50;
    const USAGE: &str = "使い方: conpty_soak <分 | quick> [端末の数] [1 端末の KB/秒]";

    struct Config {
        hub: Hub,
        backend: Backend,
        exe: String,
        quick: bool,
        length: Duration,
        terminals: usize,
        /// 1 端末が 1 秒あたりに書くバイト数。
        rate: u64,
        seed: u64,
        start: Instant,
    }

    fn parse(args: &[String]) -> Option<Config> {
        let quick = args.first()? == "quick";
        let minutes = if quick { 0.5 } else { args[0].parse().ok()? };
        let number = |i: usize, default: u64| match args.get(i) {
            Some(text) => text.parse().ok().filter(|&n| n > 0),
            None => Some(default),
        };
        Some(Config {
            hub: Hub::new().ok()?,
            backend: match std::env::var_os("HAYATTY_CONPTY_DIR") {
                Some(path) => Backend::Bundled(pinned_bundle(path.as_ref()).unwrap()),
                None => Backend::Inbox,
            },
            exe: std::env::current_exe().ok()?.to_str()?.to_string(),
            quick,
            length: Duration::try_from_secs_f64(minutes * 60.0).ok()?,
            terminals: number(1, 20)? as usize,
            rate: number(2, 64)? * 1000,
            seed: system_time_100ns(),
            start: Instant::now(),
        })
    }

    impl Config {
        /// 端末 `slot` の `turn` 回目の動かし方。半分は始めから終わりまで動かし、残りは開閉を繰り返す。
        fn plan(&self, slot: usize, turn: u64) -> Plan<'_> {
            let seed = mix(self.seed ^ slot as u64, turn);
            let stays = slot.is_multiple_of(2);
            // 秒の区切りにそろえ、いくつかの端末を同時に入れ替える。
            let life = if self.quick {
                1 + seed % 3
            } else {
                5 + seed % 13
            };
            let until = (self.start.elapsed() + Duration::from_secs(life)).as_secs() + 1;
            Plan {
                hub: &self.hub,
                backend: &self.backend,
                exe: &self.exe,
                seed,
                rate: self.rate,
                // ときどき、速さを絞らない出力から始める。
                burst: if turn % 3 == 1 { 4_000_000 } else { 0 },
                fault: "",
                until: (!stays).then(|| self.start + Duration::from_secs(until)),
                close: !stays && turn % 3 == 2,
                ping: Duration::from_millis(250),
                resize: Duration::from_millis(if self.quick { 700 } else { 10_000 }),
                limit: Duration::from_secs(if self.quick { 20 } else { 30 }),
            }
        }
    }

    pub fn main(args: &[String]) -> ExitCode {
        let Some(config) = parse(args) else {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        };
        // SAFETY: 引数は定数である。長く動かす間に、PC が自動でスリープしないようにする。
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        // ジョブを閉じると、この道具も終わらされる。終了コードを返せるように、閉じるのは OS に任せる。
        let job = ManuallyDrop::new(Job::enter().expect("子プロセスを入れるジョブを作れない"));
        let mut failures = if config.quick {
            missed_faults(&config)
        } else {
            Vec::new()
        };
        let report = soak(&config, &job, &mut failures);
        // 実体のプロセスが終わるまでのわずかな時間を待ってから、残っているものを数える。
        let start = Instant::now();
        while job.accounting().0 > 1 && start.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(50));
        }
        let left = job.accounting().0 - 1;
        if left != 0 {
            failures.push(format!("終わった後もプロセスが {left} 個残っている"));
        }
        print(report, &failures);
        ExitCode::from(u8::from(!failures.is_empty()))
    }

    fn print(report: Json, failures: &[String]) {
        eprintln!("異常 {} 件", failures.len());
        for failure in failures {
            eprintln!("  {failure}");
        }
        let list: Vec<Json> = failures.iter().map(|f| Json::from(f.as_str())).collect();
        print!("{}", report.set("failures", list).to_pretty());
    }

    /// わざと起こした異常のうち、見つけられなかったもの。
    fn missed_faults(config: &Config) -> Vec<String> {
        let plan = |fault| Plan {
            fault,
            rate: 200_000,
            burst: 0,
            // 終わり方の異常だけは、終わらせて確かめる。ほかは、見つけた所で終わる。
            until: matches!(fault, "code" | "tail").then(Instant::now),
            close: false,
            // 止まりを起こすものは、いつもこの時間だけかかる。混んだ機械での始まりの遅れより長くする。
            limit: Duration::from_secs(match fault {
                "stall" | "deaf" | "mute" => 5,
                _ => 20,
            }),
            ..config.plan(0, 0)
        };
        thread::scope(|scope| {
            let trials: Vec<_> = faults(&config.backend)
                .map(|(fault, expected)| {
                    let trial = scope
                        .spawn(move || run(&plan(fault), &Totals::default(), &Beat::new()).err());
                    (fault, expected, trial)
                })
                .collect();
            trials
                .into_iter()
                .filter_map(|(fault, expected, trial)| {
                    let found = trial.join().ok().flatten().unwrap_or_default();
                    eprintln!("わざと起こした異常 {fault}: {found}");
                    (!found.contains(expected))
                        .then(|| format!("わざと起こした異常 {fault} を見つけられない"))
                })
                .collect()
        })
    }

    /// 1 回ぶんの記録。長く動かしても、この道具のメモリがほとんど増えない大きさにする。
    struct Sample {
        seconds: f64,
        bytes: u64,
        opened: u64,
        round_trips: Summary,
        /// この道具と子プロセスが使った CPU と、ほかのプロセスも含む機械全体の CPU。
        cpu_percent: f64,
        machine_cpu_percent: f64,
        usage: Snapshot,
    }

    impl Sample {
        fn print(&self, host: &str) {
            let (trips, usage) = (&self.round_trips, &self.usage);
            eprintln!(
                "{:.0} 秒: {:.1} MB、開いた端末 {}、往復 {} 回 p50 {:.2} p99 {:.2} 最大 {:.1} ms、CPU {:.1}%（機械全体 {:.1}%）",
                self.seconds,
                self.bytes as f64 / 1e6,
                self.opened,
                trips.count,
                trips.p50_ms,
                trips.p99_ms,
                trips.max_ms,
                self.cpu_percent,
                self.machine_cpu_percent,
            );
            eprintln!(
                "  この道具 {}、使用中のヒープ {}\n  {host} {}\n  　始めから動くもの {}",
                usage.own,
                fmt_bytes(usage.own_heap as f64),
                usage.hosts,
                usage.oldest_hosts
            );
        }

        fn json(&self) -> Json {
            Json::obj()
                .set("seconds", self.seconds)
                .set("bytes", self.bytes)
                .set("opened", self.opened)
                .set("round_trips", self.round_trips.json())
                .set("cpu_percent", self.cpu_percent)
                .set("machine_cpu_percent", self.machine_cpu_percent)
                .set("own", self.usage.own.json())
                .set("own_heap_bytes", self.usage.own_heap)
                .set("hosts", self.usage.hosts.json())
                .set("oldest_hosts", self.usage.oldest_hosts.json())
        }
    }

    fn soak(config: &Config, job: &Job, failures: &mut Vec<String>) -> Json {
        let host = config.backend.host_exe();
        let host = host.file_name().unwrap_or_default().to_string_lossy();
        let totals = Totals::default();
        let beats: Vec<Beat> = (0..config.terminals).map(|_| Beat::new()).collect();
        // この時刻より前に始まった実体を、始めから動くものとして数える。
        let begun = system_time_100ns() + 50_000_000;
        let (start, first_cpu) = (Instant::now(), job.accounting().1);
        let every = Duration::from_secs(if config.quick { 5 } else { 60 });
        let mut samples: Vec<Sample> = Vec::new();
        let mut round_trips = Latency::default();
        thread::scope(|scope| {
            for (slot, beat) in beats.iter().enumerate() {
                let totals = &totals;
                scope.spawn(move || {
                    for turn in 0.. {
                        if let Err(e) = run(&config.plan(slot, turn), totals, beat) {
                            // 起きる回数も調べるので、続けて次の端末を開く。
                            let at = start.elapsed().as_secs_f64();
                            let failure =
                                format!("{at:.0} 秒、端末 {slot} の {} 回目: {e}", turn + 1);
                            eprintln!("異常: {failure}");
                            let mut failures = totals.failures.lock().unwrap();
                            failures.push(failure);
                            if failures.len() == MAX_FAILURES {
                                totals.stopping.store(true, Relaxed);
                            }
                        }
                        if totals.stopping.load(Relaxed) {
                            break;
                        }
                    }
                    beat.finish();
                });
            }
            let (mut done, mut last_cpu, mut machine) = (false, first_cpu, cpu_sample());
            while !done {
                thread::sleep(Duration::from_millis(200));
                stop_if_stuck(&beats, config);
                let elapsed = start.elapsed();
                done = elapsed >= config.length || totals.stopping.load(Relaxed);
                if done || elapsed >= every * (samples.len() as u32 + 1) {
                    let trips = std::mem::take(&mut *totals.round_trips.lock().unwrap());
                    let seconds = elapsed.as_secs_f64();
                    let part = seconds - samples.last().map_or(0.0, |s| s.seconds);
                    let cpu = job.accounting().1;
                    let before = std::mem::replace(&mut machine, cpu_sample());
                    let sample = Sample {
                        seconds,
                        bytes: totals.bytes.load(Relaxed),
                        opened: totals.opened.load(Relaxed),
                        round_trips: trips.summary(),
                        cpu_percent: cpu_percent(cpu - last_cpu, part),
                        machine_cpu_percent: busy_percent(before, machine),
                        usage: snapshot(&host, begun).unwrap_or_default(),
                    };
                    sample.print(&host);
                    samples.push(sample);
                    round_trips.merge(&trips);
                    last_cpu = cpu;
                }
                totals.stopping.fetch_or(done, Relaxed);
            }
            while !beats.iter().all(Beat::finished) {
                stop_if_stuck(&beats, config);
                thread::sleep(Duration::from_millis(20));
            }
        });
        round_trips.merge(&totals.round_trips.lock().unwrap());
        failures.append(&mut totals.failures.lock().unwrap());
        failures.extend(growing(&samples).map(|name| format!("{name}が増え続けている")));
        let seconds = start.elapsed().as_secs_f64();
        let mut report = Json::obj()
            .set("backend", config.backend.name())
            .set("host_version", config.backend.host_version())
            .set("windows", os_version_string())
            .set("terminals", config.terminals)
            .set("rate_kb_s", config.rate / 1000)
            .set("seconds", seconds);
        for (name, count) in [
            ("bytes", &totals.bytes),
            ("lines", &totals.lines),
            ("opened", &totals.opened),
            ("deaf", &totals.deaf),
            ("ungreeted", &totals.ungreeted),
            ("exited", &totals.exited),
            ("closed", &totals.closed),
            ("resizes", &totals.resizes),
        ] {
            report = report.set(name, count.load(Relaxed));
        }
        let cpu = cpu_percent(job.accounting().1 - first_cpu, seconds);
        let closing = totals.closing.lock().unwrap().summary();
        let list: Vec<Json> = samples.iter().map(Sample::json).collect();
        let starting = totals.starting.lock().unwrap().summary();
        report
            .set("starting", starting.json())
            .set("round_trips", round_trips.summary().json())
            .set("closing", closing.json())
            .set("cpu_percent", cpu)
            .set("samples", list)
    }

    /// この道具と子プロセスが使った CPU の割合。機械の全部の論理 CPU を 100% とする。
    fn cpu_percent(cpu_seconds: f64, seconds: f64) -> f64 {
        let cpus = thread::available_parallelism().map_or(1, usize::from);
        100.0 * cpu_seconds / seconds / cpus as f64
    }

    fn busy_percent(before: Option<CpuSample>, after: Option<CpuSample>) -> f64 {
        let Some((busy, total, _)) = before.zip(after).map(|(a, b)| a.delta(&b)) else {
            return 0.0;
        };
        100.0 * busy as f64 / total.max(1) as f64
    }

    /// 戻ってこない処理があれば、プロセスごと終わる。止まったスレッドは、ほかの方法では片付けられない。
    fn stop_if_stuck(beats: &[Beat], config: &Config) {
        // 終える処理にも上限があり、正しく動いていれば、これより前に戻る。
        let limit = config.plan(0, 0).limit * 3;
        for (slot, beat) in beats.iter().enumerate() {
            if let Some(what) = beat.stuck(limit) {
                let report = Json::obj().set("backend", config.backend.name());
                print(report, &[format!("端末 {slot} の{what}が戻らない")]);
                std::process::exit(1);
            }
        }
    }

    /// 増え続けている資源の名前。始めの 1 割は、落ち着くまでの間として除く。
    fn growing(samples: &[Sample]) -> impl Iterator<Item = &'static str> {
        let settled = &samples[samples.len().div_ceil(10).min(samples.len())..];
        type Read = fn(&Snapshot) -> u64;
        let checks: [(&str, f64, Read); 6] = [
            ("この道具のメモリ", 0.05, |s| s.own_heap),
            ("この道具のハンドル", 0.02, |s| s.own.handles),
            ("この道具のスレッド", 0.02, |s| s.own.threads),
            // 漏れがなくても、1 個あたり 4 GB ほど流すまでは 3 MiB から 6 MiB 近くまで増え、その後は
            // ほぼ横ばいになる（1.25.2611.9001 で実測）。それを漏れと取り違えない幅にする。
            ("ConPTY のメモリ", 1.0, |s| s.oldest_hosts.private_bytes),
            ("ConPTY のハンドル", 0.02, |s| s.oldest_hosts.handles),
            ("ConPTY のスレッド", 0.02, |s| s.oldest_hosts.threads),
        ];
        checks.into_iter().filter_map(|(name, allowed, read)| {
            let values: Vec<f64> = settled.iter().map(|s| read(&s.usage) as f64).collect();
            keeps_growing(&values, allowed).then_some(name)
        })
    }
}
