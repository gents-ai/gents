//! Whether this Mac writes times with a 24-hour clock. A web view goes by the
//! language alone and doesn't see the switch in System Settings.
use objc2_foundation::{ns_string, NSDateFormatter, NSLocale};

/// `j` asks for the hour as the person has it: a pattern with a day period
/// (`a`, or `b` and `B` in some languages) is a 12-hour one.
fn is_24_hour(pattern: &str) -> bool {
    !pattern.contains(['a', 'b', 'B'])
}

#[tauri::command]
pub fn desktop_24_hour_clock() -> Option<bool> {
    NSDateFormatter::dateFormatFromTemplate_options_locale(
        ns_string!("j"),
        0,
        Some(&NSLocale::currentLocale()),
    )
    .map(|pattern| is_24_hour(&pattern.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_period_marks_a_12_hour_clock() {
        assert!(!is_24_hour("h a"));
        assert!(!is_24_hour("Bh"));
        assert!(is_24_hour("HH"));
    }

    #[test]
    fn the_system_answers() {
        assert!(desktop_24_hour_clock().is_some());
    }
}
