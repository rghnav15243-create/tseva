//! Optional per-stage timing, switched on with the TSEVA_TIMING environment variable.
//! Totals are summed over all threads (CPU seconds), so they show where the work goes.

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static ON: OnceLock<bool> = OnceLock::new();
static STAGES: Mutex<Vec<(&'static str, f64, u64)>> = Mutex::new(Vec::new());

pub fn enabled() -> bool {
    *ON.get_or_init(|| std::env::var_os("TSEVA_TIMING").is_some())
}

/// Runs `f`, adding its duration to the stage called `name` when timing is on.
pub fn time<T>(name: &'static str, f: impl FnOnce() -> T) -> T {
    if !enabled() {
        return f();
    }
    let t = Instant::now();
    let out = f();
    let secs = t.elapsed().as_secs_f64();
    let mut s = STAGES.lock().unwrap();
    match s.iter_mut().find(|e| e.0 == name) {
        Some(e) => {
            e.1 += secs;
            e.2 += 1;
        }
        None => s.push((name, secs, 1)),
    }
    out
}

/// (stage, total seconds over all threads, number of calls), in the order first used.
pub fn report() -> Vec<(&'static str, f64, u64)> {
    STAGES.lock().unwrap().clone()
}
