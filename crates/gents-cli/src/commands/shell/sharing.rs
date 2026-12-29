use gents_protocol::client_access::{
    ClientAccessDecision, ClientAccessReceipt, ClientAccessState, DecideClientAccess,
};
use gents_shell::sample::Tone;
use gents_shell::source::{MenuAct, MenuRow, NodeRef, SharingAct, Update};
use gents_store::identity::client_access::list_requests;

use super::nodes::short;
use super::work::Work;

/// A device and its requests, in the order the node lists them.
struct Device<'a> {
    did: &'a str,
    requests: Vec<&'a ClientAccessReceipt>,
}

#[derive(Debug, PartialEq, Eq)]
enum Standing {
    Waiting,
    Admitted,
    Past,
}

/// Lean `DeviceAccess.devices`: the devices in the order their first request was listed.
fn devices(requests: &[ClientAccessReceipt]) -> Vec<Device<'_>> {
    let mut devices: Vec<Device<'_>> = Vec::new();
    for request in requests {
        match devices
            .iter_mut()
            .find(|device| device.did == request.client_did)
        {
            Some(device) => device.requests.push(request),
            None => devices.push(Device {
                did: &request.client_did,
                requests: vec![request],
            }),
        }
    }
    devices
}

fn holds(device: &Device<'_>, state: ClientAccessState) -> bool {
    device.requests.iter().any(|request| request.state == state)
}

/// Lean `DeviceAccess.standing`.
fn standing(device: &Device<'_>) -> Standing {
    if holds(device, ClientAccessState::Approved) {
        Standing::Admitted
    } else if holds(device, ClientAccessState::Pending) {
        Standing::Waiting
    } else {
        Standing::Past
    }
}

pub(crate) fn state_name(state: ClientAccessState) -> &'static str {
    match state {
        ClientAccessState::Pending => "pending",
        ClientAccessState::Approved => "approved",
        ClientAccessState::Rejected => "rejected",
        ClientAccessState::Revoked => "revoked",
    }
}

