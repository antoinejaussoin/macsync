use chrono::{Datelike, Local, NaiveDateTime, Timelike, Weekday};

/// 5-field cron: minute hour day-of-month month weekday.
/// Weekday: Sunday = 0 (also accepts 7 for Sunday). Empty string = disabled.
#[derive(Debug, Clone, PartialEq)]
pub struct CronExpr {
    minutes: Field,
    hours: Field,
    days: Field,
    months: Field,
    weekdays: Field,
}

#[derive(Debug, Clone, PartialEq)]
enum Field {
    Any,
    Values(Vec<u32>),
}

impl CronExpr {
    pub fn parse(expr: &str) -> Result<Option<Self>, String> {
        let expr = expr.trim();
        if expr.is_empty() {
            return Ok(None);
        }
        let parts: Vec<&str> = expr.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!(
                "cron must have 5 fields (got {}): '{expr}'",
                parts.len()
            ));
        }
        Ok(Some(Self {
            minutes: Field::parse(parts[0], 0, 59)?,
            hours: Field::parse(parts[1], 0, 23)?,
            days: Field::parse(parts[2], 1, 31)?,
            months: Field::parse(parts[3], 1, 12)?,
            weekdays: Field::parse_weekday(parts[4])?,
        }))
    }

    pub fn matches(&self, dt: NaiveDateTime) -> bool {
        let minute = dt.minute();
        let hour = dt.hour();
        let day = dt.day();
        let month = dt.month();
        let weekday = match dt.weekday() {
            Weekday::Sun => 0,
            Weekday::Mon => 1,
            Weekday::Tue => 2,
            Weekday::Wed => 3,
            Weekday::Thu => 4,
            Weekday::Fri => 5,
            Weekday::Sat => 6,
        };
        self.minutes.contains(minute)
            && self.hours.contains(hour)
            && self.months.contains(month)
            && self.days_and_weekdays(day, weekday)
    }

    fn days_and_weekdays(&self, day: u32, weekday: u32) -> bool {
        // Standard cron: if both day-of-month and weekday are restricted, OR them.
        let day_any = matches!(self.days, Field::Any);
        let wd_any = matches!(self.weekdays, Field::Any);
        match (day_any, wd_any) {
            (true, true) => true,
            (true, false) => self.weekdays.contains(weekday),
            (false, true) => self.days.contains(day),
            (false, false) => self.days.contains(day) || self.weekdays.contains(weekday),
        }
    }
}

impl Field {
    fn parse(s: &str, min: u32, max: u32) -> Result<Self, String> {
        if s == "*" {
            return Ok(Field::Any);
        }
        let mut values = Vec::new();
        for part in s.split(',') {
            if let Some((range, step_s)) = part.split_once('/') {
                let step: u32 = step_s
                    .parse()
                    .map_err(|_| format!("invalid step in '{part}'"))?;
                if step == 0 {
                    return Err(format!("step cannot be 0 in '{part}'"));
                }
                let (lo, hi) = if range == "*" {
                    (min, max)
                } else if let Some((a, b)) = range.split_once('-') {
                    (
                        a.parse().map_err(|_| format!("bad range '{part}'"))?,
                        b.parse().map_err(|_| format!("bad range '{part}'"))?,
                    )
                } else {
                    let v: u32 = range.parse().map_err(|_| format!("bad field '{part}'"))?;
                    (v, max)
                };
                let mut v = lo;
                while v <= hi {
                    if v >= min && v <= max {
                        values.push(v);
                    }
                    v += step;
                }
            } else if let Some((a, b)) = part.split_once('-') {
                let lo: u32 = a.parse().map_err(|_| format!("bad range '{part}'"))?;
                let hi: u32 = b.parse().map_err(|_| format!("bad range '{part}'"))?;
                for v in lo..=hi {
                    if v >= min && v <= max {
                        values.push(v);
                    }
                }
            } else {
                let v: u32 = part.parse().map_err(|_| format!("bad field '{part}'"))?;
                if v < min || v > max {
                    return Err(format!("value {v} out of range {min}-{max}"));
                }
                values.push(v);
            }
        }
        values.sort_unstable();
        values.dedup();
        Ok(Field::Values(values))
    }

