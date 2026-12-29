use serde::{Deserialize, Serialize};

/// Each referencing trigger keeps its own scheduling cursor against this
/// shared cadence.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Schedule {
    pub node_did: String,
    pub schedule_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub display_name: Option<String>,
    pub cadence: ScheduleCadence,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub updated_at: Option<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum ScheduleCadence {
    Interval {
        interval_secs: i64,
    },
    Cron {
        expression: String,
        timezone: String,
        #[cfg_attr(feature = "typescript", ts(optional = nullable))]
        missed_run_policy: Option<crate::schedule_cron::CronMissedRunPolicy>,
    },
    Once {
        at: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScheduleObservation {
    pub trigger_id: String,
    pub next_run_at: Option<String>,
}

/// Parses a `ScheduleCadence::Once` timestamp in UTC, rounding any subsecond
/// fraction up to the next whole second so whole-second `Trigger.next_run_at`
/// cursors never fire earlier than the requested instant.
pub fn parse_once_at(at: &str) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
    let trimmed = at.trim();
    anyhow::ensure!(
        !trimmed.is_empty(),
        "once schedule requires a non-empty RFC3339 at timestamp"
    );
    let parsed = chrono::DateTime::parse_from_rfc3339(trimmed)
        .map_err(|error| {
            anyhow::anyhow!(
                "once schedule at must be a valid RFC3339 timestamp; got {at:?}: {error}"
            )
        })?
        .with_timezone(&chrono::Utc);
    if parsed.timestamp_subsec_nanos() == 0 {
        return Ok(parsed);
    }
    let next_sec = parsed
        .timestamp()
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("once schedule at timestamp overflows UTC range"))?;
    chrono::DateTime::from_timestamp(next_sec, 0)
        .ok_or_else(|| anyhow::anyhow!("once schedule at timestamp overflows UTC range"))
}

impl ScheduleCadence {
    pub fn validate(&self) -> anyhow::Result<()> {
        match self {
            Self::Interval { interval_secs } => {
                anyhow::ensure!(
                    *interval_secs >= 1,
                    "schedule interval_secs must be >= 1; got {interval_secs}"
                );
                Ok(())
            }
            Self::Cron {
                expression,
                timezone,
                missed_run_policy,
            } => {
                anyhow::ensure!(
                    !expression.trim().is_empty(),
                    "cron schedule requires a non-empty expression"
                );
                anyhow::ensure!(
                    !timezone.trim().is_empty(),
                    "cron schedule requires timezone"
                );
                crate::schedule_cron::validate_cron_schedule(
                    expression,
                    timezone,
                    missed_run_policy.map(|policy| match policy {
                        crate::schedule_cron::CronMissedRunPolicy::LatestOnly => "latest_only",
                    }),
                )
            }
            Self::Once { at } => {
                parse_once_at(at)?;
                Ok(())
            }
        }
    }
}
