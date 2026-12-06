//! Linux foreground application watcher. STUB — emits nothing yet.

use crossbeam_channel::{Receiver, bounded};

pub struct ForegroundAppWatcher {
    rx: Receiver<String>,
}

impl ForegroundAppWatcher {
    pub fn start() -> Self {
        let (_tx, rx) = bounded::<String>(16);
        Self { rx }
    }

    #[inline]
    pub fn receiver(&self) -> &Receiver<String> {
        &self.rx
    }
}