    fn parse_weekday(s: &str) -> Result<Self, String> {
        // Allow 0-7 where 7 means Sunday.
        let field = Field::parse(s, 0, 7)?;
        Ok(match field {
            Field::Any => Field::Any,
            Field::Values(vs) => {
                let mut mapped: Vec<u32> = vs
                    .into_iter()
                    .map(|v| if v == 7 { 0 } else { v })
                    .collect();
                mapped.sort_unstable();
                mapped.dedup();
                Field::Values(mapped)
            }
        })
    }

    fn contains(&self, v: u32) -> bool {
        match self {
            Field::Any => true,
            Field::Values(vs) => vs.contains(&v),
        }
    }
}

/// Tick every 15 seconds: if wall clock minute changed into a matching slot since last_check,
/// fire once. Catch-up: if machine was down, fire at most one missed run when coming back.
#[derive(Debug, Clone)]
pub struct ScheduleTracker {
    pub last_tick: NaiveDateTime,
}

impl ScheduleTracker {
    pub fn new(now: NaiveDateTime) -> Self {
        Self { last_tick: now }
    }

    /// Returns true if `cron` should fire between `last_tick` (exclusive) and `now` (inclusive),
    /// truncated to minute resolution, with at most one catch-up.
    #[cfg(test)]
    pub fn should_fire(&mut self, cron: &CronExpr, now: NaiveDateTime) -> bool {
        let start = truncate_minute(self.last_tick);
        let end = truncate_minute(now);
        self.last_tick = now;

        if end <= start {
            // Same minute: only fire if we just entered this minute from a previous tick
            // that was already in this minute — skip duplicates within the minute.
            return false;
        }

        // Walk minutes from start+1min through end; fire on first match (catch-up = one run).
        let mut t = start + chrono::Duration::minutes(1);
        while t <= end {
            if cron.matches(t) {
                return true;
            }
            t += chrono::Duration::minutes(1);
        }
        false
    }
}

pub fn truncate_minute(dt: NaiveDateTime) -> NaiveDateTime {
    dt.with_second(0)
        .unwrap()
        .with_nanosecond(0)
        .unwrap()
}

pub fn now_local() -> NaiveDateTime {
    Local::now().naive_local()
}

/// English description of a 5-field cron expression. Empty means manual.
pub fn describe_schedule(expr: &str) -> String {
    let expr = expr.trim();
    if expr.is_empty() {
        return "manual".into();
    }
    match CronExpr::parse(expr) {
        Ok(None) => "manual".into(),
        Err(_) => "invalid schedule".into(),
        Ok(Some(_)) => describe_valid(expr),
    }
}

fn describe_valid(expr: &str) -> String {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    let minute = parts[0];
    let hour = parts[1];
    let days = parts[2];
    let months = parts[3];
    let weekdays = parts[4];

    let time = describe_time(minute, hour);
    let day = describe_days(days, weekdays);
    let month = describe_months(months);

    let mut out = match (day, month) {
        (None, None) => format!("every day {time}"),
        (Some(day), None) => format!("{day} {time}"),
        (None, Some(month)) => format!("every day in {month} {time}"),
        (Some(day), Some(month)) => format!("{day} in {month} {time}"),
    };
    if time == "every minute" && out.starts_with("every day ") {
        out = "every minute".into();
        if let Some(month) = describe_months(months) {
            out = format!("every minute in {month}");
        }
    } else if time.starts_with("every ") && time.ends_with(" minutes") && day_month_open(days, weekdays, months)
    {
        out = time;
    } else if time == "every hour" && day_month_open(days, weekdays, months) {
        out = "every hour".into();
    } else if time.starts_with("every ") && time.ends_with(" hours") && day_month_open(days, weekdays, months)
    {
        out = time;
    }
    out
}

fn day_month_open(days: &str, weekdays: &str, months: &str) -> bool {
    days == "*" && weekdays == "*" && months == "*"
}

fn describe_time(minute: &str, hour: &str) -> String {
    if minute == "*" && hour == "*" {
        return "every minute".into();
    }
    if let Some(step) = star_step(minute) {
        if hour == "*" {
            return every_n(step, "minute");
        }
    }
    if minute == "0" && hour == "*" {
        return "every hour".into();
    }
    if let Some(step) = star_step(hour) {
        if minute == "0" {
            return every_n(step, "hour");
        }
        if let Some(m) = single_value(minute, 0, 59) {
            return format!("{} at {m} minutes past", every_n(step, "hour"));
        }
    }
    if hour == "*" {
        if let Some(m) = single_value(minute, 0, 59) {
            if m == 0 {
                return "every hour".into();
            }
            return format!("every hour at {m} minutes past");
        }
        return format!(
            "every hour at {} minutes past",
            describe_number_list(minute, 0, 59, NumberStyle::Plain)
        );
    }
    if minute == "*" {
        return format!(
            "every minute during {}",
            describe_hours(hour)
        );
    }
    if let (Some(m), Some(h)) = (single_value(minute, 0, 59), single_value(hour, 0, 23)) {
        return format!("at {}", format_clock(h, m));
    }
    format!(
        "at {} past {}",
        describe_number_list(minute, 0, 59, NumberStyle::Minute),
        describe_hours(hour)
    )
}

