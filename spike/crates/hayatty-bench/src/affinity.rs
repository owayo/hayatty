//! スレッドがいる論理 CPU を調べる。計測のスレッドを、決まった論理 CPU に固定する。
//!
//! 圧縮を別のスレッドで行う構成では、OS が圧縮のスレッドをどの論理 CPU に置くかで、解析の速さが
//! 変わる。解析のスレッドと同じコアの、もう 1 つの論理 CPU に置かれると、2 つのスレッドがコアの
//! 資源を分け合うので、解析が遅くなる。
//!
//! ここでは、その影響を確かめるために、2 つのスレッドの置き場所を選べるようにする。
//!
//! - 別のコア: 解析のスレッドと圧縮のスレッドを、別々のコアの論理 CPU に固定する。
//! - 同じコア: 2 つのスレッドを、同じコアの 2 つの論理 CPU に固定する。
//!
//! どの論理 CPU が同じコアにあるかは、OS に尋ねる。Windows でしか働かない。

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// 解析のスレッドと圧縮のスレッドの置き方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinMode {
    /// 別々のコアに固定する。
    Apart,
    /// 同じコアの 2 つの論理 CPU に固定する。
    SameCore,
}

impl PinMode {
    /// コマンドラインと JSON での名前。
    pub fn name(self) -> &'static str {
        match self {
            PinMode::Apart => "apart",
            PinMode::SameCore => "same-core",
        }
    }
}

/// スレッドを固定した結果。
#[derive(Clone, Copy, Debug)]
pub struct Pinned {
    pub mode: PinMode,
    /// 解析のスレッドと、圧縮のスレッドを固定した論理 CPU の番号。
    pub main_cpu: u32,
    pub worker_cpu: u32,
}

/// 圧縮のスレッドを固定する論理 CPU の番号。固定しないときは `u32::MAX`。
static WORKER_CPU: AtomicU32 = AtomicU32::new(u32::MAX);

/// 呼び出したスレッド（解析のスレッド）を固定し、圧縮のスレッドを固定する先を決める。
///
/// コアの構成が分からないか、コアが足りないか、固定できなかったときは `None` を返す。
pub fn pin_threads(mode: PinMode) -> Option<Pinned> {
    let cores = cores();
    // 番号の最も大きいコアに、解析のスレッドを置く。0 番のコアは、割り込みの処理が集まりやすいので避ける。
    let main_core = *cores.last()?;
    let main_cpu = main_core.trailing_zeros();
    let worker_cpu = match mode {
        PinMode::Apart => cores
            .len()
            .checked_sub(2)
            .map(|i| cores[i].trailing_zeros())?,
        PinMode::SameCore => {
            let rest = main_core & (main_core - 1);
            if rest == 0 {
                // このコアには、論理 CPU が 1 つしか無い。
                return None;
            }
            rest.trailing_zeros()
        }
    };
    if !pin_current_thread(main_cpu) {
        return None;
    }
    WORKER_CPU.store(worker_cpu, Ordering::Relaxed);
    Some(Pinned {
        mode,
        main_cpu,
        worker_cpu,
    })
}

/// 圧縮のスレッドの先頭で呼ぶ。固定する先が決まっていれば、そこに固定する。
pub fn pin_worker() {
    let cpu = WORKER_CPU.load(Ordering::Relaxed);
    if cpu != u32::MAX {
        pin_current_thread(cpu);
    }
}

/// 2 つの論理 CPU が、同じコアにあるか。コアの構成が分からなければ `None`。
pub fn same_core(a: u32, b: u32) -> Option<bool> {
    let core = cores().iter().find(|&&mask| bit(mask, a))?;
    Some(bit(*core, b))
}

fn bit(mask: usize, cpu: u32) -> bool {
    cpu < usize::BITS && mask & (1usize << cpu) != 0
}

/// コアごとの、論理 CPU の集合（番号のビットを立てた値）。番号の小さい順。分からなければ空。
fn cores() -> &'static [usize] {
    static CORES: OnceLock<Vec<usize>> = OnceLock::new();
    CORES.get_or_init(|| {
        let mut cores = query_cores();
        cores.sort_unstable();
        cores
    })
}

#[cfg(windows)]
fn query_cores() -> Vec<usize> {
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformation, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
    };
    let size = size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
    let mut bytes = 0u32;
    // SAFETY: 領域を渡さずに呼ぶと、必要なバイト数だけを `bytes` に書いて失敗する。
    unsafe { GetLogicalProcessorInformation(std::ptr::null_mut(), &mut bytes) };
    let count = bytes as usize / size;
    if count == 0 {
        return Vec::new();
    }
    // SAFETY: この構造体は、整数と、整数だけでできた共用体からなる。全部のビットが 0 の値は正しい値である。
    let empty: SYSTEM_LOGICAL_PROCESSOR_INFORMATION = unsafe { std::mem::zeroed() };
    let mut records = vec![empty; count];
    let mut bytes = (count * size) as u32;
    // SAFETY: `records` は、`bytes` バイトの書き込める領域である。
    if unsafe { GetLogicalProcessorInformation(records.as_mut_ptr(), &mut bytes) } == 0 {
        return Vec::new();
    }
    records.truncate(bytes as usize / size);
    records
        .iter()
        .filter(|r| r.Relationship == RelationProcessorCore)
        .map(|r| r.ProcessorMask)
        .collect()
}

#[cfg(not(windows))]
fn query_cores() -> Vec<usize> {
    Vec::new()
}

/// 呼び出したスレッドを、1 つの論理 CPU に固定する。
#[cfg(windows)]
fn pin_current_thread(cpu: u32) -> bool {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
    if cpu >= usize::BITS {
        return false;
    }
    // SAFETY: 自分のスレッドの擬似ハンドルと、1 ビットだけ立てたマスクを渡している。
    unsafe { SetThreadAffinityMask(GetCurrentThread(), 1usize << cpu) != 0 }
}

#[cfg(not(windows))]
fn pin_current_thread(_cpu: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_logical_cpu_is_in_one_core() {
        let cores = cores();
        if cores.is_empty() {
            // コアの構成が分からない環境では、確かめることが無い。
            return;
        }
        let cpus = std::thread::available_parallelism().unwrap().get() as u32;
        let mut seen = 0usize;
        for &mask in cores {
            assert_ne!(mask, 0);
            assert_eq!(seen & mask, 0, "同じ論理 CPU が 2 つのコアにある");
            seen |= mask;
        }
        // このプロセスが使える論理 CPU は、どれかのコアに入っている。
        assert!(seen.count_ones() >= cpus.min(usize::BITS));
        let first = cores[0].trailing_zeros();
        assert_eq!(same_core(first, first), Some(true));
        let other = cores[cores.len() - 1].trailing_zeros();
        assert_eq!(same_core(first, other), Some(cores.len() == 1));
    }
}
