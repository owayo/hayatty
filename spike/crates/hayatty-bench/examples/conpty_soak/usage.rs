//! 時間の分布と、プロセスのメモリ・ハンドル・スレッド・CPU 時間。

use std::io;
use std::mem::zeroed;
use std::ops::Range;
use std::ptr::null;
use std::time::Duration;

use hayatty_bench::json::Json;
use hayatty_bench::measure::{fmt_bytes, stats};
use hayatty_pty::{OwnedHandle, open_process_for_query};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject,
};
use windows_sys::Win32::System::Memory::{GetProcessHeap, HEAP_SUMMARY, HeapSummary};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessHandleCount, GetProcessTimes,
};

/// 時間の分布。値を 1 つずつ残さないので、長く動かしてもこの道具のメモリは増えない。
pub struct Latency {
    /// マイクロ秒を上位 6 ビットに丸めた値ごとの件数。誤差は 3% に収まる。
    counts: Vec<u64>,
    max: u64,
}

impl Default for Latency {
    fn default() -> Self {
        Latency {
            counts: vec![0; 64 + 32 * 58],
            max: 0,
        }
    }
}

impl Latency {
    pub fn record(&mut self, time: Duration) {
        let us = time.as_micros() as u64;
        let shift = (64 - us.leading_zeros()).saturating_sub(6);
        self.counts[(shift * 32) as usize + (us >> shift) as usize] += 1;
        self.max = self.max.max(us);
    }

    pub fn merge(&mut self, other: &Latency) {
        for (a, b) in self.counts.iter_mut().zip(&other.counts) {
            *a += b;
        }
        self.max = self.max.max(other.max);
    }

    pub fn summary(&self) -> Summary {
        let count: u64 = self.counts.iter().sum();
        let percentile = |percent: u64| {
            let mut left = (count * percent).div_ceil(100);
            let index = self.counts.iter().position(|&n| {
                left = left.saturating_sub(n);
                left == 0
            });
            let index = index.unwrap_or_default();
            let shift = (index / 32).saturating_sub(1);
            ((index - shift * 32) << shift) as f64 / 1e3
        };
        Summary {
            count,
            p50_ms: percentile(50),
            p99_ms: percentile(99),
            max_ms: self.max as f64 / 1e3,
        }
    }
}

pub struct Summary {
    pub count: u64,
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

impl Summary {
    pub fn json(&self) -> Json {
        Json::obj()
            .set("count", self.count)
            .set("p50_ms", self.p50_ms)
            .set("p99_ms", self.p99_ms)
            .set("max_ms", self.max_ms)
    }
}
/// この道具と、始めたプロセスの全部を入れるジョブ。途中で止めても、子プロセスを残さない。
pub struct Job(OwnedHandle);

impl Job {
    pub fn enter() -> io::Result<Job> {
        // SAFETY: 名前と属性を付けずに作り、持ち主を 1 回だけ移す。
        let job = unsafe { OwnedHandle::from_raw(CreateJobObjectW(null(), null())) }
            .ok_or_else(io::Error::last_os_error)?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: 種類と構造体と大きさがそろっていて、呼び出しの間、どちらも生きている。
        let ok = unsafe {
            SetInformationJobObject(
                job.as_raw(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            ) != 0
                && AssignProcessToJobObject(job.as_raw(), GetCurrentProcess()) != 0
        };
        if !ok {
            return Err(io::Error::last_os_error());
        }
        Ok(Job(job))
    }

    /// 動いているプロセスの数（この道具を含む）と、終わったものも含む CPU 時間の合計（秒）。
    pub fn accounting(&self) -> (u32, f64) {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: 種類と構造体と大きさがそろっている。
        unsafe {
            QueryInformationJobObject(
                self.0.as_raw(),
                JobObjectBasicAccountingInformation,
                std::ptr::from_mut(&mut info).cast(),
                size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        };
        (
            info.ActiveProcesses,
            (info.TotalUserTime + info.TotalKernelTime) as f64 / 1e7,
        )
    }
}

/// プロセスの資源。複数のプロセスの合計にも使う。
#[derive(Clone, Copy, Default)]
pub struct Usage {
    pub processes: u64,
    pub private_bytes: u64,
    pub handles: u64,
    pub threads: u64,
}

impl Usage {
    fn add(&mut self, other: Usage) {
        self.processes += other.processes;
        self.private_bytes += other.private_bytes;
        self.handles += other.handles;
        self.threads += other.threads;
    }

    pub fn json(&self) -> Json {
        Json::obj()
            .set("processes", self.processes)
            .set("private_bytes", self.private_bytes)
            .set("handles", self.handles)
            .set("threads", self.threads)
    }
}

impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} 個 {}、ハンドル {}、スレッド {}",
            self.processes,
            fmt_bytes(self.private_bytes as f64),
            self.handles,
            self.threads
        )
    }
}