fn describe_days(days: &str, weekdays: &str) -> Option<String> {
    let day_any = days == "*";
    let wd_any = weekdays == "*";
    match (day_any, wd_any) {
        (true, true) => None,
        (true, false) => Some(describe_weekdays(weekdays)),
        (false, true) => Some(format!(
            "on the {}",
            describe_number_list(days, 1, 31, NumberStyle::Ordinal)
        )),
        (false, false) => Some(format!(
            "on the {} or {}",
            describe_number_list(days, 1, 31, NumberStyle::Ordinal),
            describe_weekdays(weekdays)
        )),
    }
}

fn describe_weekdays(weekdays: &str) -> String {
    let values = weekday_values(weekdays);
    if values == [1, 2, 3, 4, 5] {
        return "every weekday".into();
    }
    if values == [0, 6] {
        return "every weekend".into();
    }
    if values.len() == 1 {
        return format!("every {}", weekday_name(values[0]));
    }
    let names: Vec<String> = values.iter().map(|d| weekday_name(*d).to_string()).collect();
    format!("every {}", join_and(&names))
}

fn describe_months(months: &str) -> Option<String> {
    if months == "*" {
        return None;
    }
    let values = expand_field(months, 1, 12);
    let names: Vec<String> = values.iter().map(|m| month_name(*m).to_string()).collect();
    Some(join_and(&names))
}

fn describe_hours(hour: &str) -> String {
    let values = expand_field(hour, 0, 23);
    if values.len() == 1 {
        return format_clock(values[0], 0)
            .trim_end_matches("am")
            .trim_end_matches("pm")
            .to_string()
            + clock_suffix(values[0]);
    }
    let labels: Vec<String> = values.iter().map(|h| format_clock(*h, 0)).collect();
    join_and(&labels)
}

fn clock_suffix(hour: u32) -> &'static str {
    if hour < 12 {
        "am"
    } else {
        "pm"
    }
}

fn describe_number_list(field: &str, min: u32, max: u32, style: NumberStyle) -> String {
    let values = expand_field(field, min, max);
    let labels: Vec<String> = values
        .iter()
        .map(|v| match style {
            NumberStyle::Plain => v.to_string(),
            NumberStyle::Minute => format!(":{v:02}"),
            NumberStyle::Ordinal => ordinal(*v),
        })
        .collect();
    join_and(&labels)
}

#[derive(Clone, Copy)]
enum NumberStyle {
    Plain,
    Minute,
    Ordinal,
}

fn format_clock(hour: u32, minute: u32) -> String {
    let suffix = clock_suffix(hour);
    let h12 = match hour {
        0 => 12,
        1..=12 => hour,
        _ => hour - 12,
    };
    if minute == 0 {
        format!("{h12}{suffix}")
    } else {
        format!("{h12}:{minute:02}{suffix}")
    }
}

fn every_n(step: u32, unit: &str) -> String {
    if step == 1 {
        format!("every {unit}")
    } else {
        format!("every {step} {unit}s")
    }
}

fn star_step(field: &str) -> Option<u32> {
    let rest = field.strip_prefix("*/")?;
    rest.parse().ok().filter(|n| *n > 0)
}

fn single_value(field: &str, min: u32, max: u32) -> Option<u32> {
    let values = expand_field(field, min, max);
    if values.len() == 1 {
        Some(values[0])
    } else {
        None
    }
}

fn expand_field(field: &str, min: u32, max: u32) -> Vec<u32> {
    match Field::parse(field, min, max) {
        Ok(Field::Any) => (min..=max).collect(),
        Ok(Field::Values(v)) => v,
        Err(_) => Vec::new(),
    }
}

fn weekday_values(field: &str) -> Vec<u32> {
    match Field::parse_weekday(field) {
        Ok(Field::Any) => (0..=6).collect(),
        Ok(Field::Values(v)) => v,
        Err(_) => Vec::new(),
    }
}

