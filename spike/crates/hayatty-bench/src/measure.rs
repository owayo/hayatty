//! 計測の道具。中央値、単位の変換、プロセスのメモリ、表の整形。

/// 標本のまとめ。
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub median: f64,
    pub min: f64,
    pub max: f64,
    pub n: usize,
}

/// 中央値、最小、最大を求める。
pub fn stats(samples: &[f64]) -> Stats {
    if samples.is_empty() {
        return Stats::default();
    }
    let mut v = samples.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    let median = if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    };
    Stats {
        median,
        min: v[0],
        max: v[n - 1],
        n,
    }
}

/// 速さ。この計測では 1 MB を 1,000,000 バイトとする。
pub fn mb_per_s(bytes: usize, secs: f64) -> f64 {
    bytes as f64 / 1e6 / secs
}

/// このプロセスのプライベートバイト（コミットした私有メモリ）。読めない環境では `None`。
#[cfg(windows)]
pub fn private_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: 構造体は整数だけでできているので、0 で埋めた値は正しい値である。
    let mut counters: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: 自分のプロセスの擬似ハンドルと、大きさを正しく伝えた出力先を渡している。
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
    };
    (ok != 0).then_some(counters.PrivateUsage as u64)
}

#[cfg(not(windows))]
pub fn private_bytes() -> Option<u64> {
    None
}

/// ある時点での、機械の全体と自分のプロセスの CPU 時間（100 ナノ秒単位）。
///
/// 2 点の差から、その間にほかのプロセスがどれだけ CPU を使っていたかを求める。
/// ほかの仕事が動いている機械では、速さの値がその影響を受けるので、結果と一緒に記録する。
#[derive(Clone, Copy, Debug, Default)]
pub struct CpuSample {
    idle: u64,
    kernel: u64,
    user: u64,
    own: u64,
}

#[cfg(windows)]
pub fn cpu_sample() -> Option<CpuSample> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, GetSystemTimes,
    };

    fn ticks(t: &FILETIME) -> u64 {
        (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
    }
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    let (mut created, mut exited, mut own_kernel, mut own_user) = (zero, zero, zero, zero);
    // SAFETY: どの引数も、この関数の中にある FILETIME への正しいポインタである。
    let ok = unsafe {
        GetSystemTimes(&raw mut idle, &raw mut kernel, &raw mut user) != 0
            && GetProcessTimes(
                GetCurrentProcess(),
                &raw mut created,
                &raw mut exited,
                &raw mut own_kernel,
                &raw mut own_user,
            ) != 0
    };
    ok.then(|| CpuSample {
        idle: ticks(&idle),
        kernel: ticks(&kernel),
        user: ticks(&user),
        own: ticks(&own_kernel) + ticks(&own_user),
    })
}

#[cfg(not(windows))]
pub fn cpu_sample() -> Option<CpuSample> {
    None
}

impl CpuSample {
    /// この時点から `to` までの、機械の全体で使われた CPU 時間、全部の論理 CPU の時間、
    /// 自分のプロセスが使った CPU 時間（どれも 100 ナノ秒単位）。
    ///
    /// 自分のプロセスのほかに、引いておきたいプロセスがあるとき（子プロセスなど）に使う。
    pub fn delta(&self, to: &CpuSample) -> (u64, u64, u64) {
        let total = (to.kernel - self.kernel) + (to.user - self.user);
        let busy = total.saturating_sub(to.idle - self.idle);
        (busy, total, to.own - self.own)
    }
}

/// 2 点の間に、ほかのプロセスが使っていた CPU の割合（0〜1。全部の論理 CPU に対する割合）。
pub fn other_load(from: &CpuSample, to: &CpuSample) -> f64 {
    // カーネル時間には、何もしていない時間が含まれる。
    let total = (to.kernel - from.kernel) + (to.user - from.user);
    if total == 0 {
        return 0.0;
    }
    let busy = total.saturating_sub(to.idle - from.idle);
    busy.saturating_sub(to.own - from.own) as f64 / total as f64
}

/// 区間を測り始める。
pub struct LoadProbe(Option<CpuSample>);

impl LoadProbe {
    pub fn start() -> Self {
        LoadProbe(cpu_sample())
    }

    /// 測り始めてからいままでの、ほかのプロセスの負荷。読めない環境では `None`。
    pub fn finish(&self) -> Option<f64> {
        Some(other_load(self.0.as_ref()?, &cpu_sample()?))
    }
}

