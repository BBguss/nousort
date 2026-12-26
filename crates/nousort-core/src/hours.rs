//! When nousort may sort by itself: only at chosen times, never in quiet
//! hours, not on battery and not while a program fills the screen. What the
//! user asks for (Tidy up now, Review) never waits.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::calendar::DateTime;
use crate::tr;

const DAY: u32 = 24 * 60;

/// Minutes since midnight, written `HH:MM` (`24:00` = the end of the day).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TimeOfDay(u16);

impl TimeOfDay {
    pub fn new(hour: u32, minute: u32) -> Option<TimeOfDay> {
        let m = hour * 60 + minute;
        (hour <= 24 && minute < 60 && m <= DAY).then_some(TimeOfDay(m as u16))
    }

    fn minutes(self) -> u32 {
        u32::from(self.0)
    }
}

impl fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.0 / 60, self.0 % 60)
    }
}

impl FromStr for TimeOfDay {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let digits = |t: &str| (matches!(t.len(), 1..=2) && t.bytes().all(|b| b.is_ascii_digit())).then(|| t.parse().ok()).flatten();
        s.trim()
            .split_once(':')
            .and_then(|(h, m)| TimeOfDay::new(digits(h)?, digits(m)?))
            .ok_or_else(|| tr!("{s} is not a time; write it like 08:30", "{s} bukan waktu; tulis seperti 08:30"))
    }
}

impl Serialize for TimeOfDay {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for TimeOfDay {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Day {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

/// A span of time on some days. One that ends before it starts goes on past
/// midnight and belongs to the day it starts on; equal times mean all day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    /// Empty = every day.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<Day>,
    pub from: TimeOfDay,
    pub to: TimeOfDay,
}

impl Window {
    fn starts_on(&self, weekday: u32) -> bool {
        self.days.is_empty() || self.days.iter().any(|&d| d as u32 == weekday)
    }

    /// Is `minute` of `weekday` (0 = Monday) in the window?
    fn contains(&self, weekday: u32, minute: u32) -> bool {
        let from = self.from.minutes();
        let len = match (self.to.minutes() + DAY - from) % DAY {
            0 => DAY,
            n => n,
        };
        let within = |m: u32| m >= from && m < from + len;
        (self.starts_on(weekday) && within(minute)) || (self.starts_on((weekday + 6) % 7) && within(minute + DAY))
    }
}

/// The `[settings.schedule]` part of the config; the default never holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    /// Sort only at these times; empty = at any time.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hours: Vec<Window>,
    /// Never sort at these times.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quiet: Vec<Window>,
    /// Wait while the computer runs on battery.
    pub hold_on_battery: bool,
    /// Wait while a program fills the screen (games, films, presentations).
    pub hold_in_fullscreen: bool,
}

/// What the computer is doing now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Env {
    pub on_battery: bool,
    pub fullscreen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldKind {
    OutsideHours,
    QuietHours,
    Battery,
    Fullscreen,
}

/// Why sorting waits now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Hold {
    pub kind: HoldKind,
    /// Minutes until the times allow sorting again; `None` for battery and full
    /// screen, and when no time in the week does.
    pub minutes: Option<u32>,
}

impl Hold {
    pub fn message(&self) -> String {
        match self.kind {
            HoldKind::OutsideHours => tr!("waiting for the sorting hours", "menunggu jam merapikan"),
            HoldKind::QuietHours => tr!("quiet hours", "jam tenang"),
            HoldKind::Battery => tr!("waiting for mains power", "menunggu daya listrik"),
            HoldKind::Fullscreen => tr!("waiting for the full-screen app to close", "menunggu aplikasi layar penuh ditutup"),
        }
    }
}

impl Schedule {
    pub fn is_default(&self) -> bool {
        *self == Schedule::default()
    }

    fn time_hold(&self, weekday: u32, minute: u32) -> Option<HoldKind> {
        let any = |w: &[Window]| w.iter().any(|w| w.contains(weekday, minute));
        if any(&self.quiet) {
            return Some(HoldKind::QuietHours);
        }
        (!self.hours.is_empty() && !any(&self.hours)).then_some(HoldKind::OutsideHours)
    }