/// ある時点の資源。
#[derive(Clone, Copy, Default)]
pub struct Snapshot {
    pub own: Usage,
    /// この道具のヒープのうち、使っている量。空いた領域は OS に返るとは限らないので、メモリの漏れは
    /// プライベートバイトではなく、この値で判定する。
    pub own_heap: u64,
    /// ConPTY の実体のプロセスの合計。
    pub hosts: Usage,
    /// そのうち、始めから動くものの合計。
    pub oldest_hosts: Usage,
}

fn heap_in_use() -> u64 {
    let mut summary = HEAP_SUMMARY {
        cb: size_of::<HEAP_SUMMARY>() as u32,
        ..Default::default()
    };
    // SAFETY: このプロセスのヒープと、大きさを書いた構造体を渡す。
    unsafe { HeapSummary(GetProcessHeap(), 0, &mut summary) };
    summary.cbAllocated as u64
}

fn ticks(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

/// メモリとハンドルの数と、始まった時刻（1601 年からの 100 ナノ秒の数）。
fn read(process: &OwnedHandle, threads: u32) -> Option<(Usage, u64)> {
    // SAFETY: どの構造体も整数だけからなり、全部のビットが 0 の値は正しい。
    let mut memory: PROCESS_MEMORY_COUNTERS_EX = unsafe { zeroed() };
    memory.cb = size_of_val(&memory) as u32;
    let mut handles = 0;
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: 問い合わせのできるハンドルと、この関数の中の書き込み先を渡す。
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            process.as_raw(),
            (&raw mut memory).cast::<PROCESS_MEMORY_COUNTERS>(),
            memory.cb,
        ) != 0
            && GetProcessHandleCount(process.as_raw(), &mut handles) != 0
            && GetProcessTimes(
                process.as_raw(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            ) != 0
    };
    let usage = Usage {
        processes: 1,
        private_bytes: memory.PrivateUsage as u64,
        handles: handles.into(),
        threads: threads.into(),
    };
    ok.then_some((usage, ticks(created)))
}

/// この道具と、その子で `host` という名前のプロセスを調べる。`oldest` の間に始まったものを、始めから
/// 動くものとして数える。それより前からあるものは、この道具自身のコンソールなので除く。
pub fn snapshot(host: &str, oldest: &Range<u64>) -> io::Result<Snapshot> {
    // SAFETY: 引数は定数と 0 で、成功したハンドルを引き取る。
    let list = unsafe { OwnedHandle::from_raw(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)) }
        .ok_or_else(io::Error::last_os_error)?;
    let me = std::process::id();
    let mut result = Snapshot {
        own_heap: heap_in_use(),
        ..Default::default()
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: 大きさを書いた構造体を渡す。
    let mut more = unsafe { Process32FirstW(list.as_raw(), &mut entry) } != 0;
    while more {
        let name: Vec<u16> = entry
            .szExeFile
            .into_iter()
            .take_while(|&c| c != 0)
            .collect();
        let is_host = entry.th32ParentProcessID == me
            && String::from_utf16_lossy(&name).eq_ignore_ascii_case(host);
        if (is_host || entry.th32ProcessID == me)
            // 調べる間に終わったものは飛ばす。
            && let Ok(process) = open_process_for_query(entry.th32ProcessID)
            && let Some((usage, created)) = read(&process, entry.cntThreads)
        {
            if !is_host {
                result.own = usage;
            } else if created >= oldest.start {
                result.hosts.add(usage);
                if created < oldest.end {
                    result.oldest_hosts.add(usage);
                }
            }
        }
        // SAFETY: 同上。
        more = unsafe { Process32NextW(list.as_raw(), &mut entry) } != 0;
    }
    Ok(result)
}

/// 増え続けているか。並びを 4 つに分け、中央値が続けて増えて、増えた割合が `allowed` を超えたら真。
pub fn keeps_growing(values: &[f64], allowed: f64) -> bool {
    let medians: Vec<f64> = values
        .chunks(values.len().div_ceil(4).max(1))
        .map(|part| stats(part).median)
        .collect();
    medians.len() == 4
        && medians.windows(2).all(|w| w[0] < w[1])
        && medians[3] > medians[0] * (1.0 + allowed)
}
