use super::{Arc, AtomicBool, Instant, Ordering, Path, Request, Shared};
use std::{
    ffi::{CString, c_char, c_void},
    os::unix::ffi::OsStrExt,
};

struct Target {
    shared: Arc<Shared>,
    request: Arc<Request>,
    invalid: AtomicBool,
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
unsafe extern "C" fn hayatty_git_changed(context: *mut c_void, invalid: bool) {
    // SAFETY: the stream retains this immutable Target until it is released.
    let target = unsafe { &*context.cast::<Target>() };
    if invalid {
        target.invalid.store(true, Ordering::Release);
    }
    if let Ok(mut state) = target.shared.state.lock() {
        let previous = state.due;
        state.files_changed(&target.request, Instant::now());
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
            request: request.clone(),
            invalid: AtomicBool::new(false),
        });
        let stream = unsafe {
            hayatty_watch_git(dir.as_ptr(), Arc::as_ptr(&target).cast(), retain, release)
        };
        if stream.is_null() {
            return None;
        }
        Some(Self { stream, target })
    }

    pub(super) fn quiet(&self) -> bool {
        !self.target.invalid.load(Ordering::Acquire)
    }
}

pub(super) fn rearm(watches: &mut Vec<Watch>) {
    watches.retain(Watch::quiet);
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            hayatty_stop_git_watch(self.stream);
        }
    }
}