/// Lean `DeviceAccess.Contracts.pastState`.
fn past_state(device: &Device<'_>) -> &'static str {
    if holds(device, ClientAccessState::Revoked) {
        return "revoked";
    }
    let last = device.requests.last();
    last.map_or("", |request| state_name(request.state))
}

type Plan = Vec<(String, ClientAccessDecision)>;

fn pending<'a>(device: &'a Device<'_>) -> impl Iterator<Item = &'a ClientAccessReceipt> {
    let requests = device.requests.iter().copied();
    requests.filter(|request| request.state == ClientAccessState::Pending)
}

/// Lean `DeviceAccess.approval`.
fn approval(device: &Device<'_>) -> Plan {
    let Some(first) = pending(device).next() else {
        return Vec::new();
    };
    let approve = (first.request_id.clone(), ClientAccessDecision::Approve);
    let others = pending(device).filter(|request| request.request_id != first.request_id);
    let others = others.map(|request| (request.request_id.clone(), ClientAccessDecision::Reject));
    std::iter::once(approve).chain(others).collect()
}

/// Lean `DeviceAccess.denial`.
fn denial(device: &Device<'_>) -> Plan {
    let waiting = pending(device);
    waiting
        .map(|request| (request.request_id.clone(), ClientAccessDecision::Reject))
        .collect()
}

/// Lean `DeviceAccess.revocation`.
fn revocation(device: &Device<'_>) -> Plan {
    let approved = device.requests.iter();
    let approved = approved.filter(|request| request.state == ClientAccessState::Approved);
    let revoke = approved.map(|request| (request.request_id.clone(), ClientAccessDecision::Revoke));
    revoke.chain(denial(device)).collect()
}

/// The `DeviceAccess` decision plan for a device across its listed requests.
pub(crate) fn plan_for_device(
    requests: &[ClientAccessReceipt],
    device_did: &str,
    decision: ClientAccessDecision,
) -> Plan {
    let mine = requests
        .iter()
        .filter(|request| request.client_did == device_did);
    let device = Device {
        did: device_did,
        requests: mine.collect(),
    };
    match decision {
        ClientAccessDecision::Approve => approval(&device),
        ClientAccessDecision::Reject => denial(&device),
        ClientAccessDecision::Revoke => revocation(&device),
    }
}

pub(crate) async fn execute_plan(
    endpoint: &gents_store::config_client::GraphqlEndpoint,
    node_did: &str,
    plan: Plan,
) -> Result<Vec<ClientAccessReceipt>, gents_store::config_client::runtime_access::RuntimeAccessError>
{
    let mut receipts = Vec::with_capacity(plan.len());
    for (request_id, decision) in plan {
        let decided = DecideClientAccess {
            node_did: node_did.to_owned(),
            request_id,
            decision,
        };
        receipts.push(endpoint.decide_runtime_access(&decided).await?);
    }
    Ok(receipts)
}

/// The desktop's `decide` (`SharingPanel.tsx:95-110`): the model's plan for `act`'s device, each
/// decision sent in order; an unconfirmed revoke answers its question instead.
pub(super) async fn decide(
    work: &Work,
    node_did: &str,
    act: &SharingAct,
) -> Result<Option<Update>, String> {
    let (SharingAct::Approve { device }
    | SharingAct::Deny { device }
    | SharingAct::Revoke { device, .. }) = act;
    let listed = list_requests(&work.access(), node_did).await;
    let requests = listed.map_err(|error| error.to_string())?;
    let decision = match act {
        SharingAct::Approve { .. } => ClientAccessDecision::Approve,
        SharingAct::Deny { .. } => ClientAccessDecision::Reject,
        SharingAct::Revoke {
            confirmed: false, ..
        } => {
            let mine = requests
                .iter()
                .filter(|request| request.client_did == *device);
            let device = Device {
                did: device,
                requests: mine.collect(),
            };
            return Ok(Some(confirm_revoke(&device)));
        }
        SharingAct::Revoke {
            confirmed: true, ..
        } => ClientAccessDecision::Revoke,
    };
    let plan = plan_for_device(&requests, device, decision);
    execute_plan(&work.endpoint, node_did, plan)
        .await
        .map_err(|error| format!("{error:#}"))?;
    Ok(None)
}

/// `SharingPanel.tsx:330-356`: revoking asks first, naming every approval that ends.
fn confirm_revoke(device: &Device<'_>) -> Update {
    let approvals = device.requests.iter();
    let approvals = approvals.filter(|request| request.state == ClientAccessState::Approved);
    let title = match approvals.count() {
        n if n > 1 => {
            format!("Revoke this device's access? It was approved {n} times; all of them end.")
        }
        _ => "Revoke this device's access?".to_string(),
    };
    let revoke = SharingAct::Revoke {
        device: device.did.to_string(),
        confirmed: true,
    };
    let answer = |text: &str, act| MenuRow {
        enter: Some(act),
        ..line(text.to_string(), Tone::Plain)
    };
    let rows = vec![
        line(has_access(short(device.did), device), Tone::Label),
        answer(" Revoke access", MenuAct::Sharing(revoke)),
        answer(" Keep", MenuAct::Cancel),
    ];
    Update::Ask { title, rows }
}

/// Node settings > Sharing on `node`, as the desktop's Sharing section shows it
/// (`SharingPanel.tsx`); a read the node refuses is its one row.
pub(super) async fn rows(
    work: &Result<Work, String>,
    node: &NodeRef,
) -> Result<Vec<MenuRow>, String> {
    let access = work.as_ref().map_err(Clone::clone)?.access();
    let this_app = access.actor_did();
    Ok(match list_requests(&access, &node.did).await {
        Ok(requests) => shown(&node.name, this_app.as_deref(), &requests),
        Err(error) => vec![line(
            format!(
                " Couldn't read which devices may use {}: {error}",
                node.name
            ),
            Tone::Warn,
        )],
    })
}

fn line(text: String, tone: Tone) -> MenuRow {
    MenuRow {
        text,
        tone,
        enter: None,
        d: None,
        more: Vec::new(),
    }
}

/// `SharingPanel.tsx:184-191`, `:221-224`: how many times a device asked, once more than once.
fn asked(device: &Device<'_>) -> String {
    match device.requests.len() {
        n if n > 1 => format!(" · asked {n} times"),
        _ => String::new(),
    }
}

fn has_access(who: &str, device: &Device<'_>) -> String {
    format!(" {who}: has access{}", asked(device))
}

fn shown(name: &str, this_app: Option<&str>, requests: &[ClientAccessReceipt]) -> Vec<MenuRow> {
    let devices = devices(requests);
    let of = |wanted: Standing| {
        let all = devices.iter();
        all.filter(move |device| standing(device) == wanted)
    };
    let mut rows = vec![line(
        format!(" Who can use {name}, and how they got in."),
        Tone::Label,
    )];
    let mut waiting = of(Standing::Waiting).peekable();
    if waiting.peek().is_some() {
        rows.push(line(" Devices waiting".to_string(), Tone::Label));
    }
    for device in waiting {
        let did = device.did.to_string();
        let text = format!(
            " Request from {} · waiting{}",
            short(device.did),
            asked(device)
        );
        rows.push(MenuRow {
            enter: Some(MenuAct::Sharing(SharingAct::Approve {
                device: did.clone(),
            })),
            d: Some(MenuAct::Sharing(SharingAct::Deny { device: did })),
            ..line(text, Tone::Plain)
        });
    }
    rows.push(line(" Devices with access".to_string(), Tone::Label));
    let mut admitted = of(Standing::Admitted).peekable();
    if admitted.peek().is_none() {
        let none = format!(" No device has access to {name} yet.");
        rows.push(line(none, Tone::Label));
    }
    for device in admitted {
        let mine = this_app == Some(device.did);
        let who = if mine { "This app" } else { short(device.did) };
        let mut row = line(has_access(who, device), Tone::Plain);
        // This app's own access is never offered for revoking, which would cut it off.
        if !mine {
            let device = device.did.to_string();
            let revoke = SharingAct::Revoke {
                device,
                confirmed: false,
            };
            row.more = vec![("Revoke".to_string(), MenuAct::Sharing(revoke))];
        }
        rows.push(row);
    }
    let mut past = of(Standing::Past).peekable();
    if past.peek().is_some() {
        rows.push(line(" Past devices".to_string(), Tone::Label));
    }
    for device in past {
        let text = format!(" {}: {}", short(device.did), past_state(device));
        rows.push(line(text, Tone::Plain));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families::{
        device_access_contracts_terminal_decisions as decisions,
        device_access_contracts_terminal_standings as standings,
    };

    /// A model row as the node lists it: request `n` is `r<n>`, device `n` is `d<n>`.
    fn receipt(request: u64, device: u64, state: &str) -> ClientAccessReceipt {
        let state = match state {
            "pending" => ClientAccessState::Pending,
            "approved" => ClientAccessState::Approved,
            "rejected" => ClientAccessState::Rejected,
            "revoked" => ClientAccessState::Revoked,
            other => panic!("the terminal's families hold no {other} row"),
        };
        ClientAccessReceipt {
            request_id: format!("r{request}"),
            node_did: "node".to_string(),
            client_did: format!("d{device}"),
            state,
        }
    }

    fn number(id: &str) -> u64 {
        id[1..].parse().unwrap()
    }

    #[test]
    fn standings_follow_the_device_access_model() {
        let cases = standings::cases();
        assert_eq!(cases.len(), 41);
        for case in cases {
            let input = &case.input;
            let requests: Vec<_> = input
                .iter()
                .map(|row| receipt(row.request, row.device, &row.state))
                .collect();
            let devices = devices(&requests);
            let numbers = |wanted: Standing| {
                let all = devices.iter().filter(|device| standing(device) == wanted);
                all.map(|device| number(device.did)).collect()
            };
            let past = devices
                .iter()
                .filter(|device| standing(device) == Standing::Past);
            let past = past.map(|device| standings::Past {
                device: number(device.did),
                state: past_state(device).to_string(),
            });
            case.check(standings::Standings {
                waiting: numbers(Standing::Waiting),
                admitted: numbers(Standing::Admitted),
                past: past.collect(),
            });
        }
    }

    #[test]
    fn decisions_follow_the_device_access_model() {
        let cases = decisions::cases();
        assert_eq!(cases.len(), 41);
        for case in cases {
            let input = &case.input;
            let requests: Vec<_> = input
                .rows
                .iter()
                .map(|row| receipt(row.request, row.device, &row.state))
                .collect();
            let did = format!("d{}", input.device);
            let mine = requests.iter().filter(|request| request.client_did == did);
            let device = Device {
                did: &did,
                requests: mine.collect(),
            };
            let planned = |plan: Plan| {
                let plan = plan
                    .into_iter()
                    .map(|(request, decision)| decisions::Planned {
                        request: number(&request),
                        decision: match decision {
                            ClientAccessDecision::Approve => "approve",
                            ClientAccessDecision::Reject => "reject",
                            ClientAccessDecision::Revoke => "revoke",
                        }
                        .to_string(),
                    });
                plan.collect()
            };
            case.check(decisions::Decisions {
                approval: planned(approval(&device)),
                denial: planned(denial(&device)),
                revocation: planned(revocation(&device)),
            });
        }
    }

    #[test]
    fn sharing_rows_group_devices_as_the_desktop_does() {
        let did = |n: u64| format!("did:key:z6MkDevice000{n}");
        let at = |request: u64, device: u64, state: ClientAccessState| ClientAccessReceipt {
            request_id: format!("r{request}"),
            node_did: "did:key:studio".to_string(),
            client_did: did(device),
            state,
        };
        use ClientAccessState::{Approved, Pending, Rejected, Revoked};
        let requests = [
            at(1, 1, Pending),
            at(2, 2, Approved),
            at(3, 1, Pending),
            at(4, 3, Approved),
            at(5, 4, Revoked),
            at(6, 4, Rejected),
            at(7, 5, Approved),
            at(8, 5, Pending),
        ];
        let this_app = did(2);
        let rows = shown("studio", Some(&this_app), &requests);
        let short = |n: u64| super::short(&did(n)).to_string();
        let texts: Vec<_> = rows
            .iter()
            .map(|row| (row.text.as_str(), row.tone))
            .collect();
        let waiting = format!(" Request from {} · waiting · asked 2 times", short(1));
        let rack = format!(" {}: has access", short(3));
        let twice = format!(" {}: has access · asked 2 times", short(5));
        let revoked = format!(" {}: revoked", short(4));
        assert_eq!(
            texts,
            [
                (" Who can use studio, and how they got in.", Tone::Label),
                (" Devices waiting", Tone::Label),
                (waiting.as_str(), Tone::Plain),
                (" Devices with access", Tone::Label),
                (" This app: has access", Tone::Plain),
                (rack.as_str(), Tone::Plain),
                (twice.as_str(), Tone::Plain),
                (" Past devices", Tone::Label),
                (revoked.as_str(), Tone::Plain),
            ]
        );
        let sharing = |act| Some(MenuAct::Sharing(act));
        let device = did(1);
        assert_eq!(
            rows[2].enter,
            sharing(SharingAct::Approve {
                device: device.clone()
            })
        );
        assert_eq!(rows[2].d, sharing(SharingAct::Deny { device }));
        assert!(rows[4].more.is_empty() && rows[4].enter.is_none());
        let revoke = SharingAct::Revoke {
            device: did(3),
            confirmed: false,
        };
        assert_eq!(
            rows[5].more,
            [("Revoke".to_string(), MenuAct::Sharing(revoke))]
        );
        assert!(rows[8].enter.is_none() && rows[8].more.is_empty());

        let none = shown("studio", None, &[]);
        let texts: Vec<_> = none.iter().map(|row| row.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                " Who can use studio, and how they got in.",
                " Devices with access",
                " No device has access to studio yet.",
            ]
        );
    }

    #[nuclei::test]
    async fn a_read_the_node_refuses_is_one_warning() {
        let (home, _) = super::super::nodes::tests::cli_home().await;
        let closed = "http://127.0.0.1:1/api/v0/graphql";
        let rack = gents_protocol::runtime_connection::RuntimeConnection {
            node_did: "did:key:rack".to_string(),
            label: "rack-7".to_string(),
            graphql: closed.to_string(),
            local_node_home: None,
            access_request: None,
            access_state: None,
        };
        let work = super::super::work::work_for_remote(home.path(), &rack).await;
        let node = NodeRef {
            did: "did:key:rack".to_string(),
            name: "rack-7".to_string(),
            local: false,
        };
        let refused = rows(&work, &node).await.unwrap();
        assert_eq!(refused.len(), 1, "{refused:?}");
        let prefix = " Couldn't read which devices may use rack-7: ";
        assert!(refused[0].text.starts_with(prefix), "{:?}", refused[0].text);
        assert_eq!(refused[0].tone, Tone::Warn);
        assert_eq!(
            rows(&Err("off".into()), &node).await,
            Err("off".to_string())
        );
    }

    /// A device that asks `runtime` for access with a key of its own; its DID.
    async fn asks(runtime: &gents::client_test_support::ServedRuntimeHome) -> String {
        use gents_store::identity::NodeIdentity;
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("device.key");
        let device = nuclei::task::spawn_blocking(move || {
            gents_store::identity::KeyIdentity::load_or_create(key, None).unwrap()
        })
        .await;
        let capability = device.client_signing_capability().unwrap();
        let endpoints =
            gents_store::config_client::runtime_endpoints::RuntimeEndpoints::new(capability);
        let endpoint = endpoints
            .endpoint(runtime.node_did(), runtime.graphql())
            .unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let request = endpoint
            .prepare_runtime_access_request(runtime.node_did(), id, "laptop".to_string())
            .await
            .unwrap();
        endpoint.request_runtime_access(&request).await.unwrap();
        device.did().to_string()
    }

    fn texts(rows: &[MenuRow]) -> Vec<String> {
        rows.iter().map(|row| row.text.clone()).collect()
    }

    #[nuclei::test(threads = 4)]
    async fn the_cli_user_decides_on_its_own_home() {
        let user = gents_host::test_support::cli_user().await;
        let user = std::sync::Arc::new(user.clone());
        let runtime =
            gents::client_test_support::ServedRuntimeHome::start_unpublished_for(user).await;
        runtime.publish_node(serde_json::json!({})).await;
        let bare = tempfile::tempdir().unwrap();
        let (did, graphql) = (runtime.node_did(), runtime.graphql());
        let endpoint =
            gents_service::home_state::remote_graphql_endpoint(bare.path(), did, graphql);
        let work = Work {
            endpoint: endpoint.await.unwrap(),
            home: bare.path().to_path_buf(),
        };
        let node = NodeRef {
            did: did.to_string(),
            name: "studio".to_string(),
            local: true,
        };
        let shown = || async { texts(&rows(&Ok(work.clone()), &node).await.unwrap()) };
        let first = asks(&runtime).await;
        let waiting = format!(" Request from {} · waiting", short(&first));
        assert!(shown().await.contains(&waiting));

        let approve = SharingAct::Approve {
            device: first.clone(),
        };
        assert_eq!(decide(&work, &node.did, &approve).await, Ok(None));
        let admitted = format!(" {}: has access", short(&first));
        let rows = shown().await;
        assert_eq!(
            rows[1..3],
            [" Devices with access".to_string(), admitted],
            "{rows:?}"
        );

        let revoke = |confirmed| SharingAct::Revoke {
            device: first.clone(),
            confirmed,
        };
        let asked = decide(&work, &node.did, &revoke(false)).await.unwrap();
        let (title, answers) = super::super::testing::question(asked.expect("revoking asks"));
        assert_eq!(title, "Revoke this device's access?");
        assert_eq!(
            answers,
            [
                (format!(" {}: has access", short(&first)), Tone::Label, None),
                (
                    " Revoke access".to_string(),
                    Tone::Plain,
                    Some(MenuAct::Sharing(revoke(true)))
                ),
                (" Keep".to_string(), Tone::Plain, Some(MenuAct::Cancel)),
            ]
        );
        assert!(shown()
            .await
            .contains(&format!(" {}: has access", short(&first))));
        assert_eq!(decide(&work, &node.did, &revoke(true)).await, Ok(None));
        let rows = shown().await;
        let revoked = format!(" {}: revoked", short(&first));
        assert_eq!(
            rows[rows.len() - 2..],
            [" Past devices".to_string(), revoked],
            "{rows:?}"
        );

        let second = asks(&runtime).await;
        let deny = SharingAct::Deny {
            device: second.clone(),
        };
        assert_eq!(decide(&work, &node.did, &deny).await, Ok(None));
        let denied = format!(" {}: rejected", short(&second));
        assert!(shown().await.contains(&denied));
        runtime.shutdown().await;
    }
}
