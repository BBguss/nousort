//! Unix time to the local calendar, through the time zone rules of Windows
//! (daylight saving included).

use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

use crate::core::DateTime;

/// Local date and time of a unix timestamp; UTC when Windows cannot convert it.
pub fn local(unix: i64) -> DateTime {
    let ticks = (unix.saturating_add(11_644_473_600).max(0) as u64).saturating_mul(10_000_000);
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut t) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let ok = unsafe { FileTimeToSystemTime(&ft, &mut utc).is_ok() && SystemTimeToTzSpecificLocalTime(None, &utc, &mut t).is_ok() };
    ok.then(|| {
        DateTime::new(
            i64::from(t.wYear),
            u32::from(t.wMonth),
            u32::from(t.wDay),
            u32::from(t.wHour),
            u32::from(t.wMinute),
            u32::from(t.wSecond),
        )
    })
    .flatten()
    .unwrap_or_else(|| DateTime::utc(unix))
}

/// Now, in unix seconds.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
