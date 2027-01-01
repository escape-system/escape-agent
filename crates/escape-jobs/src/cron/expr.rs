
impl CronExpr {
    fn parse(expr: &str) -> Result<Self, JobError> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        let (second, offset) = match fields.len() {
            5 => (0_u8, 0_usize),
            6 => {
                let seconds = parse_field(fields[0], 0, 59, false)?;
                if seconds.len() != 1 {
                    return Err(JobError::InvalidSchedule(format!(
                        "sub-minute cron is not supported; seconds field must be a single fixed value in `{expr}`"
                    )));
                }
                (seconds[0], 1_usize)
            }
            _ => {
                return Err(JobError::InvalidSchedule(format!(
                    "cron must have 5 or 6 fields, got `{expr}`"
                )));
            }
        };
        let minutes = parse_field(fields[offset], 0, 59, false)?;
        let hours = parse_field(fields[offset + 1], 0, 23, false)?;
        let days = parse_field(fields[offset + 2], 1, 31, false)?;
        let months = parse_field(fields[offset + 3], 1, 12, false)?;
        let weekdays = parse_field(fields[offset + 4], 0, 7, true)?;
        Ok(Self {
            second,
            minutes,
            hours,
            days,
            months,
            weekdays,
            dom_wildcard: fields[offset + 2] == "*",
            dow_wildcard: fields[offset + 4] == "*",
        })
    }

    fn matches_day(&self, month: u8, day: u8, weekday: u8) -> bool {
        if !self.months.contains(&month) {
            return false;
        }
        let day_match = self.days.contains(&day);
        let weekday_match = self.weekdays.contains(&weekday);
        match (self.dom_wildcard, self.dow_wildcard) {
            (true, true) => true,
            (true, false) => weekday_match,
            (false, true) => day_match,
            (false, false) => day_match || weekday_match,
        }
    }
}

fn parse_field(field: &str, min: u8, max: u8, allow_seven: bool) -> Result<Vec<u8>, JobError> {
    let mut set = vec![false; usize::from(max) + 1];
    for part in field.split(',') {
        let (range_part, step) = if let Some((left, step_str)) = part.split_once('/') {
            let step: u8 =
                step_str.parse().ok().filter(|&v| v > 0).ok_or_else(|| {
                    JobError::InvalidSchedule(format!("invalid cron step `{part}`"))
                })?;
            (left, step)
        } else {
            (part, 1)
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            (parse_cron_num(a, min, max)?, parse_cron_num(b, min, max)?)
        } else {
            let single = parse_cron_num(range_part, min, max)?;
            (single, if step > 1 { max } else { single })
        };
        if start > end {
            return Err(JobError::InvalidSchedule(format!(
                "invalid cron range `{part}`"
            )));
        }
        let mut val = start;
        while val <= end {
            let mapped = if allow_seven && val == 7 { 0 } else { val };
            set[usize::from(mapped)] = true;
            val = val.saturating_add(step);
            if step == 0 || val > end {
                break;
            }
        }
    }
    let out: Vec<u8> = set
        .iter()
        .enumerate()
        .filter_map(|(i, &hit)| hit.then_some(u8::try_from(i).ok()?))
        .collect();
    if out.is_empty() {
        return Err(JobError::InvalidSchedule(format!(
            "empty cron field `{field}`"
        )));
    }
    Ok(out)
}

