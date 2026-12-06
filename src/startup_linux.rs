//! Launch-at-login on Linux. STUB.

pub fn is_run_at_startup_enabled() -> bool {
    false
}

pub fn set_run_at_startup(_enabled: bool) -> Result<(), String> {
    Err("not implemented on Linux yet".to_owned())
}