/// ほかのプロセスの負荷が `threshold` を下回るまで、最大 `max_secs` 秒待つ。
/// 返り値は、最後に見た負荷と、待った秒数。
pub fn wait_until_quiet(max_secs: u64, threshold: f64) -> (Option<f64>, u64) {
    let mut waited = 0;
    loop {
        let Some(a) = cpu_sample() else {
            return (None, waited);
        };
        std::thread::sleep(std::time::Duration::from_secs(1));
        let Some(b) = cpu_sample() else {
            return (None, waited);
        };
        let load = other_load(&a, &b);
        if load < threshold || waited >= max_secs {
            return (Some(load), waited);
        }
        waited += 1;
    }
}

/// このプロセスの優先度を上げる。ほかの仕事に割り込まれにくくするためで、自分のプロセスにしか効かない。
#[cfg(windows)]
pub fn raise_priority() -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, HIGH_PRIORITY_CLASS, SetPriorityClass,
    };
    // SAFETY: 自分のプロセスの擬似ハンドルを渡している。
    unsafe { SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS) != 0 }
}

#[cfg(not(windows))]
pub fn raise_priority() -> bool {
    false
}

/// このスレッドがいま動いている論理 CPU の番号。分からなければ `None`。
#[cfg(windows)]
pub fn current_cpu() -> Option<u32> {
    use windows_sys::Win32::System::Threading::GetCurrentProcessorNumber;
    // SAFETY: 引数を取らず、呼び出したスレッドの状態を読むだけの関数である。
    Some(unsafe { GetCurrentProcessorNumber() })
}

#[cfg(not(windows))]
pub fn current_cpu() -> Option<u32> {
    None
}

/// 負荷を百分率で書く。
pub fn fmt_load(load: Option<f64>) -> String {
    load.map_or("不明".to_string(), |l| format!("{:.1}%", l * 100.0))
}

/// バイト数を、読みやすい単位で書く。
pub fn fmt_bytes(n: f64) -> String {
    const KIB: f64 = 1024.0;
    if n >= KIB * KIB * KIB {
        format!("{:.2} GiB", n / (KIB * KIB * KIB))
    } else if n >= KIB * KIB {
        format!("{:.2} MiB", n / (KIB * KIB))
    } else if n >= KIB {
        format!("{:.1} KiB", n / KIB)
    } else {
        format!("{n:.0} B")
    }
}

/// 3 桁ごとに区切った整数。
pub fn fmt_int(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Markdown の表を作る。
pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    out.push_str("| ");
    out.push_str(&headers.join(" | "));
    out.push_str(" |\n|");
    for (i, _) in headers.iter().enumerate() {
        // 先頭の列は左寄せ、数字の列は右寄せにする。
        out.push_str(if i == 0 { "---|" } else { "---:|" });
    }
    out.push('\n');
    for row in rows {
        out.push_str("| ");
        out.push_str(&row.join(" | "));
        out.push_str(" |\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_of_odd_and_even_counts() {
        assert_eq!(stats(&[3.0, 1.0, 2.0]).median, 2.0);
        assert_eq!(stats(&[4.0, 1.0, 2.0, 3.0]).median, 2.5);
        let s = stats(&[5.0, 9.0, 7.0]);
        assert_eq!((s.min, s.max, s.n), (5.0, 9.0, 3));
    }

    #[test]
    fn formatting() {
        assert_eq!(fmt_int(1_234_567), "1,234,567");
        assert_eq!(fmt_int(999), "999");
        assert_eq!(fmt_bytes(1536.0), "1.5 KiB");
        assert_eq!(fmt_bytes(16.0 * 1024.0 * 1024.0), "16.00 MiB");
    }

    #[test]
    fn other_load_excludes_own_cpu_time() {
        let a = CpuSample {
            idle: 0,
            kernel: 0,
            user: 0,
            own: 0,
        };
        // 16 の論理 CPU で 1 秒。うち 1 CPU ぶんは自分、4 CPU ぶんはほかのプロセス。
        let b = CpuSample {
            idle: 11,
            kernel: 12,
            user: 4,
            own: 1,
        };
        assert!((other_load(&a, &b) - 0.25).abs() < 1e-9);
        assert_eq!(other_load(&a, &a), 0.0);
        if cfg!(windows) {
            let probe = LoadProbe::start();
            assert!(probe.finish().is_some());
        }
    }

    #[test]
    fn private_bytes_is_readable_on_windows() {
        if cfg!(windows) {
            assert!(private_bytes().unwrap() > 0);
        }
    }
}