fn parse_cron_num(text: &str, min: u8, max: u8) -> Result<u8, JobError> {
    let num: u8 = text
        .parse()
        .map_err(|_| JobError::InvalidSchedule(format!("invalid cron token `{text}`")))?;
    if num < min || num > max {
        return Err(JobError::InvalidSchedule(format!(
            "cron value `{num}` out of range {min}..={max}"
        )));
    }
    Ok(num)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts_ms(iso: &str) -> i64 {
        iso.parse::<Timestamp>()
            .expect("valid test timestamp")
            .as_millisecond()
    }

    #[test]
    fn cron_next_tick_and_timezone_offset() {
        // 2026-01-01T00:00:00Z = 1767225600000 ms
        let now = 1_767_225_600_000_i64;
        let spec = JobScheduleSpec {
            cron: Some("30 2 * * *".to_owned()),
            tz: Some("+02:00".to_owned()),
            ..Default::default()
        };
        let due = initial_due_ms(&spec, now).expect("valid cron");
        // 02:30 at +02:00 = 00:30 UTC
        assert_eq!(due, now + 30 * 60_000);
    }

    #[test]
    fn repeating_every_preserves_phase_and_max_runs() {
        let spec = JobScheduleSpec {
            every_ms: Some(10_000),
            max_runs: Some(2),
            ..Default::default()
        };
        let first = initial_due_ms(&spec, 1_000).expect("first");
        assert_eq!(first, 11_000);
        let second = next_due_after(&spec, 25_000, first, 1).expect("second");
        // Missed slot at 21_000 advances in phase to 31_000.
        assert_eq!(second, Some(31_000));
        let done = next_due_after(&spec, 31_000, 31_000, 2).expect("done");
        assert_eq!(done, None);
    }

    #[test]
    fn resolve_timezone_handles_utc_offsets_iana_and_invalid() {
        assert_eq!(resolve_timezone(Some("utc")).expect("utc"), "UTC");
        assert_eq!(resolve_timezone(Some("Z")).expect("z"), "UTC");
        assert_eq!(resolve_timezone(Some("+02:00")).expect("+02:00"), "+02:00");
        assert_eq!(resolve_timezone(Some("-5:30")).expect("-5:30"), "-05:30");
        assert_eq!(
            resolve_timezone(Some("Europe/Istanbul")).expect("istanbul"),
            "Europe/Istanbul"
        );
        assert_eq!(
            resolve_timezone(Some("America/New_York")).expect("ny"),
            "America/New_York"
        );
        let fallback = resolve_timezone(None).expect("system tz");
        assert!(!fallback.is_empty());
        assert!(resolve_timezone(Some("Mars/Olympus_Mons")).is_err());
        assert!(resolve_timezone(Some("+24:00")).is_err());
        assert!(resolve_timezone(Some("+02:60")).is_err());
        assert!(resolve_timezone(Some("+ab:00")).is_err());
        assert!(resolve_timezone(Some("+-1:00")).is_err());
    }

    #[test]
    fn parse_duration_ms_valid_invalid_zero_and_overflow() {
        assert_eq!(parse_duration_ms("500 ms").expect("ms"), 500);
        assert_eq!(parse_duration_ms("15s").expect("15s"), 15_000);
        assert_eq!(parse_duration_ms("90 seconds").expect("90s"), 90_000);
        assert_eq!(parse_duration_ms("5 MINUTES").expect("5m"), 300_000);
        assert_eq!(parse_duration_ms("2h").expect("2h"), 7_200_000);
        assert_eq!(parse_duration_ms("2 hours").expect("2 hours"), 7_200_000);
        assert_eq!(parse_duration_ms("1 day").expect("1d"), 86_400_000);
        assert_eq!(parse_duration_ms("1d").expect("1d"), 86_400_000);
        assert_eq!(parse_duration_ms("1w").expect("1w"), 604_800_000);
        assert_eq!(parse_duration_ms(" 1h  30m ").expect("compound"), 5_400_000);
        assert_eq!(parse_duration_ms("1h30m").expect("adjacent"), 5_400_000);

        for bad in [
            "",
            "   ",
            "0s",
            "0 ms",
            "-5m",
            "10",
            "abc",
            "5 lightyears",
            "99999999999999999999999999999999999999999d",
            "18446744073709551615s",
        ] {
            assert!(
                parse_duration_ms(bad).is_err(),
                "expected error for `{bad}`"
            );
        }
    }

    #[test]
    fn parse_automation_time_ms_relative_epoch_iso_and_dst_wall_clock() {
        let now = ts_ms("2026-12-20T12:00:00Z");

        assert_eq!(
            parse_automation_time_ms("in 20 minutes", "UTC", now).expect("in 20m"),
            now + 20 * 60_000
        );
        assert_eq!(
            parse_automation_time_ms("IN  1 hour", "America/New_York", now).expect("IN 1h"),
            now + 3_600_000
        );
        assert_eq!(
            parse_automation_time_ms(&now.to_string(), "UTC", 0).expect("epoch ms"),
            now
        );
        assert_eq!(
            parse_automation_time_ms("2026-12-20T15:00:00Z", "UTC", now).expect("rfc3339 Z"),
            ts_ms("2026-12-20T15:00:00Z")
        );
        assert_eq!(
            parse_automation_time_ms("2026-12-20T15:00:00+03:00", "UTC", now)
                .expect("rfc3339 offset"),
            ts_ms("2026-12-20T12:00:00Z")
        );
        // America/New_York winter (EST, UTC-5)
        assert_eq!(
            parse_automation_time_ms("2026-12-20T09:00", "America/New_York", now).expect("ny est"),
            ts_ms("2026-12-20T14:00:00Z")
        );
        assert_eq!(
            parse_automation_time_ms("2026-12-20 09:00:00", "America/New_York", now)
                .expect("ny est space"),
            ts_ms("2026-12-20T14:00:00Z")
        );
        // America/New_York summer (EDT, UTC-4)
        assert_eq!(
            parse_automation_time_ms("2026-07-15T09:00", "America/New_York", now).expect("ny edt"),
            ts_ms("2026-07-15T13:00:00Z")
        );
        // Spring-forward gap (2026-03-08 02:30 does not exist in America/New_York -> 03:30 EDT = 07:30Z)
        assert_eq!(
            parse_automation_time_ms("2026-03-08T02:30", "America/New_York", now)
                .expect("ny spring gap"),
            ts_ms("2026-03-08T07:30:00Z")
        );
        // Fall-back fold (2026-11-01 01:30 occurs twice -> compatible picks earlier EDT = 05:30Z)
        assert_eq!(
            parse_automation_time_ms("2026-11-01T01:30", "America/New_York", now)
                .expect("ny fall fold"),
            ts_ms("2026-11-01T05:30:00Z")
        );

        assert!(parse_automation_time_ms("", "UTC", now).is_err());
        assert!(parse_automation_time_ms("in 0s", "UTC", now).is_err());
        assert!(parse_automation_time_ms("not-a-time", "UTC", now).is_err());
        assert!(parse_automation_time_ms("2026-12-20T09:00", "Invalid/Zone", now).is_err());
    }

    #[test]
    fn next_cron_after_tz_handles_utc_offset_iana_and_dst() {
        // UTC
        assert_eq!(
            next_cron_after_tz("0 9 * * *", "UTC", ts_ms("2026-12-20T08:59:59Z")).expect("utc"),
            ts_ms("2026-12-20T09:00:00Z")
        );
        // Fixed offset +02:00
        assert_eq!(
            next_cron_after_tz("30 2 * * *", "+02:00", ts_ms("2026-01-01T00:00:00Z"))
                .expect("offset"),
            ts_ms("2026-01-01T00:30:00Z")
        );
        // Europe/Istanbul (UTC+3 year-round): 09:00 local = 06:00Z
        assert_eq!(
            next_cron_after_tz(
                "0 9 * * *",
                "Europe/Istanbul",
                ts_ms("2026-12-20T05:59:00Z")
            )
            .expect("istanbul"),
            ts_ms("2026-12-20T06:00:00Z")
        );
        // America/New_York spring-forward (2026-03-08 02:00 EST -> 03:00 EDT):
        // 02:30 does not exist on 2026-03-08, so it skips to 2026-03-09 02:30 EDT (06:30Z).
        assert_eq!(
            next_cron_after_tz(
                "30 2 * * *",
                "America/New_York",
                ts_ms("2026-03-08T06:00:00Z")
            )
            .expect("spring forward skip"),
            ts_ms("2026-03-09T06:30:00Z")
        );
        // Minute-by-minute across spring-forward gap jumps from 01:59 EST (06:59Z) to 03:00 EDT (07:00Z).
        assert_eq!(
            next_cron_after_tz(
                "* * * * *",
                "America/New_York",
                ts_ms("2026-03-08T06:59:00Z")
            )
            .expect("spring forward minute jump"),
            ts_ms("2026-03-08T07:00:00Z")
        );
        // America/New_York fall-back (2026-11-01 01:00..01:59 occurs twice):
        // Before fold: picks first 01:30 EDT (05:30Z).
        let first = next_cron_after_tz(
            "30 1 * * *",
            "America/New_York",
            ts_ms("2026-11-01T04:59:00Z"),
        )
        .expect("fall back first");
        assert_eq!(first, ts_ms("2026-11-01T05:30:00Z"));
        // After firing at first 01:30 EDT: advances strictly forward to 2026-11-02 01:30 EST (06:30Z) without looping.
        let second =
            next_cron_after_tz("30 1 * * *", "America/New_York", first).expect("fall back second");
        assert_eq!(second, ts_ms("2026-11-02T06:30:00Z"));
        // Starting inside the repeated second 01:xx EST hour also advances strictly forward without looping.
        let from_second_hour = next_cron_after_tz(
            "30 1 * * *",
            "America/New_York",
            ts_ms("2026-11-01T06:10:00Z"),
        )
        .expect("from second fall-back hour");
        assert_eq!(from_second_hour, ts_ms("2026-11-02T06:30:00Z"));
    }

    #[test]
    fn cron_six_field_accepts_single_second_and_rejects_sub_minute() {
        validate_cron_expr("0 30 9 * * *").expect("fixed 0s");
        validate_cron_expr("45 30 9 * * *").expect("fixed 45s");
        assert_eq!(
            next_cron_after_tz("45 30 9 * * *", "UTC", ts_ms("2026-12-20T09:30:00Z"))
                .expect("same minute later second"),
            ts_ms("2026-12-20T09:30:45Z")
        );
        assert_eq!(
            next_cron_after_tz("45 30 9 * * *", "UTC", ts_ms("2026-12-20T09:30:45Z"))
                .expect("exact match advances"),
            ts_ms("2026-12-21T09:30:45Z")
        );

        for bad in [
            "* 30 9 * * *",
            "*/15 30 9 * * *",
            "0,30 30 9 * * *",
            "0-10 30 9 * * *",
            "0 0 30 9 * * *",
            "0 9 * *",
        ] {
            assert!(
                validate_cron_expr(bad).is_err(),
                "expected error for `{bad}`"
            );
        }
    }

    #[test]
    fn next_every_due_ms_preserves_phase() {
        assert_eq!(next_every_due_ms(1_000, 10_000, 1_000), 11_000);
        assert_eq!(next_every_due_ms(1_000, 10_000, 5_000), 11_000);
        assert_eq!(next_every_due_ms(1_000, 10_000, 11_000), 21_000);
        assert_eq!(next_every_due_ms(1_000, 10_000, 25_000), 31_000);
        assert_eq!(next_every_due_ms(10_000, 10_000, 5_000), 20_000);
        assert_eq!(next_every_due_ms(10_000, 0, 50_000), 10_000);
    }

    #[test]
    fn format_iso_in_tz_formats_utc_offsets_and_dst() {
        let winter = ts_ms("2026-12-20T14:00:00Z");
        let summer = ts_ms("2026-07-15T13:00:00Z");
        assert_eq!(format_iso_in_tz(winter, "UTC"), "2026-12-20T14:00:00Z");
        assert_eq!(
            format_iso_in_tz(winter + 250, "UTC"),
            "2026-12-20T14:00:00.250Z"
        );
        assert_eq!(
            format_iso_in_tz(winter, "Europe/Istanbul"),
            "2026-12-20T17:00:00+03:00"
        );
        assert_eq!(
            format_iso_in_tz(winter, "America/New_York"),
            "2026-12-20T09:00:00-05:00"
        );
        assert_eq!(
            format_iso_in_tz(summer, "America/New_York"),
            "2026-07-15T09:00:00-04:00"
        );
        assert_eq!(
            format_iso_in_tz(winter, "+05:30"),
            "2026-12-20T19:30:00+05:30"
        );
    }
}
