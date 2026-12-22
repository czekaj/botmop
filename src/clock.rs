//! What the clock on the wall says, and how long the computer was awake.
use std::mem::MaybeUninit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Local {
    pub year: i32,
    /// From 1.
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}
/// The date and time here, as the system's clock shows them.
pub fn local(at: u64) -> Local {
    let mut tm = MaybeUninit::<libc::tm>::zeroed();
    let seconds = at as libc::time_t;
    // SAFETY: both pointers are valid for the call, and an all-zero `tm` is a
    // valid value that stays when the call fails.
    let tm = unsafe {
        libc::localtime_r(&seconds, tm.as_mut_ptr());
        tm.assume_init()
    };
    Local {
        year: tm.tm_year + 1900,
        month: tm.tm_mon as u8 + 1,
        day: tm.tm_mday as u8,
        hour: tm.tm_hour as u8,
        minute: tm.tm_min as u8,
        second: tm.tm_sec as u8,
    }
}
impl Local {
    /// Such as `24 Dec`.
    pub fn date(&self) -> String {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let month = MONTHS.get(self.month as usize - 1).unwrap_or(&"");
        format!("{} {month}", self.day)
    }
    /// Such as `14:20`.
    pub fn time(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }
}
/// Such as `Today 14:20` or `24 Dec 12:17`.
pub fn when(at: u64, now: u64) -> String {
    let (day, today) = (local(at), local(now));
    let same = (day.year, day.month, day.day) == (today.year, today.month, today.day);
    let date = if same { "Today".into() } else { day.date() };
    format!("{date} {}", day.time())
}
/// The same in the middle of a sentence, such as `14:20 today`.
pub fn since(at: u64, now: u64) -> String {
    match when(at, now).strip_prefix("Today ") {
        Some(time) => format!("{time} today"),
        None => when(at, now),
    }
}
/// When a clock that shows this minute comes next, after `now`.
pub fn next(minute: u8, now: u64) -> u64 {
    let here = local(now);
    let minutes = (60 + u64::from(minute) - u64::from(here.minute)) % 60;
    let start = now - u64::from(here.second);
    let next = start + minutes * 60;
    if next > now { next } else { next + 3600 }
}

/// Seconds the computer was awake since it started. Sleep doesn't count.
pub fn awake() -> u64 {
    #[cfg(target_os = "macos")]
    const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_os = "macos"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the pointer is valid for the call.
    unsafe { libc::clock_gettime(CLOCK, &mut time) };
    time.tv_sec as u64
}
/// How long it was awake after an earlier reading. A restart begins at zero
/// again, so it's at least the time since then.
pub fn awake_since(then: u64, now: u64) -> u64 {
    if now >= then { now - then } else { now }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_next_run_is_the_next_time_a_clock_shows_its_minute() {
        // Some places are half an hour off, so compare with the clock here.
        let now = 1_766_400_000;
        for offset in (0..7200).step_by(37) {
            let now = now + offset;
            for minute in [0, 17, 59] {
                let next = next(minute, now);
                assert!((1..=3600).contains(&(next - now)), "{offset} {minute}");
                let clock = local(next);
                assert_eq!((clock.minute, clock.second), (minute, 0));
            }
        }
    }
    #[test]
    fn dates_read_like_a_calendar() {
        let now = 1_766_400_000;
        let today = when(now, now);
        assert!(today.starts_with("Today ") && today.len() == 11, "{today}");
        let before = when(now - 9 * 86_400, now);
        assert!(before.contains(" Dec "), "{before}");
        assert_eq!(since(now - 9 * 86_400, now), before);
        assert!(since(now, now).ends_with(" today"));
    }
    #[test]
    fn sleep_and_restarts_do_not_add_awake_time() {
        assert_eq!(awake_since(100, 400), 300);
        assert_eq!(awake_since(9000, 400), 400);
        assert!(awake() > 0);
    }
}
