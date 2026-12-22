//! Human-readable rendering for client-mode output.

use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

/// One row of the `devices` table.
pub struct DeviceRow {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub state: String,
    pub paired_at: Option<String>,
}

/// One plugin's switch for one device: its name, whether it is on, and
/// where that answer comes from (device, config or default).
pub struct PluginSwitchRow {
    pub name: String,
    pub enabled: bool,
    pub source: String,
}

/// One plugin switch as one line — `NAME  ON/OFF  SOURCE` — the same line
/// for a device's whole list and for the single row a change answers with.
pub fn render_plugin_switch_row(row: &PluginSwitchRow) -> String {
    let state = if row.enabled { "ON" } else { "OFF" };
    format!("{}  {}  {}\n", row.name, state, row.source)
}

/// Device IDs are 32+ chars of wire-safe ASCII; the first 8 are plenty for
/// telling devices apart in a terminal. `chars().take()` keeps this safe
/// even for off-spec input.
pub fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

/// "2026-07-30T12:34:56.789Z", as the daemon writes it, as the time here;
/// anything that is no such time passes through unchanged.
pub fn format_timestamp(rfc3339: &str) -> String {
    timestamp_in(rfc3339, jiff::tz::TimeZone::system())
}

fn timestamp_in(rfc3339: &str, zone: jiff::tz::TimeZone) -> String {
    match rfc3339.parse::<jiff::Timestamp>() {
        Ok(date) => time_in(date, zone),
        Err(_) => rfc3339.to_string(),
    }
}

fn time_in(date: jiff::Timestamp, zone: jiff::tz::TimeZone) -> String {
    let local = date.to_zoned_datetime(zone);
    local.strftime("%Y-%m-%d %H:%M").to_string()
}

