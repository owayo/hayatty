//! What a section of the trial cost this process, and what the rest of the machine used
//! meanwhile. Everything is read before and after the section. Reading at intervals would add
//! load and wakes of its own.
use crate::platform;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(super) use os::{in_front, thread_cpu_ms};

/// CPU time in milliseconds, added up over all the processors.
#[derive(Clone, Copy)]
struct Load {
    busy: f64,
    total: f64,
}

impl Load {
    /// The share of the whole machine that everything but this process used.
    fn others(self, end: Self, own: f64) -> Option<f64> {
        let total = end.total - self.total;
        // The two clocks tick apart, so the difference can fall just below zero.
        (total > 0.).then(|| ((end.busy - self.busy - own) * 100. / total).clamp(0., 100.))
    }
}

pub(super) struct Section {
    load: Option<Load>,
    cpu: f64,
    work: Option<[u64; 2]>,
}

impl Section {
    pub fn begin() -> Option<Self> {
        Some(Self {
            load: os::load(),
            cpu: platform::usage()?.0,
            work: os::work(),
        })
    }

    /// Adds the values to the report of the section. Null means that the system does not tell.
    pub fn end(self, report: &mut Value) -> Option<()> {
        let end = Self::begin()?;
        let others = self
            .load
            .zip(end.load)
            .and_then(|(start, stop)| start.others(stop, end.cpu - self.cpu));
        let work = self.work.zip(end.work);
        report["other_cpu_percent"] = json!(others);
        report["instructions"] = json!(work.map(|(start, stop)| stop[0] - start[0]));
        report["cycles"] = json!(work.map(|(start, stop)| stop[1] - start[1]));
        Some(())
    }
}

/// Read this after the idle section. On macOS it starts `vmmap`, which stops the process.
pub(super) fn memory() -> Value {
    let settle = std::env::var_os("HAYATTY_MEASURE_SETTLE").is_some();
    let start = Instant::now();
    if settle {
        os::settle(|| start.elapsed() < Duration::from_secs(60));
    }
    let seconds = start.elapsed().as_secs_f64();
    // Starting vmmap changes the memory, so read that first.
    let mut report = os::memory();
    #[cfg(target_os = "macos")]
    {
        report["drawables"] = json!(os::drawables());
    }
    if settle {
        report["settle_seconds"] = json!(seconds);
    }
    report
}

#[cfg(windows)]
mod os {
    use super::Load;
    use serde_json::{Value, json};
    use windows_sys::Win32::{
        Foundation::{FILETIME, HANDLE},
        System::Threading::{GetCurrentProcess, GetSystemTimes},
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    };

    pub fn in_front() -> bool {
        let mut pid = 0;
        // SAFETY: a null window leaves pid as it is.
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
        pid == std::process::id()
    }

    pub fn thread_cpu_ms() -> Option<f64> {
        let times = hayatty_pty::current_thread_cpu_times();
        Some((times.kernel_100ns + times.user_100ns) as f64 / 10_000.)
    }

    pub fn load() -> Option<Load> {
        let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
        // SAFETY: each output is writable.
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return None;
        }
        let ms = |t: FILETIME| {
            (((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64) as f64 / 10_000.
        };
        // The kernel time includes the idle time.
        let total = ms(kernel) + ms(user);
        Some(Load {
            busy: total - ms(idle),
            total,
        })
    }

    pub fn work() -> Option<[u64; 2]> {
        None
    }

    pub fn settle(_: impl Fn() -> bool) {}

    /// PROCESS_MEMORY_COUNTERS_EX. Only this feature needs it.
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        size: u32,
        faults: u32,
        peak_working_set: usize,
        working_set: usize,
        quotas: [usize; 4],
        pagefile: usize,
        peak_pagefile: usize,
        private: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(process: HANDLE, counters: *mut Counters, size: u32) -> i32;
    }