fn weekday_name(day: u32) -> &'static str {
    match day {
        0 => "Sunday",
        1 => "Monday",
        2 => "Tuesday",
        3 => "Wednesday",
        4 => "Thursday",
        5 => "Friday",
        6 => "Saturday",
        _ => "day",
    }
}

fn month_name(month: u32) -> &'static str {
    match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "month",
    }
}

fn ordinal(n: u32) -> String {
    let suffix = match n % 100 {
        11..=13 => "th",
        _ => match n % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        },
    };
    format!("{n}{suffix}")
}

fn join_and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        _ => {
            let (last, rest) = items.split_last().unwrap();
            format!("{}, and {last}", rest.join(", "))
        }
    }
}

/// Next matching minute strictly after `from`. Walks at most one year.
pub fn next_after(cron: &CronExpr, from: NaiveDateTime) -> Option<NaiveDateTime> {
    let mut t = truncate_minute(from) + chrono::Duration::minutes(1);
    for _ in 0..(366 * 24 * 60) {
        if cron.matches(t) {
            return Some(t);
        }
        t += chrono::Duration::minutes(1);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn dt(y: i32, m: u32, d: u32, h: u32, min: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(h, min, 0)
            .unwrap()
    }

    #[test]
    fn parse_empty() {
        assert!(CronExpr::parse("").unwrap().is_none());
        assert!(CronExpr::parse("   ").unwrap().is_none());
    }

    #[test]
    fn daily_2am() {
        let c = CronExpr::parse("0 2 * * *").unwrap().unwrap();
        assert!(c.matches(dt(2024, 1, 1, 2, 0)));
        assert!(!c.matches(dt(2024, 1, 1, 2, 1)));
        assert!(!c.matches(dt(2024, 1, 1, 3, 0)));
    }

    #[test]
    fn sunday_morning() {
        // 2024-01-07 is Sunday
        let c = CronExpr::parse("0 4 * * 0").unwrap().unwrap();
        assert!(c.matches(dt(2024, 1, 7, 4, 0)));
        assert!(!c.matches(dt(2024, 1, 8, 4, 0))); // Monday
        let c7 = CronExpr::parse("0 4 * * 7").unwrap().unwrap();
        assert!(c7.matches(dt(2024, 1, 7, 4, 0)));
    }

    #[test]
    fn catch_up_once() {
        let c = CronExpr::parse("0 2 * * *").unwrap().unwrap();
        let mut tracker = ScheduleTracker::new(dt(2024, 1, 1, 1, 0));
        // Jump past 02:00 to 05:00 — should fire once
        assert!(tracker.should_fire(&c, dt(2024, 1, 1, 5, 0)));
        // Same window again with last_tick updated — no second fire without new slot
        assert!(!tracker.should_fire(&c, dt(2024, 1, 1, 5, 0)));
        // Next day 2am
        assert!(tracker.should_fire(&c, dt(2024, 1, 2, 2, 0)));
    }

    #[test]
    fn step_minutes() {
        let c = CronExpr::parse("*/15 * * * *").unwrap().unwrap();
        assert!(c.matches(dt(2024, 1, 1, 0, 0)));
        assert!(c.matches(dt(2024, 1, 1, 0, 15)));
        assert!(!c.matches(dt(2024, 1, 1, 0, 7)));
    }

    #[test]
    fn describe_common_schedules() {
        assert_eq!(describe_schedule(""), "manual");
        assert_eq!(describe_schedule("0 2 * * *"), "every day at 2am");
        assert_eq!(describe_schedule("30 3 * * *"), "every day at 3:30am");
        assert_eq!(describe_schedule("0 4 * * 0"), "every Sunday at 4am");
        assert_eq!(describe_schedule("0 4 * * 7"), "every Sunday at 4am");
        assert_eq!(describe_schedule("0 2 * * 1-5"), "every weekday at 2am");
        assert_eq!(describe_schedule("0 * * * *"), "every hour");
        assert_eq!(describe_schedule("*/15 * * * *"), "every 15 minutes");
        assert_eq!(describe_schedule("0 */4 * * *"), "every 4 hours");
        assert_eq!(describe_schedule("0 2 1 * *"), "on the 1st at 2am");
        assert_eq!(describe_schedule("not a cron"), "invalid schedule");
    }
}
