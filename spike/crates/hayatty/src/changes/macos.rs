use super::{Arc, AtomicBool, Instant, Ordering, Path, Request, Shared};
use std::{
    ffi::{CString, c_char, c_void},
    os::unix::ffi::OsStrExt,
    sync::atomic::AtomicU64,
    time::Duration,
};

// How long a prompt waits. The kernel holds a write for up to 10 ms before FSEvents
// can number and report it.
pub(super) const SETTLE: Duration = Duration::from_millis(15);
// Under load that takes longer. A notification after this waits like any other.
pub(super) const LATE_LIMIT: Duration = Duration::from_secs(1);

struct Target {
    shared: Arc<Shared>,
    request: std::sync::Mutex<Arc<Request>>,
    dirty: AtomicBool,
    invalid: AtomicBool,
    // The newest event at the time Git last began to read.
    read_from: AtomicU64,
}

// The stream retains its own reference for the lifetime of all callbacks.
unsafe extern "C" fn retain(context: *const c_void) -> *const c_void {
    unsafe {
        Arc::increment_strong_count(context.cast::<Target>());
    }
    context
}

unsafe extern "C" fn release(context: *const c_void) {
    unsafe {
        Arc::decrement_strong_count(context.cast::<Target>());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hayatty_git_changed(context: *mut c_void, latest: u64, invalid: bool) {
    // SAFETY: the stream retains this immutable Target until it is released.
    let target = unsafe { &*context.cast::<Target>() };
    if invalid {
        target.invalid.store(true, Ordering::Release);
    } else if latest <= target.read_from.load(Ordering::Acquire) {
        // FSEvents numbers events in order, so Git began to read after these writes.
        return;
    }
    target.dirty.store(true, Ordering::Release);
    if let Ok(mut state) = target.shared.state.lock()
        && let Ok(request) = target.request.lock()
    {
        let previous = state.due;
        state.files_changed(&request, Instant::now());
        if previous != state.due {
            target.shared.changed.notify_one();
        }
    }
}

unsafe extern "C" {
    fn hayatty_watch_git(
        path: *const c_char,
        context: *const c_void,
        retain: unsafe extern "C" fn(*const c_void) -> *const c_void,
        release: unsafe extern "C" fn(*const c_void),
    ) -> *mut c_void;
    fn hayatty_stop_git_watch(stream: *mut c_void);
    fn FSEventStreamFlushSync(stream: *mut c_void);
    safe fn FSEventsGetCurrentEventId() -> u64;
}

pub(super) struct Watch {
    stream: *mut c_void,
    target: Arc<Target>,
}
impl Watch {
    pub(super) fn new(path: &Path, shared: &Arc<Shared>, request: &Arc<Request>) -> Option<Self> {
        let dir = CString::new(path.as_os_str().as_bytes()).ok()?;
        let target = Arc::new(Target {
            shared: shared.clone(),
            request: std::sync::Mutex::new(request.clone()),
            dirty: AtomicBool::new(false),
            invalid: AtomicBool::new(false),
            read_from: AtomicU64::new(0),
        });
        let stream = unsafe {
            hayatty_watch_git(dir.as_ptr(), Arc::as_ptr(&target).cast(), retain, release)
        };
        if stream.is_null() {
            return None;
        }
        Some(Self { stream, target })
    }

    pub(super) fn retarget(&self, request: &Arc<Request>) -> bool {
        *self.target.request.lock().unwrap() = request.clone();
        // A callback for the old request may already have been discarded by the scheduler.
        !self.target.dirty.load(Ordering::Acquire)
    }

    /// FSEvents reports a watched folder that is moved or replaced.
    pub(super) fn is_on(&self, _: &Path) -> bool {
        true
    }

    /// Also ask for the events that FSEvents still holds back to group them. Their
    /// notification can arrive just after this returns.
    pub(super) fn quiet(&self) -> bool {
        // SAFETY: `new` started the stream, and only `drop` stops it.
        unsafe {
            FSEventStreamFlushSync(self.stream);
        }
        !self.target.invalid.load(Ordering::Acquire)
    }
}

pub(super) fn rearm(watches: &mut Vec<Watch>) {
    watches.retain(|watch| !watch.target.invalid.load(Ordering::Acquire));
    if !watches.is_empty() {
        let latest = FSEventsGetCurrentEventId();
        for watch in watches {
            watch.target.dirty.store(false, Ordering::Release);
            watch.target.read_from.store(latest, Ordering::Release);
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            hayatty_stop_git_watch(self.stream);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::Tracker;

    unsafe extern "C" {
        // FSEvents calls this function.
        fn hayatty_git_events(
            stream: *const c_void,
            context: *mut c_void,
            count: usize,
            paths: *mut c_void,
            flags: *const u32,
            ids: *const u64,
        );
    }

    #[test]
    fn only_events_after_the_last_read_ask_for_another_check() {
        const MUST_SCAN_SUB_DIRS: u32 = 0x01;
        const EVENT_IDS_WRAPPED: u32 = 0x08;
        const ROOT_CHANGED: u32 = 0x20;
        let mut tracker = Tracker::new(Arc::new(|| {}));
        let request = Arc::new(Request {
            path: "/Work".into(),
            diff: false,
        });
        let shared = tracker.shared.clone();
        *tracker.wake.get_mut() = None;
        shared.state.lock().unwrap().target = Some(request.clone());
        let target = Target {
            shared: shared.clone(),
            request: std::sync::Mutex::new(request.clone()),
            dirty: AtomicBool::new(false),
            invalid: AtomicBool::new(false),
            read_from: AtomicU64::new(10),
        };
        let notify = |events: &[(u64, u32)]| {
            let (ids, flags): (Vec<_>, Vec<_>) = events.iter().copied().unzip();
            // SAFETY: the target and both arrays outlive this direct call.
            unsafe {
                hayatty_git_events(
                    std::ptr::null(),
                    (&raw const target).cast_mut().cast(),
                    events.len(),
                    std::ptr::null_mut(),
                    flags.as_ptr(),
                    ids.as_ptr(),
                );
            }
            shared.state.lock().unwrap().due.take().is_some()
        };
        assert!(!notify(&[(9, 0), (10, 0)]));
        assert!(notify(&[(9, 0), (11, 0), (10, 0)]));
        // The numbers of these events do not tell how new the changes are.
        assert!(notify(&[(9, MUST_SCAN_SUB_DIRS), (10, 0)]));
        assert!(notify(&[(1, EVENT_IDS_WRAPPED)]));
        assert!(!target.invalid.load(Ordering::Acquire));
        assert!(notify(&[(0, ROOT_CHANGED)]));
        assert!(target.invalid.load(Ordering::Acquire));

        let before = FSEventsGetCurrentEventId();
        assert!(before > 0);
        let watch = Watch::new(&std::env::temp_dir(), &shared, &request).unwrap();
        let mut watches = vec![watch];
        let next = Arc::new(Request {
            path: "/Work/src".into(),
            diff: false,
        });
        watches[0].target.dirty.store(true, Ordering::Release);
        assert!(!watches[0].retarget(&next));
        assert!(Arc::ptr_eq(
            &watches[0].target.request.lock().unwrap(),
            &next
        ));
        assert!(watches[0].quiet());
        rearm(&mut watches);
        assert!(watches[0].target.read_from.load(Ordering::Acquire) >= before);
        watches[0].target.invalid.store(true, Ordering::Release);
        assert!(!watches[0].quiet());
        rearm(&mut watches);
        assert!(watches.is_empty());
    }
}
