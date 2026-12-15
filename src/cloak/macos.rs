//! Physical-controller cloaking on macOS.
//!
//! macOS does not provide a non-exclusive device-hiding filter like Windows' HidHide, and
//! virtual controllers are not available without a DriverKit extension, so cloaking is
//! reported as unavailable on macOS.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CloakError {
    #[error("hiding the physical controller is not supported on macOS")]
    Unsupported,
}

pub struct HidHideManager;

impl HidHideManager {
    pub fn new() -> Self {
        Self
    }

    pub fn is_available() -> bool {
        false
    }

    pub fn sync_cloaked(
        &self,
        enabled: bool,
        _physical_instance_ids: &[String],
    ) -> Result<(), CloakError> {
        if enabled {
            Err(CloakError::Unsupported)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloak_is_unavailable_and_disable_is_noop() {
        let mgr = HidHideManager::new();
        assert!(!HidHideManager::is_available());
        assert!(mgr.sync_cloaked(false, &[]).is_ok());
        assert!(mgr.sync_cloaked(true, &[]).is_err());
    }
}
