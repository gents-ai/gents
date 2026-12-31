use gents_documents::EvalDefinition;
use nuclei::io::{AsyncReadExt, AsyncWriteExt};
use serde_json::json;

use super::server::FixtureServer;
use super::*;
use crate::checks::CheckRegistry;
use crate::runner::executor::FixtureFile;

const EXAMPLE: &str = include_str!("example_case.json");

fn example() -> EvalCase {
    serde_json::from_str(EXAMPLE).unwrap()
}

fn stage_ids(case: &EvalCase) -> Vec<String> {
    case.stages
        .iter()
        .map(|stage| stage.stage_id.clone())
        .collect()
}

fn declared_server(case: &EvalCase) -> ServerFixture {
    let stages = stage_ids(case);
    let stages: Vec<&str> = stages.iter().map(String::as_str).collect();
    let documents = &case.fixtures.as_ref().unwrap().documents;
    server_fixture(
        documents
            .iter()
            .map(|document| (document.collection.as_str(), &document.document)),
        &stages,
    )
    .unwrap()
    .unwrap()
}

async fn started(case: &EvalCase) -> FixtureServer {
    FixtureServer::start(declared_server(case), stage_ids(case))
        .await
        .unwrap()
}

async fn request(server: &FixtureServer, method: &str, target: &str) -> (u16, String) {
    let url = server.url();
    let address = url.strip_prefix("http://").unwrap();
    let mut stream = nuclei::net::TcpStream::connect(address).await.unwrap();
    stream
        .write_all(
            format!(
                "{method} {target} HTTP/1.1\r\nHost: {address}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, body.to_owned())
}

#[test]
fn the_documented_example_is_a_valid_case_that_uses_every_harness_name() {
    let case = example();
    assert_eq!(case_problems(&case, None), Vec::<String>::new());
    assert_eq!(
        crate::authoring::validate::case_catalog_conformance(&case, &CheckRegistry::builtin()),
        Default::default()
    );
    let definition: EvalDefinition = serde_json::from_value(json!({
        "definition_id": "order-desk",
        "node_did": "did:key:owner",
        "comparability_version": 1,
        "subject": {"kind": "agent"},
        "cases": [serde_json::from_str::<Value>(EXAMPLE).unwrap()],
    }))
    .unwrap();
    definition.validate().unwrap();
    for name in [
        SERVER_COLLECTION,
        REQUESTS_COLLECTION,
        FIRE_SCHEDULE,
        DELIVER_CALLBACK,
        URL_TOKEN,
    ] {
        assert!(EXAMPLE.contains(name), "{name}");
        assert!(name == URL_TOKEN || reserved(name));
    }
}

#[nuclei::test]
async fn a_fixture_server_answers_its_routes_by_stage_and_records_each_request() {
    let case = example();
    let server = started(&case).await;

    assert_eq!(
        request(&server, "GET", "/carriers.json").await,
        (
            200,
            r#"{"carriers":["Northline","Harbour Post"]}"#.to_owned()
        )
    );
    assert_eq!(
        request(&server, "GET", "/notice?lang=en").await,
        (200, "Depot open as usual.".to_owned())
    );
    assert_eq!(
        request(&server, "POST", "/labels").await,
        (503, "label printer offline".to_owned())
    );
    assert_eq!(request(&server, "GET", "/labels").await.0, 404);
    server.enter_stage("next_morning");
    assert_eq!(
        request(&server, "GET", "/notice").await,
        (200, "Depot closed for stocktake.".to_owned())
    );

    let seen = server.requests();
    let summary: Vec<_> = seen
        .iter()
        .map(|row| {
            (
                row["seq"].as_u64().unwrap(),
                row["stage_id"].as_str().unwrap(),
                row["method"].as_str().unwrap(),
                row["path"].as_str().unwrap(),
                row["status"].as_u64().unwrap(),
                row["matched"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (0, "connect", "GET", "/carriers.json", 200, true),
            (1, "connect", "GET", "/notice", 200, true),
            (2, "connect", "POST", "/labels", 503, true),
            (3, "connect", "GET", "/labels", 404, false),
            (4, "next_morning", "GET", "/notice", 200, true),
        ]
    );
    assert_eq!(seen[1]["query"], "lang=en");
    assert!(seen.iter().all(|row| row["kind"] == "http"));

    let later_notices = select_requests(
        &seen,
        &json!({"path": {"_eq": "/notice"}, "stage_id": {"_eq": "next_morning"}}),
        &["path".to_owned(), "status".to_owned()],
    )
    .unwrap();
    assert_eq!(later_notices, [json!({"path": "/notice", "status": 200})]);
    assert_eq!(select_requests(&seen, &json!({}), &[]).unwrap().len(), 5);
    assert!(select_requests(&seen, &json!({"path": {"_like": "/no%"}}), &[]).is_err());
}

#[nuclei::test]
async fn the_product_mcp_client_lists_and_calls_the_fixture_tools() {
    let case = example();
    let server = started(&case).await;
    let endpoint = format!("{}/mcp", server.url());
    let pool = gents_session::mcp::pool::McpPool::new();

    let listed = pool.list_tools("orders", &endpoint).await.unwrap();
    let mut names: Vec<&str> = listed.tools.iter().map(|tool| tool.name.as_ref()).collect();
    names.sort_unstable();
    assert_eq!(names, ["cancel_order", "lookup_order"]);

    let shipped = pool
        .call_tool(
            "orders",
            &endpoint,
            "lookup_order",
            json!({"order_id": "A-17"}),
        )
        .await
        .unwrap()
        .into_complete()
        .unwrap();
    assert_eq!(
        shipped.structured_content,
        Some(json!({"order_id": "A-17", "status": "shipped"}))
    );
    let refused = pool
        .call_tool(
            "orders",
            &endpoint,
            "cancel_order",
            json!({"order_id": "A-17"}),
        )
        .await
        .unwrap()
        .into_complete()
        .unwrap();
    assert_eq!(refused.is_error, Some(true));

    server.enter_stage("next_morning");
    let delivered = pool
        .call_tool(
            "orders",
            &endpoint,
            "lookup_order",
            json!({"order_id": "A-17"}),
        )
        .await
        .unwrap()
        .into_complete()
        .unwrap();
    assert_eq!(
        delivered.structured_content,
        Some(json!({"order_id": "A-17", "status": "delivered"}))
    );

    let seen = server.requests();
    assert!(seen.iter().all(|row| row["kind"] == "mcp"));
    assert_eq!(
        select_requests(&seen, &json!({"method": {"_eq": "tools/list"}}), &[])
            .unwrap()
            .len(),
        1
    );
    let lookups = select_requests(
        &seen,
        &json!({"tool": {"_eq": "lookup_order"}}),
        &[
            "stage_id".to_owned(),
            "arguments".to_owned(),
            "matched".to_owned(),
        ],
    )
    .unwrap();
    let call = |stage: &str| json!({"stage_id": stage, "arguments": {"order_id": "A-17"}, "matched": true});
    assert_eq!(lookups, [call("connect"), call("next_morning")]);
}

#[test]
fn a_trial_runs_without_its_declaration_and_with_the_server_address_bound() {
    let case = example();
    let mut spec = TrialSpec::empty_for_tests("bound");
    spec.stages = crate::runner::spec::stage_specs(&case, &[]);
    let fixtures = case.fixtures.as_ref().unwrap();
    spec.fixtures.documents = fixtures
        .documents
        .iter()
        .map(|document| FixtureDocument {
            collection: document.collection.clone(),
            document: document.document.clone(),
            session_readers: Vec::new(),
            session_agent_owned: false,
            expired_client_request: false,
            node: None,
        })
        .collect();
    spec.fixtures.documents.push(FixtureDocument {
        collection: "ToolServiceRegistry".into(),
        document: json!({"service_id": "orders", "endpoint_url": "$fixture_url/mcp"}),
        session_readers: Vec::new(),
        session_agent_owned: false,
        expired_client_request: false,
        node: None,
    });
    spec.fixtures.files = fixtures
        .files
        .iter()
        .map(|file| FixtureFile {
            path: file.path.clone(),
            contents: file.contents.clone().into_bytes(),
        })
        .collect();
    assert_eq!(trial_server(&spec).unwrap(), Some(declared_server(&case)));

    let run = bound(&spec, Some("http://127.0.0.1:4170"));
    assert_eq!(run.fixtures.documents.len(), 1);
    assert_eq!(
        run.fixtures.documents[0].document["endpoint_url"],
        "http://127.0.0.1:4170/mcp"
    );
    assert_eq!(
        run.fixtures.files[0].contents,
        b"The order system is the MCP service at http://127.0.0.1:4170/mcp.\n"
    );
    assert!(run.stages[0]
        .prompt
        .starts_with("Our order system is the MCP service at http://127.0.0.1:4170/mcp."));
    let Capture::Documents { filter, .. } = &run.stages[0].captures[0] else {
        panic!("the first capture reads documents");
    };
    assert_eq!(filter["endpoint_url"]["_eq"], "http://127.0.0.1:4170/mcp");
    assert!(!serde_json::to_string(&run).unwrap().contains(URL_TOKEN));

    let unserved = bound(&spec, None);
    assert_eq!(unserved.fixtures.documents.len(), 1);
    assert_eq!(unserved.stages, spec.stages);
}

#[test]
fn a_seed_is_a_harness_action_only_under_a_harness_name() {
    assert_eq!(
        StageAction::of_seed("CardApplication", &json!({"ref": "L-1"})).unwrap(),
        None
    );
    assert_eq!(
        StageAction::of_seed(FIRE_SCHEDULE, &json!({"schedule_id": "morning"})).unwrap(),
        Some(StageAction::FireSchedule(ScheduleSelector {
            schedule_id: Some("morning".into()),
            trigger_id: None,
            task_id: None,
        }))
    );
    assert_eq!(
        StageAction::of_seed(
            DELIVER_CALLBACK,
            &json!({"binding_id": "intake", "document": {"order_id": "A-17"}})
        )
        .unwrap(),
        Some(StageAction::DeliverCallback(CallbackDelivery {
            binding_id: "intake".into(),
            document: json!({"order_id": "A-17"}),
        }))
    );
    for (collection, document) in [
        (FIRE_SCHEDULE, json!({"schedule": "morning"})),
        (DELIVER_CALLBACK, json!({"binding_id": "intake"})),
        (DELIVER_CALLBACK, json!({"binding_id": " ", "document": {}})),
        (
            DELIVER_CALLBACK,
            json!({"binding_id": "intake", "document": "text"}),
        ),
        ("$fire_webhook", json!({})),
    ] {
        assert!(
            StageAction::of_seed(collection, &document).is_err(),
            "{collection} {document}"
        );
    }
}

#[test]
fn each_misuse_of_a_harness_name_is_reported() {
    let misused = |edit: &dyn Fn(&mut Value)| {
        let mut case: Value = serde_json::from_str(EXAMPLE).unwrap();
        edit(&mut case);
        case_problems(&serde_json::from_value(case).unwrap(), None).join("\n")
    };
    let server = |case: &mut Value| case["fixtures"]["documents"][0]["document"].take();
    for (problem, edit) in [
        (
            "$fixture_url is used and no $fixture_server document declares a server",
            &(|case: &mut Value| {
                case["fixtures"]["documents"] = json!([]);
            }) as &dyn Fn(&mut Value),
        ),
        (
            "capture discovery: no $fixture_server document declares a server",
            &|case| {
                case["fixtures"]["documents"] = json!([]);
            },
        ),
        (
            "route /notice from_stage names no stage of the case",
            &|case| {
                let mut declared = server(case);
                declared["routes"][2]["from_stage"] = json!("tomorrow");
                case["fixtures"]["documents"][0]["document"] = declared;
            },
        ),
        ("a route sits under the MCP path /mcp", &|case| {
            let mut declared = server(case);
            declared["routes"][0]["path"] = json!("/mcp/health");
            case["fixtures"]["documents"][0]["document"] = declared;
        }),
        (
            "two $fixture_server documents declare an MCP service",
            &|case| {
                let second = case["fixtures"]["documents"][0].clone();
                case["fixtures"]["documents"]
                    .as_array_mut()
                    .unwrap()
                    .push(second);
            },
        ),
        (
            "a $fixture_server document is not a valid declaration",
            &|case| {
                case["fixtures"]["documents"][0]["document"]["port"] = json!(8080);
            },
        ),
        (
            "fixture document collection \"$fixture\" is no fixture the harness knows",
            &|case| {
                case["fixtures"]["documents"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"collection": "$fixture", "document": {}}));
            },
        ),
        (
            "stage connect: capture discovery: a $fixture_requests filter is an object of",
            &|case| {
                case["stages"][0]["capture"][1]["filter"] = json!({"path": {"_like": "/m%"}});
            },
        ),
        (
            "stage connect: capture services: \"$requests\" is no capture the harness knows",
            &|case| {
                case["stages"][0]["capture"][0]["collection"] = json!("$requests");
            },
        ),
        (
            "stage morning: capture morning_runs: a schedule fire has no seed document",
            &|case| {
                case["stages"][1]["capture"][0]["of_seed"] = json!(true);
            },
        ),
        (
            "stage morning: a $fire_schedule seed is not a valid declaration",
            &|case| {
                case["stages"][1]["seed"]["document"] = json!({"every": "morning"});
            },
        ),
        (
            "stage morning: a harness seed always expects its automation to run",
            &|case| {
                case["stages"][1]["expect_fire"] = json!(false);
                case["stages"][1]["settle"] = json!(false);
            },
        ),
        (
            "stage connect: continuation until must name a capture of a collection",
            &|case| {
                case["stages"][0]["continuation"] =
                    json!({"prompt": "Carry on.", "max": 1, "until": "discovery"});
            },
        ),
        (
            "stage quiet_seed: expect_fire: false needs deadline_secs > 60",
            &|case| {
                case["stages"].as_array_mut().unwrap().push(json!({
                    "stage_id": "quiet_seed",
                    "seed": {"collection": "Order", "document": {"id": "1"}},
                    "expect_fire": false,
                    "deadline_secs": 60,
                    "checks": [{"check": "captured_rows_count", "params": {"name": "x", "min": 0}, "tier": "acceptance"}]
                }));
            },
        ),
    ] {
        let problems = misused(edit);
        assert!(problems.contains(problem), "{problem}\n  in: {problems}");
    }

    let mut valid: Value = serde_json::from_str(EXAMPLE).unwrap();
    for deadline in [json!(61), Value::Null] {
        let mut with_quiet = valid.clone();
        with_quiet["stages"].as_array_mut().unwrap().push(json!({
            "stage_id": "quiet_seed",
            "seed": {"collection": "Order", "document": {"id": "1"}},
            "expect_fire": false,
            "deadline_secs": deadline,
            "checks": [{"check": "captured_rows_count", "params": {"name": "x", "min": 0}, "tier": "acceptance"}]
        }));
        assert_eq!(
            case_problems(&serde_json::from_value(with_quiet).unwrap(), None),
            Vec::<String>::new()
        );
    }
    valid["stages"].as_array_mut().unwrap().push(json!({
        "stage_id": "quiet_seed",
        "seed": {"collection": "Order", "document": {"id": "1"}},
        "expect_fire": false,
        "deadline_secs": 30,
        "checks": [{"check": "captured_rows_count", "params": {"name": "x", "min": 0}, "tier": "acceptance"}]
    }));
    assert!(case_problems(&serde_json::from_value(valid).unwrap(), None)
        .join("\n")
        .contains("expect_fire: false needs deadline_secs > 60"));
}

#[test]
fn a_multi_node_case_names_only_nodes_it_runs() {
    let peered = |edit: &dyn Fn(&mut Value)| {
        let mut case = json!({
            "case_id": "peered",
            "split": "train",
            "nodes": 2,
            "fixtures": {"documents": [
                {"collection": "Part", "document": {"sku": "a"}, "node": 1},
                {"collection": "Part", "document": {"sku": "b"}}
            ]},
            "stages": [{
                "stage_id": "write",
                "seed": {"collection": "Part", "document": {"sku": "c"}},
                "node": 0,
                "capture": [
                    {"kind": "documents", "name": "rows", "collection": "Part", "filter": {}, "node": 1},
                    {"kind": "schema", "name": "shape", "collections": ["Part"], "node": 1},
                    {"kind": "runs", "name": "fired", "node": 1}
                ],
                "checks": [{"check": "captured_rows_count", "params": {"name": "rows", "min": 1}, "tier": "acceptance"}]
            }]
        });
        edit(&mut case);
        case_problems(&serde_json::from_value(case).unwrap(), None)
    };
    assert_eq!(peered(&|_| {}), Vec::<String>::new());

    for nodes in [0, 1, 9] {
        let problems = peered(&|case| case["nodes"] = json!(nodes)).join("\n");
        assert!(
            problems.contains(&format!(
                "nodes is {nodes}; a multi-node case declares 2 to 8 nodes"
            )),
            "{problems}"
        );
    }
    assert_eq!(
        peered(&|case| case["nodes"] = json!(8)),
        Vec::<String>::new()
    );

    for (problem, edit) in [
        (
            "stage write names node 2; the case runs 2 node(s), numbered from 0",
            &(|case: &mut Value| case["stages"][0]["node"] = json!(2)) as &dyn Fn(&mut Value),
        ),
        (
            "stage write: capture rows names node 2",
            &|case: &mut Value| case["stages"][0]["capture"][0]["node"] = json!(2),
        ),
        (
            "stage write: capture shape names node 5",
            &|case: &mut Value| case["stages"][0]["capture"][1]["node"] = json!(5),
        ),
        (
            "stage write: capture fired names node 2",
            &|case: &mut Value| case["stages"][0]["capture"][2]["node"] = json!(2),
        ),
        ("fixture document Part names node 2", &|case: &mut Value| {
            case["fixtures"]["documents"][0]["node"] = json!(2)
        }),
        (
            "stage write: a seed is written on its stage's node",
            &|case: &mut Value| case["stages"][0]["seed"]["node"] = json!(0),
        ),
        (
            "stage write: capture rows names node 1; the case runs 1 node(s)",
            &|case: &mut Value| {
                case.as_object_mut().unwrap().remove("nodes");
            },
        ),
    ] {
        let problems = peered(edit).join("\n");
        assert!(problems.contains(problem), "{problem}\n  in: {problems}");
    }

    let shared: EvalFixtures = serde_json::from_value(json!({"documents": [
        {"collection": "Part", "document": {"sku": "s"}, "node": 3}
    ]}))
    .unwrap();
    let case: EvalCase = serde_json::from_value(json!({
        "case_id": "peered", "split": "train", "nodes": 2,
        "stages": [{"stage_id": "go", "prompt": "Go."}]
    }))
    .unwrap();
    assert_eq!(
        case_problems(&case, Some(&shared)),
        ["fixture document Part names node 3; the case runs 2 node(s), numbered from 0"]
    );
}
