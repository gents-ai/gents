use std::time::{Duration, Instant};

pub const SPIN: [char; 8] = ['⣾', '⣽', '⣻', '⢿', '⡿', '⣟', '⣯', '⣷'];
pub const SPIN_EVERY: Duration = Duration::from_millis(100);
pub const FILL: [&str; 24] = [
    "⠁⠀⠀⠀",
    "⠋⠀⠀⠀",
    "⠟⠁⠀⠀",
    "⡿⠋⠀⠀",
    "⣿⠟⠁⠀",
    "⣿⡿⠋⠀",
    "⣿⣿⠟⠁",
    "⣿⣿⡿⠋",
    "⣿⣿⣿⠟",
    "⣿⣿⣿⡿",
    "⣿⣿⣿⣿",
    "⣿⣿⣿⣿",
    "⣾⣿⣿⣿",
    "⣴⣿⣿⣿",
    "⣠⣾⣿⣿",
    "⢀⣴⣿⣿",
    "⠀⣠⣾⣿",
    "⠀⢀⣴⣿",
    "⠀⠀⣠⣾",
    "⠀⠀⢀⣴",
    "⠀⠀⠀⣠",
    "⠀⠀⠀⢀",
    "⠀⠀⠀⠀",
    "⠀⠀⠀⠀",
];
pub const FILL_EVERY: Duration = Duration::from_millis(60);
pub const STILL_WAITING: Duration = Duration::from_secs(8);
pub const ELAPSED_AFTER: Duration = Duration::from_secs(3);

fn frame(since: Instant, now: Instant, every: Duration, frames: usize) -> usize {
    let past = now.saturating_duration_since(since);
    (past.as_millis() / every.as_millis()) as usize % frames
}

pub fn spin(since: Instant, now: Instant, motion: bool) -> char {
    if !motion {
        return '…';
    }
    SPIN[frame(since, now, SPIN_EVERY, SPIN.len())]
}

pub fn fill(since: Instant, now: Instant, motion: bool) -> &'static str {
    if !motion {
        return "…";
    }
    FILL[frame(since, now, FILL_EVERY, FILL.len())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spinner_follows_the_board() {
        let t = Instant::now();
        assert_eq!(spin(t, t, true), '⣾');
        assert_eq!(spin(t, t + Duration::from_millis(100), true), '⣽');
        assert_eq!(spin(t, t + Duration::from_millis(799), true), '⣷');
        assert_eq!(spin(t, t + Duration::from_millis(800), true), '⣾');
        assert_eq!(spin(t, t, false), '…');
    }

    #[test]
    fn the_fill_matches_the_desktop() {
        let t = Instant::now();
        assert_eq!(fill(t, t, true), "⠁⠀⠀⠀");
        assert_eq!(fill(t, t + Duration::from_millis(60), true), "⠋⠀⠀⠀");
        assert_eq!(fill(t, t + Duration::from_millis(60 * 24), true), "⠁⠀⠀⠀");
        assert_eq!(fill(t, t, false), "…");
    }
}
