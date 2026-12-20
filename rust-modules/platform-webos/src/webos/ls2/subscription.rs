//! Generic worker-owned LS2 subscription (`LSCall`), mirroring `ls2::uri`'s single-owner model.
//!
//! **One worker owns the bus handle.** [`Subscription::start`] spawns a thread that registers an
//! anonymous LS2 client on its own glib context, submits one `LSCall`, waits for notifications by
//! pumping that context every [`PUMP_EVERY`], and cancels + unregisters when dropped. The caller
//! never touches the `LSHandle` and `poll()` / `Drop` never block on the bus.
//!
//! Notifications are queued in FIFO order via [`SubscriptionSlot`] (bounded, failing closed on
//! overflow) so transient unsafe output transitions or revocations are never overwritten before
//! `poll()` reads them.
//!
//! If `LSUnregister` is refused by the hub, both the callback context box and the `Registration`
//! are intentionally leaked (matching `ls2::uri`) so no live firmware callback can dereference
//! freed storage.
use super::{
    error_text, g_main_context_iteration, register, LSCall, LSCallCancel, LSError, LSErrorFree,
    LSErrorInit, LSMessageGetPayload, Registration,
};
use crate::webos::sound_watch::{SubFail, SubPoll, SubscriptionSlot};
use std::ffi::{CStr, CString};
use std::os::raw::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const PUMP_EVERY: Duration = Duration::from_millis(5);
const PUMP_ROUNDS: usize = 64;

struct Shared {
    slot: Mutex<SubscriptionSlot>,
    ready: Condvar,
}

struct CallbackCtx {
    shared: Arc<Shared>,
}

/// Handle to a running LS2 subscription. Dropping it asks the worker to cancel and unregister
/// without blocking the caller.
pub struct Subscription {
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
}

impl Subscription {
    /// Start an LS2 subscription for `(uri, payload)` and wait up to `first_reply_budget` for the
    /// initial reply. Blocks the calling thread (worker-only).
    pub fn start(
        uri: &str,
        payload: &str,
        first_reply_budget: Duration,
        #[cfg(feature = "devtriggers")] drop_trigger: Option<&'static str>,
    ) -> Result<(Self, String), SubFail> {
        let _block = plx_base::task::assert_may_block(
            const { &plx_base::task::BlockingLabel::new("LS2 subscription start") },
        );
        let uri_c = CString::new(uri).map_err(|_| SubFail::Setup)?;
        let payload_c = CString::new(payload).map_err(|_| SubFail::Setup)?;
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared {
            slot: Mutex::new(SubscriptionSlot::new()),
            ready: Condvar::new(),
        });
        let worker_stop = Arc::clone(&stop);
        let worker_shared = Arc::clone(&shared);
        let spawned = plx_base::task::spawn("ls2sub", move || {
            run(
                uri_c,
                payload_c,
                worker_stop,
                worker_shared,
                #[cfg(feature = "devtriggers")]
                drop_trigger,
            );
        });
        if spawned.is_none() {
            return Err(SubFail::Disconnected);
        }

        let deadline = Instant::now() + first_reply_budget;
        let initial = {
            let mut guard = shared.slot.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if let Some(res) = guard.initial.take() {
                    break Some(res);
                }
                if guard.closed {
                    break Some(Err(SubFail::Disconnected));
                }
                let now = Instant::now();
                if now >= deadline {
                    break None;
                }
                let (next, _) = shared
                    .ready
                    .wait_timeout(guard, deadline.saturating_duration_since(now))
                    .unwrap_or_else(|p| p.into_inner());
                guard = next;
            }
        };

        match initial {
            Some(Ok(first)) => Ok((Self { stop, shared }, first)),
            Some(Err(err)) => {
                stop.store(true, Ordering::Release);
                Err(err)
            }
            None => {
                stop.store(true, Ordering::Release);
                Err(SubFail::Timeout)
            }
        }
    }

    /// Non-blocking FIFO read of the oldest unseen notification, if any.
    pub fn poll(&self) -> SubPoll {
        self.shared.slot.lock().unwrap_or_else(|p| p.into_inner()).poll()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

extern "C" fn on_message(_handle: *mut c_void, message: *mut c_void, context: *mut c_void) -> bool {
    if context.is_null() || message.is_null() {
        return true;
    }
    // SAFETY: `context` is the worker-owned `CallbackCtx` box, kept alive until after the
    // registration is unregistered (or leaked if unregister fails).
    let ctx = unsafe { &*(context as *const CallbackCtx) };
    let payload = unsafe { LSMessageGetPayload(message) };
    let text = if payload.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(payload) }.to_string_lossy().into_owned()
    };
    let mut guard = ctx.shared.slot.lock().unwrap_or_else(|p| p.into_inner());
    if guard.push_message(text) {
        ctx.shared.ready.notify_all();
    }
    true
}

fn pump(registration: &Registration) {
    for _ in 0..PUMP_ROUNDS {
        if unsafe { g_main_context_iteration(registration.context, 0) } == 0 {
            break;
        }
    }
}

fn finish_with_error(shared: &Shared, err: SubFail) {
    let mut guard = shared.slot.lock().unwrap_or_else(|p| p.into_inner());
    guard.finish_with_error(err);
    shared.ready.notify_all();
}

fn run(
    uri: CString,
    payload: CString,
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
    #[cfg(feature = "devtriggers")] drop_trigger: Option<&'static str>,
) {
    let mut registration = match register() {
        Ok(reg) => reg,
        Err(fail) => {
            plx_base::eventlog::log(&format!("ls2sub: register failed ({fail})"));
            finish_with_error(&shared, SubFail::Setup);
            return;
        }
    };
    let ctx = Box::new(CallbackCtx { shared: Arc::clone(&shared) });
    let mut token: libc::c_ulong = 0;
    let mut error: LSError = unsafe { std::mem::zeroed() };
    unsafe { LSErrorInit(&mut error) };
    let called = unsafe {
        LSCall(
            registration.handle,
            uri.as_ptr(),
            payload.as_ptr(),
            on_message,
            (&*ctx as *const CallbackCtx) as *mut c_void,
            &mut token,
            &mut error,
        )
    };
    if !called {
        let msg = error_text(&error);
        unsafe { LSErrorFree(&mut error) };
        plx_base::eventlog::log(&format!("ls2sub: LSCall failed ({msg})"));
        finish_with_error(&shared, SubFail::Setup);
        if !registration.unregister() {
            std::mem::forget(registration);
        }
        return;
    }

    while !stop.load(Ordering::Acquire) {
        #[cfg(feature = "devtriggers")]
        if drop_trigger.is_some_and(plx_base::devtrig::flag) {
            plx_base::eventlog::log("ls2sub: forced disconnect via devtrigger");
            break;
        }
        pump(&registration);
        if stop.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(PUMP_EVERY);
    }

    if token != 0 {
        let mut cancel_err: LSError = unsafe { std::mem::zeroed() };
        unsafe { LSErrorInit(&mut cancel_err) };
        if !unsafe { LSCallCancel(registration.handle, token, &mut cancel_err) } {
            let msg = error_text(&cancel_err);
            plx_base::eventlog::log(&format!("ls2sub: LSCallCancel failed ({msg})"));
            unsafe { LSErrorFree(&mut cancel_err) };
        }
        pump(&registration);
    }

    let released = registration.unregister();
    if !released {
        plx_base::eventlog::log(
            "ls2sub: LSUnregister failed; leaking registration and callback context",
        );
        std::mem::forget(ctx);
        std::mem::forget(registration);
    }
    finish_with_error(&shared, SubFail::Disconnected);
}
