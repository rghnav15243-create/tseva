//! A local crash report: when TSEVA panics, the message, place and a backtrace are written to
//! `<data>/logs/crash-<time>.txt`. Nothing is sent anywhere.

use std::io::Write;
use std::path::{Path, PathBuf};

pub fn install(data_dir: &Path) {
    let dir: PathBuf = data_dir.join("logs");
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = write_report(&dir, info);
        previous(info);
    }));
}

fn write_report(dir: &Path, info: &std::panic::PanicHookInfo<'_>) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (y, m, d, h, mi, s) = tseva_catalog::reliability::civil(now as i64);
    let thread = std::thread::current();
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".into());
    let place = info.location().map_or("unknown".to_string(), |l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(format!("crash-{y:04}-{m:02}-{d:02} {h:02}{mi:02}{s:02}.txt")))?;
    writeln!(f, "TSEVA {} crashed at {y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC", env!("CARGO_PKG_VERSION"))?;
    writeln!(f, "Thread: {}", thread.name().unwrap_or("unnamed"))?;
    writeln!(f, "Message: {message}")?;
    writeln!(f, "Where: {place}")?;
    writeln!(f, "\n{}", std::backtrace::Backtrace::force_capture())?;
    f.sync_all()
}
