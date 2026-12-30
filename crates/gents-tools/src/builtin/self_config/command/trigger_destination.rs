use super::*;

const TEMPLATE_FIELD: &str = "session_id_template";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallerSession {
    Absent,
    TenantScoped,
    Templated,
    Canonical,
}

impl CallerSession {
    pub(crate) fn observe(session_id: Option<&str>) -> Self {
        match session_id {
            None => Self::Absent,
            Some(id) if id.trim().is_empty() => Self::Absent,
            Some(id) if gents_protocol::trigger_delivery::session_id_carries_tenant_scope(id) => {
                Self::TenantScoped
            }
            Some(id) if id != id.trim() || !gents_documents::template::is_literal_template(id) => {
                Self::Templated
            }
            Some(_) => Self::Canonical,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Destination {
    Unchanged,
    CallerSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DestinationRefusal {
    #[error("options.session = \"current\" writes session_id_template itself; remove session_id_template from set and clear, or drop options.session to write your own template")]
    WithTemplate,
    #[error("options.session = \"current\" names the calling agent's session, but this Trigger's Task runs as another agent, which cannot use it; omit options.session for a new session per fire, or set session_id_template to a session of that agent")]
    OtherAgent,
    #[error("this call runs outside a session, so options.session = \"current\" names nothing; set session_id_template to a session ID instead")]
    NoSession,
    #[error("this session's ID is internal to the Trigger fire that created it and cannot be written as a destination; omit options.session for a new session per fire")]
    InternalSession,
    #[error("this session's ID has template syntax or surrounding whitespace, so as a template it would not render to itself; omit options.session for a new session per fire")]
    TemplatedSession,
}

/// Lean `SelfConfig.TriggerDestination.resolve`.
pub(crate) fn resolve(
    requested: bool,
    template: bool,
    own_agent: bool,
    session: CallerSession,
) -> Result<Destination, DestinationRefusal> {
    if !requested {
        return Ok(Destination::Unchanged);
    }
    if template {
        return Err(DestinationRefusal::WithTemplate);
    }
    if !own_agent {
        return Err(DestinationRefusal::OtherAgent);
    }
    match session {
        CallerSession::Absent => Err(DestinationRefusal::NoSession),
        CallerSession::TenantScoped => Err(DestinationRefusal::InternalSession),
        CallerSession::Templated => Err(DestinationRefusal::TemplatedSession),
        CallerSession::Canonical => Ok(Destination::CallerSession),
    }
}

impl ConfigCommandTool {
    pub(super) fn write_trigger_destination(
        &self,
        requested: bool,
        selected: &SelfConfigCore,
        patch: &mut SelfConfigPatch,
    ) -> Result<()> {
        let session_id = self
            .envelope
            .runtime()
            .and_then(|runtime| runtime.session_id);
        let destination = resolve(
            requested,
            patch.iter().any(|(field, _)| field == TEMPLATE_FIELD),
            selected.agent_did() == self.core.agent_did(),
            CallerSession::observe(session_id.as_deref()),
        )?;
        if let (Destination::CallerSession, Some(session_id)) = (destination, session_id) {
            patch.push((TEMPLATE_FIELD.into(), Some(json!(session_id))));
        }
        Ok(())
    }
}

#[cfg(test)]
mod conformance {
    use super::{resolve, CallerSession, Destination, DestinationRefusal};
    use gents_lean_vocab::families::self_config_trigger_destination_resolve as family;
    use gents_protocol::trigger_delivery::{
        schedule_occurrence_key, scoped_automation_key, task_goal_session_id, FireIdentity,
    };

    const NODE: &str = "did:key:owner";
    const OCCURRENCE: &str = "2030-01-01T09:00:00Z";

    fn trigger_session(trigger_id: &str) -> String {
        FireIdentity::schedule(
            NODE,
            trigger_id,
            &schedule_occurrence_key(trigger_id, OCCURRENCE),
        )
        .session_id()
    }

    fn task_goal_session(trigger_id: &str) -> String {
        task_goal_session_id(
            NODE,
            "standup",
            &schedule_occurrence_key(trigger_id, OCCURRENCE),
        )
    }

    #[test]
    fn trigger_destination_matches_the_lean_owner() {
        let tenant_fire = trigger_session(&scoped_automation_key("tenant-a", "remind"));
        family::replay::<String, &'static str>(|input| {
            let session = CallerSession::observe(match input.session.as_str() {
                "absent" => None,
                "tenant_scoped" => Some(tenant_fire.as_str()),
                "templated" => Some("chat-{{ doc.id }}"),
                "canonical" => Some("chat-42"),
                other => panic!("unknown caller session {other}"),
            });
            match resolve(input.requested, input.template, input.own_agent, session) {
                Ok(Destination::Unchanged) => "unchanged",
                Ok(Destination::CallerSession) => "caller_session",
                Err(DestinationRefusal::WithTemplate) => "refused_with_template",
                Err(DestinationRefusal::OtherAgent) => "refused_other_agent",
                Err(DestinationRefusal::NoSession) => "refused_no_session",
                Err(DestinationRefusal::InternalSession) => "refused_internal_session",
                Err(DestinationRefusal::TemplatedSession) => "refused_templated_session",
            }
        });
    }

    #[test]
    fn the_caller_session_is_observed_at_each_boundary() {
        let tenant = scoped_automation_key("tenant-a", "remind");
        for (session_id, expected) in [
            (None, CallerSession::Absent),
            (Some(String::new()), CallerSession::Absent),
            (Some(" \t\n".into()), CallerSession::Absent),
            (Some(" chat-42".into()), CallerSession::Templated),
            (Some("chat-42 ".into()), CallerSession::Templated),
            (Some("chat-42\n".into()), CallerSession::Templated),
            (Some("chat-{{ doc.id }}".into()), CallerSession::Templated),
            (
                Some("chat-{% raw %}42{% endraw %}".into()),
                CallerSession::Templated,
            ),
            (Some("chat-{# note #}42".into()), CallerSession::Templated),
            (Some("chat-{%".into()), CallerSession::Templated),
            (Some("chat-{#".into()), CallerSession::Templated),
            (Some(trigger_session(&tenant)), CallerSession::TenantScoped),
            (
                Some(task_goal_session(&tenant)),
                CallerSession::TenantScoped,
            ),
            (Some(trigger_session("remind")), CallerSession::Canonical),
            (Some(task_goal_session("remind")), CallerSession::Canonical),
            (Some("chat-{42}".into()), CallerSession::Canonical),
            (Some("chat-42".into()), CallerSession::Canonical),
        ] {
            assert_eq!(
                CallerSession::observe(session_id.as_deref()),
                expected,
                "{session_id:?}"
            );
        }
    }
}
