//! The fence in front of the composition's raw Starfish seam.
//!
//! While an off-frame `Unload` owns the native object (`PhysicalShared::native_releasing`) the
//! main thread must not reach the object the worker is inside (PLX-NATIVE-1Q): every verb of the
//! Starfish seam is refused. The release itself, which has to reach the real seam, takes the raw
//! seam instead.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::seam::{StarfishSeam, NO_STARFISH};
use plx_play_feed::shared::Shared;

/// The raw seam and the refusing one in front of it.
pub struct SinkFence {
    raw: fn() -> &'static dyn StarfishSeam,
    fence: &'static dyn StarfishSeam,
    shared: Option<&'static Shared>,
    fenced: AtomicBool,
}

impl SinkFence {
    /// `fence` is `&RefusingStarfish(raw)`.
    pub const fn new(raw: fn() -> &'static dyn StarfishSeam, fence: &'static dyn StarfishSeam) -> Self {
        Self {
            raw,
            fence,
            shared: None,
            fenced: AtomicBool::new(false),
        }
    }

    /// Construct a fence bound to a specific [`Shared`] native-releasing state.
    pub const fn for_shared(
        raw: fn() -> &'static dyn StarfishSeam,
        fence: &'static dyn StarfishSeam,
        shared: &'static Shared,
    ) -> Self {
        Self {
            raw,
            fence,
            shared: Some(shared),
            fenced: AtomicBool::new(false),
        }
    }

    /// Construct an unfenced wrapper around `raw` using the inert [`NO_STARFISH`] fallback fence.
    pub const fn new_open(raw: fn() -> &'static dyn StarfishSeam) -> Self {
        Self {
            raw,
            fence: &NO_STARFISH,
            shared: None,
            fenced: AtomicBool::new(false),
        }
    }

    /// Allow main-thread verbs through to the underlying seam.
    pub fn open(&self) {
        self.fenced.store(false, Ordering::Release);
    }

    /// Fence all main-thread verbs behind the refusing seam.
    pub fn fence(&self) {
        self.fenced.store(true, Ordering::Release);
    }

    /// The refusing seam itself.
    pub fn fence_seam(&self) -> &'static dyn StarfishSeam {
        self.fence
    }

    /// The seam a main-thread verb goes through right now: the fence while the bound native
    /// object is being released, the raw seam otherwise.
    pub fn current(&self) -> &'static dyn StarfishSeam {
        if self.fenced.load(Ordering::Acquire) || self.shared.is_some_and(|s| s.native_releasing()) {
            self.fence
        } else {
            (self.raw)()
        }
    }
}