    /// Must sorting wait at the local time `now`?
    pub fn hold(&self, now: &DateTime, env: &Env) -> Option<Hold> {
        let (weekday, minute) = (now.weekday(), now.minute_of_day());
        if let Some(kind) = self.time_hold(weekday, minute) {
            // A week and a day covers every combination of windows.
            let open = |ahead: &u32| {
                let m = minute + ahead;
                self.time_hold((weekday + m / DAY) % 7, m % DAY).is_none()
            };
            return Some(Hold { kind, minutes: (1..=8 * DAY).find(open) });
        }
        if self.hold_on_battery && env.on_battery {
            return Some(Hold { kind: HoldKind::Battery, minutes: None });
        }
        (self.hold_in_fullscreen && env.fullscreen).then_some(Hold { kind: HoldKind::Fullscreen, minutes: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(days: &[Day], from: &str, to: &str) -> Window {
        Window { days: days.to_vec(), from: from.parse().unwrap(), to: to.parse().unwrap() }
    }

    /// 2026-12-25 is a Friday.
    fn at(day: u32, hour: u32, minute: u32) -> DateTime {
        DateTime::new(2026, 12, day, hour, minute, 30).unwrap()
    }

    fn kind(s: &Schedule, t: DateTime) -> Option<HoldKind> {
        s.hold(&t, &Env::default()).map(|h| h.kind)
    }

    #[test]
    fn times() {
        for (text, back) in [("8:05", "08:05"), (" 23:59", "23:59"), ("24:00", "24:00"), ("0:00", "00:00")] {
            assert_eq!(text.parse::<TimeOfDay>().unwrap().to_string(), back);
        }
        for bad in ["", "8", "24:01", "25:00", "08:60", "-1:00", "+8:00", "a:b", "008:00"] {
            assert!(bad.parse::<TimeOfDay>().is_err(), "{bad}");
        }
    }

    #[test]
    fn nothing_set_never_holds() {
        let s = Schedule::default();
        assert!(s.is_default());
        assert_eq!(s.hold(&at(25, 3, 0), &Env { on_battery: true, fullscreen: true }), None);
    }

    #[test]
    fn sorting_hours() {
        let s = Schedule { hours: vec![w(&[Day::Mon, Day::Fri], "09:00", "17:00")], ..Schedule::default() };
        assert_eq!(kind(&s, at(25, 9, 0)), None);
        assert_eq!(kind(&s, at(25, 16, 59)), None);
        assert_eq!(kind(&s, at(25, 17, 0)), Some(HoldKind::OutsideHours), "the end is not included");
        assert_eq!(kind(&s, at(26, 12, 0)), Some(HoldKind::OutsideHours), "Saturday");
        assert_eq!(s.hold(&at(25, 8, 45), &Env::default()).unwrap().minutes, Some(15));
        assert_eq!(s.hold(&at(25, 17, 0), &Env::default()).unwrap().minutes, Some(2 * DAY + 16 * 60), "Monday 09:00");
    }

    #[test]
    fn windows_past_midnight_belong_to_their_first_day() {
        let s = Schedule { quiet: vec![w(&[Day::Fri], "22:00", "06:00")], ..Schedule::default() };
        assert_eq!(kind(&s, at(25, 21, 59)), None);
        assert_eq!(kind(&s, at(25, 23, 0)), Some(HoldKind::QuietHours));
        assert_eq!(kind(&s, at(26, 5, 59)), Some(HoldKind::QuietHours), "Saturday morning");
        assert_eq!(kind(&s, at(26, 6, 0)), None);
        assert_eq!(kind(&s, at(25, 5, 0)), None, "Friday morning is Thursday's night");
        assert_eq!(s.hold(&at(25, 23, 0), &Env::default()).unwrap().minutes, Some(7 * 60));
    }

    #[test]
    fn whole_days_and_the_end_of_the_day() {
        let s = Schedule { quiet: vec![w(&[Day::Sat], "00:00", "00:00")], ..Schedule::default() };
        assert_eq!(kind(&s, at(26, 0, 0)), Some(HoldKind::QuietHours));
        assert_eq!(kind(&s, at(26, 23, 59)), Some(HoldKind::QuietHours));
        assert_eq!(kind(&s, at(27, 0, 0)), None);
        let s = Schedule { hours: vec![w(&[], "18:00", "24:00")], ..Schedule::default() };
        assert_eq!(kind(&s, at(25, 23, 59)), None);
        assert_eq!(kind(&s, at(26, 0, 0)), Some(HoldKind::OutsideHours));
    }

    #[test]
    fn quiet_hours_win_and_never_open_is_said() {
        let s = Schedule { hours: vec![w(&[], "08:00", "10:00")], quiet: vec![w(&[], "09:00", "10:00")], ..Schedule::default() };
        assert_eq!(kind(&s, at(25, 9, 30)), Some(HoldKind::QuietHours));
        assert_eq!(s.hold(&at(25, 9, 30), &Env::default()).unwrap().minutes, Some(22 * 60 + 30));
        let never = Schedule { quiet: vec![w(&[], "00:00", "24:00")], ..Schedule::default() };
        assert_eq!(never.hold(&at(25, 9, 30), &Env::default()).unwrap().minutes, None);
    }

    #[test]
    fn battery_and_full_screen() {
        let s = Schedule { hold_on_battery: true, hold_in_fullscreen: true, ..Schedule::default() };
        let hold = |b, f| s.hold(&at(25, 9, 0), &Env { on_battery: b, fullscreen: f }).map(|h| h.kind);
        assert_eq!(hold(false, false), None);
        assert_eq!(hold(true, true), Some(HoldKind::Battery));
        assert_eq!(hold(false, true), Some(HoldKind::Fullscreen));
    }
}
