//! CSV for exports (sizes, largest files): RFC 4180 quoting, UTF-8 with a
//! byte order mark so spreadsheet apps read non-ASCII names correctly.

/// One field, quoted when it holds a comma, quote or line break (or
/// leading/trailing spaces, which some readers would trim).
pub fn field(text: &str) -> String {
    let needs =
        text.contains([',', '"', '\n', '\r']) || text.starts_with(' ') || text.ends_with(' ');
    if needs {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

/// A whole file: header row then rows, CRLF line ends, with a UTF-8 BOM.
pub fn document(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut out = String::from('\u{feff}');
    let line = |cells: &mut dyn Iterator<Item = &str>| {
        cells.map(field).collect::<Vec<_>>().join(",") + "\r\n"
    };
    out.push_str(&line(&mut header.iter().copied()));
    for row in rows {
        out.push_str(&line(&mut row.iter().map(String::as_str)));
    }
    out
}

/// Parses CSV written by [`document`] (or any RFC 4180 text) into rows.
pub fn parse(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            (true, '"') => quoted = false,
            (true, c) => cell.push(c),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut cell)),
            (false, '\r') if chars.peek() == Some(&'\n') => {}
            (false, '\n') => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            (false, c) => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows
}

/// `2024-03-09 14:05:00` (UTC) for unix seconds; empty for 0 (unknown).
pub fn utc_time(secs: i64) -> String {
    if secs == 0 {
        return String::new();
    }
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tricky_paths_round_trip() {
        let rows = vec![
            vec![
                r#"C:\a, "quoted" \b"#.to_owned(),
                "line\nbreak".to_owned(),
                " pad ".to_owned(),
            ],
            vec![
                "Été 2024/plage.jpg".to_owned(),
                String::new(),
                "x".to_owned(),
            ],
        ];
        let text = document(&["path", "note", "other"], &rows);
        assert!(text.starts_with('\u{feff}'));
        assert!(text.contains(r#""C:\a, ""quoted"" \b""#));
        let back = parse(&text);
        assert_eq!(back[0], ["path", "note", "other"]);
        assert_eq!(back[1..], rows[..]);
    }

    #[test]
    fn plain_fields_stay_bare() {
        assert_eq!(field("report.pdf"), "report.pdf");
        assert_eq!(field("a,b"), "\"a,b\"");
    }

    #[test]
    fn times_in_utc() {
        assert_eq!(utc_time(0), "");
        assert_eq!(utc_time(86_400), "1970-01-02 00:00:00");
        assert_eq!(utc_time(1_709_993_100), "2024-03-09 14:05:00");
        assert_eq!(utc_time(951_782_400), "2000-02-29 00:00:00");
    }
}
