// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! UTC instants and the timestamp spellings used by existing files and clients.

use anyhow::{Context, Result, ensure};
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcDateTime};

pub(crate) fn parse_utc(value: &str) -> Result<UtcDateTime> {
    // `time` accepts any separator here. Keep rejecting malformed timestamps
    // before using them to select a sync direction or filter a log.
    ensure!(
        matches!(value.as_bytes().get(10), Some(b'T' | b't' | b' ')),
        "invalid RFC 3339 date/time separator"
    );
    OffsetDateTime::parse(value, &Rfc3339)?
        .checked_to_utc()
        .context("timestamp outside the supported UTC range")
}

/// Front matter, update logs and Discourse queries use whole seconds.
pub(crate) fn utc_seconds(at: UtcDateTime) -> String {
    let (h, m, s) = at.as_hms();
    format!("{}T{h:02}:{m:02}:{s:02}Z", at.date())
}

/// Preserve the original 0/3/6/9 fractional digits, including trailing zeroes.
/// A generic RFC 3339 formatter would shorten `.120` to `.12`.
fn precise(at: UtcDateTime, separator: char, suffix: &str) -> String {
    use std::fmt::Write;

    let (h, m, s, ns) = at.as_hms_nano();
    let mut out = format!("{}{separator}{h:02}:{m:02}:{s:02}", at.date());
    match ns {
        0 => Ok(()),
        n if n.is_multiple_of(1_000_000) => write!(out, ".{:03}", at.millisecond()),
        n if n.is_multiple_of(1_000) => write!(out, ".{:06}", at.microsecond()),
        _ => write!(out, ".{ns:09}"),
    }
    .expect("writing to a string");
    out.push_str(suffix);
    out
}

pub(crate) fn snapshot_timestamp(at: UtcDateTime) -> String {
    precise(at, 'T', "Z")
}

pub(crate) fn report_timestamp(at: UtcDateTime) -> String {
    precise(at, 'T', "+00:00")
}

pub(crate) fn display_utc(at: UtcDateTime) -> String {
    precise(at, ' ', " UTC")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_utc_spelling_and_fractional_precision() {
        for fraction in ["", ".120", ".123400", ".123456700"] {
            let at = parse_utc(&format!("2024-03-01T00:30:01{fraction}+01:00")).unwrap();
            assert_eq!(utc_seconds(at), "2024-02-29T23:30:01Z");
            assert_eq!(
                snapshot_timestamp(at),
                format!("2024-02-29T23:30:01{fraction}Z")
            );
            assert_eq!(
                report_timestamp(at),
                format!("2024-02-29T23:30:01{fraction}+00:00")
            );
            assert_eq!(
                display_utc(at),
                format!("2024-02-29 23:30:01{fraction} UTC")
            );
        }
    }

    #[test]
    fn rejects_malformed_or_unrepresentable_timestamps() {
        for value in [
            "2026-01-01X12:00:00Z",
            "2026-01-01T12:00:00",
            "9999-12-31T23:00:00-02:00",
        ] {
            assert!(parse_utc(value).is_err(), "{value}");
        }
    }
}
