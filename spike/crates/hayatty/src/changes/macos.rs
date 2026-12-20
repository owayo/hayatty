use super::{Arc, Instant, Path, Request, Shared};
use std::{
    ffi::{CString, c_char, c_void},
    os::unix::ffi::OsStrExt,
};

struct Target {
    shared: Arc<Shared>,
    request: Arc<Request>,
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
unsafe extern "C" fn hayatty_git_changed(context: *mut c_void) {
    // SAFETY: the stream retains this immutable Target until it is released.
    let target = unsafe { &*context.cast::<Target>() };
    if let Ok(mut state) = target.shared.state.lock() {
        state.files_changed(&target.request, Instant::now());
        target.shared.changed.notify_one();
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

pub(super) struct Watch(*mut c_void);
impl Watch {
    pub(super) fn new(path: &Path, shared: &Arc<Shared>, request: &Arc<Request>) -> Option<Self> {
        let dir = CString::new(path.as_os_str().as_bytes()).ok()?;
        let target = Arc::new(Target {
            shared: shared.clone(),
            request: request.clone(),
        });
        let stream = unsafe {
            hayatty_watch_git(dir.as_ptr(), Arc::as_ptr(&target).cast(), retain, release)
        };
        (!stream.is_null()).then_some(stream).map(Self)
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            hayatty_stop_git_watch(self.0);
        }
    }
}
