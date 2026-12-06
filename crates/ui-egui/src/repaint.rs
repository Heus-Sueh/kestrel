//! Event-driven repaint wakeup signal bridging `kestrel-core` to `egui`.

use std::fmt;
use std::time::Duration;

use kestrel_core::events::RepaintSignal;

/// Wakeup signal that schedules an `egui::Context` repaint when core events arrive.
#[derive(Clone)]
pub struct EguiRepaintSignal {
    ctx: egui::Context,
}

impl EguiRepaintSignal {
    /// Wraps an [`egui::Context`] so background runtime tasks can wake the UI loop.
    #[must_use]
    pub fn new(ctx: egui::Context) -> Self {
        Self { ctx }
    }
}

impl RepaintSignal for EguiRepaintSignal {
    fn request_repaint(&self) {
        self.ctx.request_repaint();
    }

    fn request_repaint_after(&self, delay: Duration) {
        self.ctx.request_repaint_after(delay);
    }
}

impl fmt::Debug for EguiRepaintSignal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EguiRepaintSignal").finish_non_exhaustive()
    }
}