    pub fn memory() -> Value {
        let size = size_of::<Counters>() as u32;
        let mut counters = Counters {
            size,
            ..Default::default()
        };
        // SAFETY: the pseudo-handle refers to this process, and size matches the output.
        let read = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
        let counters = (read != 0).then_some(counters);
        json!({
            "working_set_bytes": counters.as_ref().map(|c| c.working_set),
            "private_bytes": counters.as_ref().map(|c| c.private),
        })
    }
}

#[cfg(target_os = "macos")]
mod os {
    use super::Load;
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSRunningApplication;
    use serde_json::{Value, json};
    use std::{
        fs::File,
        io::{self, BufRead, BufReader},
        mem::MaybeUninit,
        process::{Command, Stdio},
        sync::OnceLock,
        thread,
        time::{Duration, Instant},
    };

    pub fn in_front() -> bool {
        autoreleasepool(|_| NSRunningApplication::currentApplication().isActive())
    }

    pub fn thread_cpu_ms() -> Option<f64> {
        let mut time = MaybeUninit::<libc::timespec>::uninit();
        // SAFETY: clock_gettime initializes time on success.
        let time = unsafe {
            if libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, time.as_mut_ptr()) != 0 {
                return None;
            }
            time.assume_init()
        };
        Some(time.tv_sec as f64 * 1000. + time.tv_nsec as f64 / 1e6)
    }

    pub fn load() -> Option<Load> {
        // Each call for the port adds a reference to it.
        static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
        const STATES: usize = libc::CPU_STATE_MAX as usize;
        let (mut processors, mut info, mut len) = (0, std::ptr::null_mut(), 0);
        // SAFETY: on success the kernel maps len integers at info, which this call then owns.
        let ticks = unsafe {
            #[allow(deprecated)]
            let (host, task) = (
                *HOST.get_or_init(|| libc::mach_host_self()),
                libc::mach_task_self(),
            );
            if libc::host_processor_info(
                host,
                libc::PROCESSOR_CPU_LOAD_INFO,
                &mut processors,
                &mut info,
                &mut len,
            ) != 0
            {
                return None;
            }
            let ticks = std::slice::from_raw_parts(info.cast::<u32>(), len as usize).to_vec();
            libc::vm_deallocate(task, info as usize, size_of_val(ticks.as_slice()));
            ticks
        };
        // There are 100 ticks a second.
        let ms = |ticks: u64| ticks as f64 * 10.;
        let total = ticks.iter().map(|&n| u64::from(n)).sum::<u64>();
        let idle = ticks
            .iter()
            .skip(libc::CPU_STATE_IDLE as usize)
            .step_by(STATES)
            .map(|&n| u64::from(n))
            .sum::<u64>();
        Some(Load {
            busy: ms(total - idle),
            total: ms(total),
        })
    }

    fn usage() -> Option<libc::rusage_info_v4> {
        let mut info = MaybeUninit::<libc::rusage_info_v4>::uninit();
        // SAFETY: proc_pid_rusage initializes the version it is asked for on success.
        unsafe {
            (libc::proc_pid_rusage(
                libc::getpid(),
                libc::RUSAGE_INFO_V4,
                info.as_mut_ptr().cast(),
            ) == 0)
                .then(|| info.assume_init())
        }
    }

    /// Instructions and cycles. Virtual machines do not count them.
    pub fn work() -> Option<[u64; 2]> {
        let usage = usage()?;
        (usage.ri_instructions > 0 && usage.ri_cycles > 0)
            .then_some([usage.ri_instructions, usage.ri_cycles])
    }

    /// Wait until Core Animation drops the buffers that it keeps for a while after a paint.
    pub fn settle(more_time: impl Fn() -> bool) {
        while drawables().is_some_and(|count| count > 1) && more_time() {
            thread::sleep(Duration::from_secs(1));
        }
    }

    pub fn memory() -> Value {
        let usage = usage();
        json!({
            "rss_bytes": usage.map(|u| u.ri_resident_size),
            "phys_footprint_bytes": usage.map(|u| u.ri_phys_footprint),
        })
    }

    /// The buffers behind the window. `None` if vmmap cannot tell.
    /// The process only sees unnamed memory, so it cannot count them itself.
    pub fn drawables() -> Option<usize> {
        const REPORT: &str = "vmmap.txt";
        // vmmap stops this process while it works. With a pipe, both could wait forever.
        let mut vmmap = Command::new("/usr/bin/vmmap")
            .args(["-w", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .stdout(File::create(REPORT).ok()?)
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let start = Instant::now();
        let status = loop {
            match vmmap.try_wait() {
                Ok(None) if start.elapsed() < Duration::from_secs(30) => {
                    thread::sleep(Duration::from_millis(50));
                }
                Ok(Some(status)) => break status,
                _ => {
                    let _ = vmmap.kill();
                    let _ = vmmap.wait();
                    return None;
                }
            }
        };
        let count = count(BufReader::new(File::open(REPORT).ok()?)).ok()?;
        // A window on the screen has a buffer. None of them means that the name has changed.
        (status.success() && count > 0).then_some(count)
    }

    /// Count them as `scripts/compare-ghostty.py` does.
    pub(super) fn count(mut report: impl BufRead) -> io::Result<usize> {
        const NAME: &[u8] = b"'CA Whippet Drawable'";
        let (mut line, mut count) = (Vec::new(), 0);
        while report.read_until(b'\n', &mut line)? > 0 {
            count += line.windows(NAME.len()).filter(|w| *w == NAME).count();
            line.clear();
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_load_of_others_leaves_out_this_process() {
        let load = |busy, total| Load { busy, total };
        let start = load(1000., 8000.);
        // Two seconds on eight processors, of which 400 ms were busy.
        let end = load(1400., 24_000.);
        assert_eq!(start.others(end, 240.), Some(1.));
        // The clocks of the two values differ in resolution.
        assert_eq!(start.others(end, 410.), Some(0.));
        assert_eq!(start.others(load(17_000., 24_000.), 0.), Some(100.));
        assert_eq!(start.others(start, 0.), None);
    }

    #[test]
    fn a_busy_thread_counts_for_this_process_only() {
        let start = Section::begin().unwrap();
        let thread = thread_cpu_ms().unwrap();
        let mut report = json!({});
        // Longer than the clocks of either system need to tick.
        let time = Instant::now();
        while time.elapsed() < Duration::from_millis(200) {
            std::hint::black_box(0);
        }
        let (own, load) = (thread_cpu_ms().unwrap() - thread, start.load.unwrap());
        start.end(&mut report).unwrap();
        // The machine that runs the tests may be busy, but it must not run out of time.
        assert!(own > 0. && load.total > load.busy, "{own}");
        let others = report["other_cpu_percent"].as_f64().unwrap();
        assert!((0. ..=100.).contains(&others));
        for name in ["instructions", "cycles"] {
            assert!(report[name].is_null() || report[name].as_u64().unwrap() > 0);
        }
    }

    #[test]
    fn the_memory_of_this_process_is_known() {
        let report = os::memory();
        let names = if cfg!(windows) {
            ["working_set_bytes", "private_bytes"]
        } else {
            ["rss_bytes", "phys_footprint_bytes"]
        };
        for name in names {
            assert!(report[name].as_u64().unwrap() > 1 << 20, "{report}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_named_window_buffers_count() {
        let report = b"IOSurface 11c000000-11caa0000 [ 10.6M] SM=SHM  SurfaceID: 0x1 'CA Whippet Drawable'\n\
            IOSurface 11d000000-11d010000 [   64K] SM=SHM  SurfaceID: 0x2 'glyphs'\n\
            IOSurface 11e000000-11eaa0000 [ 10.6M] SM=SHM  SurfaceID: 0x3 'CA Whippet Drawable'";
        assert_eq!(os::count(&report[..]).unwrap(), 2);
        assert_eq!(os::count(&b"\xff\n"[..]).unwrap(), 0);
    }
}
