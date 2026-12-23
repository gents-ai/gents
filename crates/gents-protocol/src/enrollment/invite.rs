use chrono::{DateTime, Duration, Utc};

pub const INVITE_MAX_LIFETIME_SECONDS: u64 = 24 * 60 * 60;
pub const INVITE_DEFAULT_LIFETIME_SECONDS: u64 = 60 * 60;
pub const INVITE_MAX_FUTURE_SKEW_SECONDS: i64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteWindowError {
    FromFuture,
    Expired,
    Reversed,
    TooLong,
}

pub fn invite_window_error_at(
    issued: DateTime<Utc>,
    expires: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<InviteWindowError> {
    if issued > now + Duration::seconds(INVITE_MAX_FUTURE_SKEW_SECONDS) {
        return Some(InviteWindowError::FromFuture);
    }
    if expires <= now {
        return Some(InviteWindowError::Expired);
    }
    if issued > expires {
        return Some(InviteWindowError::Reversed);
    }
    (expires - issued > Duration::seconds(INVITE_MAX_LIFETIME_SECONDS as i64))
        .then_some(InviteWindowError::TooLong)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_matches_the_executable_model() {
        use gents_lean_vocab::families::enrollment_invite_admissible as family;
        family::replay(|input| {
            let timestamp =
                |seconds: u64| DateTime::from_timestamp(seconds.try_into().unwrap(), 0).unwrap();
            invite_window_error_at(
                timestamp(input.issued),
                timestamp(input.expires),
                timestamp(input.now),
            )
            .is_none()
        });
    }
}