/// Seconds -> compact uptime ("2d 3h", "3h 4m", "5m 6s", "42s").
pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let minutes = (secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {}s", secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// Text another device or program chose, on one line and without what would
/// command the terminal.
pub fn one_line(text: &str) -> String {
    text.replace(char::is_control, "\u{fffd}")
}

/// The same with its lines kept, those after the first set in.
pub fn lines(text: &str) -> String {
    let lines = text.lines().map(one_line);
    lines.collect::<Vec<_>>().join("\n    ")
}

/// Milliseconds since the epoch as the time here.
pub fn local_time(ms: i64) -> String {
    let date = jiff::Timestamp::from_millisecond(ms).unwrap_or_default();
    time_in(date, jiff::tz::TimeZone::system())
}

/// Maximum width of the NAME column, in characters, before truncation.
const MAX_NAME_WIDTH: usize = 30;

/// A fingerprint in pairs, as KDE Connect shows it.
pub fn fingerprint(hex: &str) -> String {
    let pairs: Vec<String> = hex
        .as_bytes()
        .chunks(2)
        .map(|pair| String::from_utf8_lossy(pair).into_owned())
        .collect();
    pairs.join(":")
}

/// Aligned table: ID (short), NAME, TYPE, STATE, PAIRED AT.
pub fn render_devices_table(rows: &[DeviceRow]) -> String {
    if rows.is_empty() {
        return format!("{}\n", tr!("No devices known."));
    }

    let headers = [
        tr!("ID"),
        tr!("NAME"),
        tr!("TYPE"),
        tr!("STATE"),
        tr!("PAIRED AT"),
    ];
    let cells: Vec<[String; 5]> = rows
        .iter()
        .map(|r| {
            [
                short_id(&r.id),
                truncate(&one_line(&r.name), MAX_NAME_WIDTH),
                in_words(&r.device_type).to_string(),
                in_words(&r.state).to_string(),
                r.paired_at
                    .as_deref()
                    .map(format_timestamp)
                    .unwrap_or_else(|| "-".to_string()),
            ]
        })
        .collect();

    let mut widths = [0usize; 5];
    for (i, header) in headers.iter().enumerate() {
        widths[i] = width(header).max(cells.iter().map(|c| width(&c[i])).max().unwrap_or(0));
    }

    let mut out = String::new();
    render_row(&mut out, &headers.map(str::to_string), &widths);
    for row in &cells {
        render_row(&mut out, row, &widths);
    }
    out
}

fn render_row(out: &mut String, cells: &[String; 5], widths: &[usize; 5]) {
    let [id, name, device_type, state, paired_at] = cells;
    for (cell, width) in [id, name, device_type, state].into_iter().zip(widths) {
        out.push_str(&padded(cell, width + 2));
    }
    out.push_str(paired_at);
    out.push('\n');
}

/// A device's type or state as the web page says it. One this version does
/// not know stays as the daemon sent it.
fn in_words(value: &str) -> &str {
    match value {
        "desktop" => tr!("Desktop"),
        "laptop" => tr!("Laptop"),
        "phone" => tr!("Phone"),
        "tablet" => tr!("Tablet"),
        "tv" => tr!("TV"),
        "unknown" => tr!("Unknown"),
        "discovered" => tr!("Discovered"),
        "pairing" => tr!("Pairing"),
        "paired" => tr!("Paired"),
        "connected" => tr!("Connected"),
        "disconnected" => tr!("Disconnected"),
        other => other,
    }
}

/// The columns a text takes in a terminal: two for a Chinese, Japanese or
/// Korean character, which `{:<n}` counts as one.
pub fn width(text: &str) -> usize {
    text.width()
}

/// The text with spaces after it, to that many columns.
pub fn padded(text: &str, columns: usize) -> String {
    format!("{text}{}", " ".repeat(columns.saturating_sub(width(text))))
}

/// The text in at most that many characters. A letter goes with its accents,
/// and a picture made of several (joined by U+200D) goes whole.
fn truncate(value: &str, max: usize) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= max {
        return value.to_string();
    }
    let mut end = max.saturating_sub(1);
    while end > 0 && (chars[end].width() == Some(0) || chars[end - 1] == '\u{200d}') {
        end -= 1;
    }
    let cut: String = chars[..end].iter().collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]
    use super::*;

    #[test]
    fn test_short_id() {
        assert_eq!(short_id("0123456789abcdef0123456789abcdef"), "01234567");
        assert_eq!(short_id("short"), "short");
        assert_eq!(short_id(""), "");
    }

    /// The daemon keeps UTC. Five hours behind it, what was paired in the
    /// evening was not paired the day after.
    #[test]
    fn test_format_timestamp_is_the_time_here() {
        let zone = jiff::tz::TimeZone::fixed(jiff::tz::offset(-5));
        for (given, shown) in [
            ("2026-07-30T01:34:56.789Z", "2026-07-29 20:34"),
            ("2026-07-30T01:34:56+00:00", "2026-07-29 20:34"),
            ("not-a-date", "not-a-date"),
            ("", ""),
        ] {
            assert_eq!(timestamp_in(given, zone.clone()), shown);
        }
        assert_eq!(format_timestamp("1970-01-01T00:00:01Z"), local_time(1_000));
    }

    #[test]
    fn test_format_uptime() {
        assert_eq!(format_uptime(0), "0s");
        assert_eq!(format_uptime(42), "42s");
        assert_eq!(format_uptime(90), "1m 30s");
        assert_eq!(format_uptime(3_900), "1h 5m");
        assert_eq!(format_uptime(200_000), "2d 7h");
    }

    #[test]
    fn test_render_devices_table_empty() {
        assert_eq!(render_devices_table(&[]), "No devices known.\n");
    }

    #[test]
    fn test_render_devices_table_alignment() {
        let rows = vec![
            DeviceRow {
                id: "0123456789abcdef0123456789abcdef".to_string(),
                name: "Pixel\n8".to_string(),
                device_type: "phone".to_string(),
                state: "connected".to_string(),
                paired_at: Some("2026-07-30T12:34:56Z".to_string()),
            },
            DeviceRow {
                id: "ab12cd34ef56".to_string(),
                name: "Work Laptop With A Very Long Name Indeed".to_string(),
                device_type: "laptop".to_string(),
                state: "disconnected".to_string(),
                paired_at: None,
            },
        ];

        let table = render_devices_table(&rows);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 3, "header + 2 rows:\n{table}");

        let header = lines[0];
        assert!(header.starts_with("ID"));
        assert!(header.contains("NAME"));
        assert!(header.contains("TYPE"));
        assert!(header.contains("STATE"));
        assert!(header.contains("PAIRED AT"));

        // Columns line up: both rows' NAME cells start at the header offset.
        let name_col = header.find("NAME").expect("header column");
        assert!(
            lines[1][name_col..].starts_with("Pixel\u{fffd}8"),
            "one line"
        );
        assert!(lines[2][name_col..].starts_with("Work Laptop"));
        assert!(lines[1].contains("01234567"));
        let paired = format_timestamp("2026-07-30T12:34:56Z");
        assert!(lines[1].ends_with(&paired), "{}", lines[1]);
        assert_eq!(
            lines[2].len(),
            lines[2].trim_end().len(),
            "last column unpadded"
        );
        assert!(lines[2].contains("ab12cd34"));
        assert!(lines[2].ends_with('-'), "unpaired shows '-': {}", lines[2]);
        assert!(lines[2].contains('…'), "long name truncated: {}", lines[2]);
    }

    /// A plugin switch prints as one line: the plugin's name, `ON` or
    /// `OFF`, and where that answer comes from, two spaces apart.
    #[test]
    fn test_render_plugin_switch_row() {
        let on = PluginSwitchRow {
            name: "battery".to_string(),
            enabled: true,
            source: "default".to_string(),
        };
        assert_eq!(render_plugin_switch_row(&on), "battery  ON  default\n");

        let off = PluginSwitchRow {
            name: "screensaver-inhibit".to_string(),
            enabled: false,
            source: "device".to_string(),
        };
        assert_eq!(
            render_plugin_switch_row(&off),
            "screensaver-inhibit  OFF  device\n"
        );
    }

    /// Characters count, not their bytes: a name in another script has as
    /// much room as an English one.
    /// A Chinese, Japanese or Korean character takes two columns, and an
    /// accent written as its own character takes none.
    #[test]
    fn test_render_devices_table_lines_up_names_of_any_width() {
        let row = |name: &str| DeviceRow {
            id: "0123456789abcdef".to_string(),
            name: name.to_string(),
            device_type: "phone".to_string(),
            state: "connected".to_string(),
            paired_at: None,
        };
        let names = ["我的手机", "Pixel 8", "내 휴대폰", "Rene\u{301}", "📱 A15"];
        let table = render_devices_table(&names.map(row));
        let columns: Vec<usize> = table
            .lines()
            .skip(1)
            .map(|line| line[..line.find("Phone").unwrap()].width())
            .collect();
        assert_eq!(columns, [columns[0]; 5], "{table}");
        // The ID, the longest name, and two spaces after each.
        assert_eq!(columns[0], 8 + 2 + 9 + 2, "{table}");
    }

    #[test]
    fn test_every_type_and_state_has_its_word() {
        use crate::device::types::{DeviceState, DeviceType};
        let sent = |value: serde_json::Value| value.as_str().unwrap().to_string();
        let types = [
            DeviceType::Desktop,
            DeviceType::Laptop,
            DeviceType::Phone,
            DeviceType::Tablet,
            DeviceType::Tv,
            DeviceType::Unknown,
        ]
        .map(|t| sent(serde_json::to_value(t).unwrap()));
        let states = [
            DeviceState::Discovered,
            DeviceState::Pairing,
            DeviceState::Paired,
            DeviceState::Connected,
            DeviceState::Disconnected,
        ]
        .map(|s| sent(serde_json::to_value(s).unwrap()));
        let words = |values: &[String]| -> Vec<String> {
            values.iter().map(|v| in_words(v).to_string()).collect()
        };
        assert_eq!(
            words(&types),
            ["Desktop", "Laptop", "Phone", "Tablet", "TV", "Unknown"]
        );
        assert_eq!(
            words(&states),
            [
                "Discovered",
                "Pairing",
                "Paired",
                "Connected",
                "Disconnected"
            ]
        );
        assert_eq!(in_words("fridge"), "fridge");
    }

    #[test]
    fn test_truncate_counts_characters() {
        let name = "Телефон Александра"; // 18 characters, 35 bytes
        assert_eq!(truncate(name, MAX_NAME_WIDTH), name);
        assert_eq!(truncate(name, 18), name);
        assert_eq!(truncate(name, 10), "Телефон А…");
    }

    #[test]
    fn test_truncate_does_not_cut_a_letter_from_its_accent() {
        assert_eq!(truncate("abe\u{301}cde", 4), "ab…");
        assert_eq!(truncate("abe\u{301}cde", 5), "abe\u{301}…");
        // One picture of three.
        let family = "ab👩\u{200d}👩\u{200d}👧cd";
        for max in 4..=7 {
            assert_eq!(truncate(family, max), "ab…", "at {max}");
        }
        assert_eq!(truncate(family, 8), "ab👩\u{200d}👩\u{200d}👧…");
    }
}
