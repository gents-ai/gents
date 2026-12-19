use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use gents_loop::tool::Tool;
use serde_json::json;

use super::BoundedWriteTool;
use gents_documents::{WriteToolDecl, WriteToolField, WriteToolFieldFill};
use gents_store::config_client::ConfigAccess;

#[test]
fn write_confirmation_matches_modeled_result() {
    gents_lean_vocab::families::household_datastore_write_confirmation::replay(|case| {
        let rows = if case.response_confirmed {
            json!([{ "_docID":"document" }])
        } else {
            json!([])
        };
        let response = json!({"data":{"add_ActionRequest":rows}});
        let confirmed = gents_store::graphql::created_doc_id(&response, "ActionRequest").is_ok();
        let mailbox = json!({"data":{"create_MailboxItem":if case.response_confirmed {
            json!([{ "_docID":"mailbox" }])
        } else { json!([]) }}});
        assert_eq!(
            gents_store::graphql::created_doc_id(&mailbox, "MailboxItem").is_ok(),
            confirmed,
            "{case:?}"
        );
        confirmed
    });
    for rows in [
        json!([{"_docID":""}]),
        json!([{"_docID":"a"},{"_docID":"b"}]),
    ] {
        assert!(gents_store::graphql::created_doc_id(
            &json!({"data":{"add_ActionRequest":rows}}),
            "ActionRequest"
        )
        .is_err());
    }
    for response in [
        json!({"data":{"add_ActionRequest":[{"_docID":"a"}]},"errors":[{"message":"failed"}]}),
        json!({"data":{"add_ActionRequest":[{"_docID":"a"}],"create_ActionRequest":[{"_docID":"a"}]}}),
    ] {
        assert!(gents_store::graphql::created_doc_id(&response, "ActionRequest").is_err());
    }
}

#[test]
fn native_input_admission_matches_lean() {
    gents_lean_vocab::families::contracts_write_input::replay::<String>(|case| {
        let base = match case.expected.as_str() {
            "text" => "String",
            "integer" => "Int",
            "number" => "Float64",
            "boolean" => "Boolean",
            other => panic!("unknown kind {other}"),
        };
        let schema = format!("{base}{}", if case.nullable { "" } else { "!" });
        let value = match case.actual.as_deref() {
            None => None,
            Some("text") => Some(json!("measurement")),
            Some("integer") => Some(json!(86)),
            Some("number") => Some(json!(0.5)),
            Some("boolean") => Some(json!(false)),
            Some("array") => Some(json!([1])),
            Some("object") => Some(json!({"x":1})),
            Some("null") => Some(json!(null)),
            other => panic!("unknown kind {other:?}"),
        };
        super::input::validate_input(&schema, case.required, case.filled, value.as_ref()).is_ok()
    });
}

async fn node_with_actionrequest() -> Arc<EmbeddedNode> {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection(
        r#"
        type ActionRequest {
            drift_sig: String
            summary: String
            status: String
            run_id: String
            expected_total: String
        }
    "#,
    )
    .await
    .unwrap();
    node
}

fn decl() -> WriteToolDecl {
    WriteToolDecl {
        notification: None,
        tool_name: "request_action".into(),
        collection: "ActionRequest".into(),
        description: "Emit one ActionRequest.".into(),
        fields: vec![
            WriteToolField {
                name: "drift_sig".into(),
                required: true,
                fill: None,
            },
            WriteToolField {
                name: "summary".into(),
                required: true,
                fill: None,
            },
            WriteToolField {
                name: "status".into(),
                required: false,
                fill: None,
            },
        ],
        output_obligation: None,
        key_fields: None,
    }
}

#[nuclei::test]
async fn rejects_raw_mailbox_writer_even_when_declaration_is_canonical() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    let tool = BoundedWriteTool::new(
        ConfigAccess::local(node),
        gents_documents::mailbox_write_decl::canonical_mailbox_write_decl(),
    );
    assert!(!tool.is_well_formed());
}

#[nuclei::test]
async fn writes_one_bounded_doc() {
    let node = node_with_actionrequest().await;
    let tool = BoundedWriteTool::new(ConfigAccess::local(Arc::clone(&node)), decl());
    let out = Tool::call(
        &tool,
        serde_json::from_value(json!({
            "drift_sig": "abc", "summary": "stale host doc", "status": "open"
        }))
        .unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    assert!(out.contains("ActionRequest"));
    let resp = node
        .execute("{ ActionRequest { drift_sig summary status } }")
        .await;
    let rows = resp
        .data
        .unwrap()
        .get("ActionRequest")
        .unwrap()
        .as_array()
        .unwrap()
        .len();
    assert_eq!(rows, 1);
}

#[nuclei::test]
async fn writes_native_measurements_without_string_coercion() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection("type HostMeasurement { disk: Int healthy: Boolean }")
        .await
        .unwrap();
    let declaration = WriteToolDecl {
        notification: None,
        tool_name: "record_measurement".into(),
        collection: "HostMeasurement".into(),
        description: "Record measured host state".into(),
        fields: ["disk", "healthy"]
            .into_iter()
            .map(|name| WriteToolField {
                name: name.into(),
                required: true,
                fill: None,
            })
            .collect(),
        output_obligation: None,
        key_fields: None,
    };
    let tool = BoundedWriteTool::new(ConfigAccess::local(node.clone()), declaration);
    Tool::call(
        &tool,
        serde_json::from_value(json!({"disk":86,"healthy":false})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let response = node.execute("{ HostMeasurement { disk healthy } }").await;
    assert!(!response.has_errors());
    assert_eq!(
        response.data.unwrap()["HostMeasurement"][0],
        json!({"disk":86,"healthy":false})
    );
}

#[nuclei::test]
async fn rejects_missing_required_and_undeclared_fields() {
    let node = node_with_actionrequest().await;
    let tool = BoundedWriteTool::new(ConfigAccess::local(node), decl());
    assert!(Tool::call(
        &tool,
        serde_json::from_value(json!({ "summary": "x" })).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .is_err());
    assert!(Tool::call(
        &tool,
        serde_json::from_value(json!({
            "drift_sig": "a", "summary": "b", "evil": "1"
        }))
        .unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .is_err());
}

#[nuclei::test]
async fn empty_field_declaration_reports_the_surface_contract_without_writing() {
    let node = node_with_actionrequest().await;
    let mut declaration = decl();
    declaration.fields.clear();
    let tool = BoundedWriteTool::new(ConfigAccess::local(Arc::clone(&node)), declaration)
        .declared_by(Some("ingest".into()));
    let definition = Tool::definition(&tool, String::new()).await;
    assert_eq!(definition.parameters["properties"], json!({}));
    let error = Tool::call(
        &tool,
        serde_json::from_value(json!({"summary":"queued"})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    for detail in [
        "empty fields permits none",
        "Schema fields are not inherited",
        r#"surface "ingest", entry "request_action""#,
        "next request",
    ] {
        assert!(error.contains(detail), "{error}");
    }
    let rows = gents_store::config_client::ConfigAccess::local(node)
        .execute("{ ActionRequest { _docID } }")
        .await
        .unwrap();
    assert_eq!(rows["data"]["ActionRequest"], json!([]));
}

#[nuclei::test]
async fn advertised_name_and_required_array_come_from_decl() {
    let node = node_with_actionrequest().await;
    let tool = BoundedWriteTool::new(ConfigAccess::local(node), decl());

    assert_eq!(Tool::name(&tool), "request_action");

    let def = Tool::definition(&tool, String::new()).await;
    assert_eq!(def.name, "request_action");
    assert_eq!(def.description, "Creates a new ActionRequest record; this can trigger automation watching that collection. Emit one ActionRequest.");

    let required = def.parameters["required"].as_array().unwrap();
    assert!(required.iter().any(|v| v == "drift_sig"));
    assert!(required.iter().any(|v| v == "summary"));
    assert!(!required.iter().any(|v| v == "status"));

    let props = def.parameters["properties"].as_object().unwrap();
    assert!(props.contains_key("drift_sig"));
    assert!(props.contains_key("summary"));
    assert!(props.contains_key("status"));
}

#[nuclei::test]
async fn runtime_backstop_rejects_invalid_graphql_identifiers() {
    let node = node_with_actionrequest().await;
    let mut empty_collection = decl();
    empty_collection.collection.clear();
    let mut bad_collection = decl();
    bad_collection.collection = "ActionRequest) { _docID } mutation {".into();
    let mut bad_field = decl();
    bad_field.fields[0].name = "drift_sig: \"injected\"".into();

    for declaration in [empty_collection, bad_collection, bad_field] {
        let result = Tool::call(
            &BoundedWriteTool::new(ConfigAccess::local(Arc::clone(&node)), declaration),
            serde_json::from_value(json!({ "drift_sig": "a", "summary": "b" })).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await;
        assert!(result.is_err(), "runtime must reject invalid identifiers");
    }
}

#[nuclei::test]
async fn rejects_decl_with_non_identifier_field_name() {
    let node = node_with_actionrequest().await;
    let bad = WriteToolDecl {
        notification: None,
        tool_name: "broken".into(),
        collection: "ActionRequest".into(),
        description: "field name breaks out of identifier position".into(),
        fields: vec![WriteToolField {
            name: "summary\" }) { _docID } } mutation evil { drop(input: { x".into(),
            required: false,
            fill: None,
        }],
        output_obligation: None,
        key_fields: None,
    };
    let tool = BoundedWriteTool::new(ConfigAccess::local(node), bad);
    assert!(Tool::call(
        &tool,
        serde_json::from_value(json!({})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default()
    )
    .await
    .is_err());
}

#[nuclei::test]
async fn bounded_writes_follow_the_datastore_write_model() {
    const CORRELATION: &str = "run-42";
    for case in
        gents_lean_vocab::families::datastore_write_tool_call::cases::<String, String, String>()
    {
        let input = &case.input;
        let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
        node.add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(&format!(
            "type {} {{ drift_sig: String summary: String status: String run_id: String expected_total: String }}",
            input.collection
        )))
        .await
        .unwrap();
        let fields = input
            .fields
            .iter()
            .map(|field| WriteToolField {
                name: field.name.clone(),
                required: field.required,
                fill: match field.fill.as_str() {
                    "caller" => None,
                    "correlation" => Some(WriteToolFieldFill::Correlation),
                    "source_field" => Some(WriteToolFieldFill::SourceField(field.name.clone())),
                    other => panic!("unknown fill {other}"),
                },
            })
            .collect::<Vec<_>>();
        let tool = BoundedWriteTool::new(
            ConfigAccess::local(Arc::clone(&node)),
            WriteToolDecl {
                notification: None,
                tool_name: "write_result".into(),
                collection: input.collection.clone(),
                description: "write a correlated result".into(),
                fields: fields.clone(),
                output_obligation: None,
                key_fields: None,
            },
        )
        .declared_by(input.surface.clone());
        let definition = Tool::definition(&tool, String::new()).await;
        let properties = definition.parameters["properties"].as_object().unwrap();
        assert!(
            properties
                .keys()
                .all(|key| fields.iter().any(|field| &field.name == key)),
            "{definition:?}"
        );
        let exposed = fields
            .iter()
            .filter(|field| properties.contains_key(&field.name))
            .map(|field| field.name.clone())
            .collect();
        let arguments = input
            .supplied
            .iter()
            .map(|key| (key.clone(), json!(format!("{key}-value"))))
            .collect::<serde_json::Map<_, _>>();
        let captured = input
            .captured
            .iter()
            .map(|entry| {
                let value = if entry.non_empty {
                    format!("captured-{}", entry.name)
                } else {
                    "   ".to_string()
                };
                (entry.name.clone(), value)
            })
            .collect();
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            correlation: input.correlation.then(|| CORRELATION.to_string()),
            source_fields: captured,
            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
        }
        .call();
        let result = Tool::call(&tool, super::BoundedWriteParams(arguments), &scope_call).await;
        let selection = format!(
            "{{ {} {{ _docID {} }} }}",
            input.collection,
            fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        );
        let rows = node.execute(&selection).await.data.unwrap()[input.collection.as_str()]
            .as_array()
            .unwrap()
            .clone();
        assert!(rows.len() <= 1, "{rows:?}");
        let outcome = match &result {
            Ok(receipt) => {
                let receipt: serde_json::Value = serde_json::from_str(receipt).unwrap();
                let row = rows.first().expect("a written receipt names a stored row");
                assert_eq!(receipt["document_id"], row["_docID"], "{receipt}");
                for field in &fields {
                    assert_eq!(
                        receipt["document"][&field.name], row[&field.name],
                        "{receipt}"
                    );
                }
                "written"
            }
            Err(error) => {
                let text = error.to_string();
                assert!(rows.is_empty(), "{text}: {rows:?}");
                if let Some(field) = fields
                    .iter()
                    .find(|field| field.fill.is_some() && input.supplied.contains(&field.name))
                    .filter(|_| text.contains("is runtime-filled"))
                {
                    assert_eq!(
                        text,
                        gents_documents::runtime_filled_refusal(
                            "field",
                            &field.name,
                            "write_result",
                            input.surface.as_deref(),
                            field.fill.as_ref().unwrap(),
                        )
                    );
                    assert!(
                        text.contains("remove fill") && text.contains("next request"),
                        "{text}"
                    );
                    if let Some(surface) = &input.surface {
                        assert!(
                            text.contains(&format!(r#"surface "{surface}", entry "write_result""#)),
                            "{text}"
                        );
                    }
                    if field.fill == Some(WriteToolFieldFill::Correlation) {
                        assert!(text.contains("request/trigger correlation ID"), "{text}");
                    }
                    "refused_runtime_filled"
                } else if text.contains("is protected") {
                    "refused_protected"
                } else if text.contains("requires a non-empty correlation")
                    || text.contains("requires source field")
                    || text.contains("requires non-empty source field")
                {
                    "refused_uncorrelated"
                } else if text.contains("invalid field") {
                    "refused_invalid"
                } else {
                    panic!("{input:?}: {text}")
                }
            }
        };
        let written = rows.first().map(|row| {
            fields
                .iter()
                .map(|field| {
                    let value = &row[&field.name];
                    if value.is_null() {
                        "absent"
                    } else if *value == json!(format!("{}-value", field.name)) {
                        "caller"
                    } else if *value == json!(CORRELATION) {
                        "correlation"
                    } else if *value == json!(format!("captured-{}", field.name)) {
                        "source_field"
                    } else {
                        panic!("{input:?}: unexpected stored {value}")
                    }
                    .to_string()
                })
                .collect()
        });
        case.check(
            gents_lean_vocab::families::datastore_write_tool_call::Output {
                well_formed: tool.is_well_formed(),
                exposed,
                outcome: outcome.to_string(),
                written,
            },
        );
    }
}

#[nuclei::test]
async fn native_schema_and_receipts_preserve_lists_json_and_null() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection(
        "type TypedRecord { count: Int flag: Boolean score: Float64 labels: [String] data: JSON }",
    )
    .await
    .unwrap();
    let tool = BoundedWriteTool::new(
        ConfigAccess::local(node.clone()),
        WriteToolDecl {
            notification: None,
            tool_name: "record_typed".into(),
            collection: "TypedRecord".into(),
            description: "Record typed data".into(),
            output_obligation: None,
            fields: ["count", "flag", "score", "labels", "data"]
                .into_iter()
                .map(|name| WriteToolField {
                    name: name.into(),
                    required: true,
                    fill: None,
                })
                .collect(),
            key_fields: None,
        },
    );
    let definition = Tool::definition(&tool, String::new()).await;
    assert_eq!(
        definition.parameters["properties"]["count"]["type"],
        json!(["integer", "null"])
    );
    assert_eq!(
        definition.parameters["properties"]["flag"]["type"],
        json!(["boolean", "null"])
    );
    let args = json!({"count":86,"flag":false,"score":0.5,"labels":["quoted\"\nlabel"],"data":{"measured":true,"readings":[1,2]}});
    let receipt = Tool::call(
        &tool,
        serde_json::from_value(args.clone()).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let receipt: serde_json::Value = serde_json::from_str(&receipt).unwrap();
    for (field, value) in args.as_object().unwrap() {
        assert_eq!(&receipt["document"][field], value, "{field}");
    }
    let args = json!({"count":null,"flag":null,"score":null,"labels":[],"data":null});
    let receipt = Tool::call(
        &tool,
        serde_json::from_value(args).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let receipt: serde_json::Value = serde_json::from_str(&receipt).unwrap();
    assert!(receipt["document"]["count"].is_null());
    assert!(receipt["document"]["labels"].is_null());
    assert!(super::input::literal("JSON", &json!({"bad-key":1})).is_err());
    assert!(super::input::literal("JSON", &json!([])).is_err());
    assert!(super::input::literal("JSON", &json!({"nested": [1, []]})).is_err());
}

#[nuclei::test]
async fn count_field_type_decides_whether_a_refused_obligation_can_register() {
    use gents_documents::{WriteToolOutputObligation, WriteToolOutputObligationScope};

    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection(
        r#"
        type CountOwner {
            flag: Boolean
            labels: [String]
            tallies: [CountTally]
        }
        type CountTally {
            label: String
            owner: CountOwner @primary
        }
    "#,
    )
    .await
    .unwrap();

    let tool_for = |collection: &str, field: &str| {
        BoundedWriteTool::new(
            ConfigAccess::local(Arc::clone(&node)),
            WriteToolDecl {
                notification: None,
                tool_name: "record_tally".into(),
                collection: collection.into(),
                description: "Record one tally.".into(),
                fields: vec![WriteToolField {
                    name: field.into(),
                    required: true,
                    fill: None,
                }],
                output_obligation: Some(WriteToolOutputObligation {
                    scope: WriteToolOutputObligationScope::Request,
                    minimum_writes: 1,
                    expected_count_field: Some(field.into()),
                }),
                key_fields: None,
            },
        )
    };

    for field in ["flag", "labels"] {
        let tool = tool_for("CountOwner", field);
        let schema = tool.field_types().unwrap()[field].clone();
        assert!(
            !gents_store::config_client::schema_introspection::can_hold_canonical_count(&schema),
            "`{field}` is `{schema}`, which publication refuses"
        );
        assert!(
            tool.is_well_formed(),
            "`{field}` is `{schema}`, which resolves an argument schema"
        );
    }

    for (collection, field) in [("CountTally", "owner"), ("CountOwner", "tallies")] {
        let tool = tool_for(collection, field);
        assert!(
            !tool.is_well_formed(),
            "relation-typed `{collection}.{field}` resolves no argument schema"
        );
        let error = tool.ensure_well_formed().unwrap_err();
        assert!(
            format!("{error:#}").contains("unsupported bounded write field type `Object`"),
            "{error:#}"
        );
    }

    let absent = tool_for("CountOwner", "missing_total");
    assert!(!absent.is_well_formed());
    let error = absent.ensure_well_formed().unwrap_err();
    assert!(
        format!("{error:#}").contains("field `missing_total` is absent from `CountOwner`"),
        "{error:#}"
    );
}

/// Premise evidence for the ledger row `boundary.count-carrier.non-null-id`.
#[nuclei::test]
async fn defradb_refuses_a_non_null_id_count_carrier() {
    let node = gents_store::test_support::node_builder()
        .build()
        .await
        .unwrap();
    let error = node
        .add_collection("type CountCarrierNonNullId { count: ID! }")
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("NonNull fields are not currently supported"),
        "{error:#}"
    );
}

#[nuclei::test]
async fn count_carriers_store_as_the_count_carrier_model() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    let maximum = gents_documents::automation::MAX_EVENT_TRIGGER_GROUP_DOCS;
    for (index, case) in gents_lean_vocab::families::count_carrier_storage::cases()
        .into_iter()
        .enumerate()
    {
        let schema = case.input.schema.as_str();
        let collection = format!("CountCarrier{index}");
        node.add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(&format!("type {collection} {{ count: {schema} }}")),
        )
        .await
        .unwrap();
        let declaration = WriteToolDecl {
            notification: None,
            tool_name: format!("write_count_{index}"),
            collection: collection.clone(),
            description: "Persist a count carrier".into(),
            fields: vec![WriteToolField {
                name: "count".into(),
                required: true,
                fill: None,
            }],
            output_obligation: None,
            key_fields: None,
        };
        let tool = BoundedWriteTool::new(
            ConfigAccess::local_as(
                node.clone(),
                identity::Did::new(node.node_identity_did().unwrap()).unwrap(),
            ),
            declaration,
        );
        let input: serde_json::Value = match case.input.probe.kind.as_str() {
            "text" => serde_json::Value::String(case.input.probe.spelling.clone()),
            _ => serde_json::from_str(&case.input.probe.spelling).unwrap(),
        };
        Tool::call(
            &tool,
            serde_json::from_value(json!({"count": input})).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_or_else(|error| panic!("{schema}: {error:#}"));
        let query = format!("{{ {collection} {{ count }} }}");
        let response = gents_store::graphql::graphql_with_transaction_retry(
            &node,
            &query,
            "read count carrier",
        )
        .await
        .unwrap();
        assert!(!response.has_errors(), "{schema}: {:?}", response.errors);
        let output = response.data.as_ref().unwrap()[&collection][0]["count"].clone();
        let introspection = gents_store::graphql::graphql_with_transaction_retry(
            &node,
            &gents_store::config_client::schema_introspection::introspection_query(&collection)
                .unwrap(),
            "introspect count carrier",
        )
        .await
        .unwrap();
        let decoded = gents_store::config_client::schema_introspection::parse_collection_schema(
            introspection.data.as_ref(),
        )
        .unwrap();
        let field = decoded
            .fields
            .iter()
            .find(|field| field.name == "count")
            .unwrap();
        let introspected =
            gents_store::config_client::schema_introspection::can_hold_canonical_count(
                field.named_type(),
            );
        let decimal_admitted = input == json!("10")
            || Tool::call(
                &tool,
                serde_json::from_value(json!({"count":"10"})).unwrap(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .is_ok();
        case.check(
            gents_lean_vocab::families::count_carrier_storage::StorageOutput {
                argument: gents_store::graphql::canonical_positive_count(&input, maximum)
                    .map(|count| count as u64),
                stored: gents_store::graphql::canonical_positive_count(&output, maximum)
                    .map(|count| count as u64),
                introspected,
                decimal_admitted,
            },
        );
    }
}

#[nuclei::test]
async fn integer_fields_take_count_text_as_the_count_carrier_model() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    let mut tools = rapidhash::RapidHashMap::default();
    for case in gents_lean_vocab::families::count_carrier_integer_text::cases() {
        let schema = case.input.schema.clone();
        if !tools.contains_key(&schema) {
            let collection = format!("CountText{}", tools.len());
            node.add_collection(
                &gents_protocol::schemas::HomePolicyIds::node_store()
                    .render(&format!("type {collection} {{ count: {schema} }}")),
            )
            .await
            .unwrap();
            let tool = BoundedWriteTool::new(
                ConfigAccess::local_as(
                    node.clone(),
                    identity::Did::new(node.node_identity_did().unwrap()).unwrap(),
                ),
                WriteToolDecl {
                    notification: None,
                    tool_name: format!("write_count_text_{}", tools.len()),
                    collection,
                    description: "Persist a count carrier".into(),
                    fields: vec![WriteToolField {
                        name: "count".into(),
                        required: true,
                        fill: None,
                    }],
                    output_obligation: None,
                    key_fields: None,
                },
            );
            tools.insert(schema.clone(), tool);
        }
        let admitted = Tool::call(
            &tools[&schema],
            serde_json::from_value(json!({"count": case.input.text})).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .is_ok();
        case.check(admitted);
    }
}

#[test]
fn write_grant_guidance_names_the_call_that_keeps_the_callers_datastore_group() {
    let group: gents_documents::DatastoreTools = serde_json::from_value(json!({
        "enable_defra_query": true,
        "write_collections": ["Kept"],
    }))
    .unwrap();
    let names = ["Board".to_owned()];
    let held = super::write_grant_guidance(true, Some(&group), &names, false);
    assert_eq!(held["writable"], false);
    assert_eq!(held["next_call"]["tool"], "config");
    assert_eq!(
        held["next_call"]["args"]["argv"],
        json!(["tools", "update"])
    );
    let set = &held["next_call"]["args"]["set"]["datastore"];
    assert_eq!(set["write_collections"], json!(["Kept", "Board"]));
    assert_eq!(
        set["enable_defra_query"], true,
        "the group is sent back whole"
    );
    let how = held["how"].as_str().unwrap();
    assert!(
        how.contains("next top-level tool call") && !how.contains("in your next turn"),
        "{how}"
    );

    let unknown_group = super::write_grant_guidance(true, None, &names, false);
    assert_eq!(
        unknown_group["next_call"],
        json!({"tool": "config", "args": {"argv": ["tools", "get"]}})
    );
    let unknown_how = unknown_group["how"].as_str().unwrap();
    assert!(
        unknown_how.contains("First read your current Tools")
            && !unknown_how.contains("Add it with next_call"),
        "{unknown_how}"
    );

    // When collection is omitted, never emit an unchanged tools update.
    let no_collection = super::write_grant_guidance(true, Some(&group), &[], false);
    assert_eq!(no_collection["writable"], false);
    assert_eq!(
        no_collection["next_call"],
        json!({"tool": "config", "args": {"argv": ["help", "tools"]}})
    );

    let unheld = super::write_grant_guidance(false, Some(&group), &names, false);
    assert!(unheld.get("next_call").is_none(), "{unheld}");
    assert!(unheld["how"]
        .as_str()
        .unwrap()
        .contains("you do not hold the tools category"));

    let granted = super::write_grant_guidance(false, Some(&group), &["Kept".to_owned()], true);
    assert_eq!(granted["writable"], true);

    let denied_despite_saved =
        super::write_grant_guidance(true, Some(&group), &["Kept".to_owned()], false);
    assert_eq!(denied_despite_saved["writable"], false);
    assert!(denied_despite_saved.get("next_call").is_none());
}

#[nuclei::test]
async fn upserts_follow_the_datastore_upsert_model() {
    let mut store = crate::test_support::MixedSigningStore::new(
        "type UpsertSetting { owner: String theme: String }",
    )
    .await;
    let writer_did = store.agent_did(0);
    let cases = gents_lean_vocab::families::datastore_upsert_write::cases::<String, String>();
    let existing = |case: &str| -> &'static [&'static str] {
        match case {
            "none" => &[],
            "mine" => &["writer"],
            "foreign" => &["other"],
            "unsigned" => &["unsigned"],
            "several" => &["writer", "writer"],
            existing => panic!("unknown existing {existing}"),
        }
    };
    for signing in [false, true] {
        store.reopen(signing).await;
        for (index, case) in cases.iter().enumerate() {
            for (copy, who) in existing(&case.input.existing).iter().enumerate() {
                let access = match (*who, signing) {
                    ("writer", true) => store.agent_access(0),
                    ("other", true) => store.agent_access(1),
                    ("unsigned", false) => store.unsigned_access(),
                    _ => continue,
                };
                access
                    .write(
                        "test.upsert_setting",
                        &format!(
                            r#"mutation {{ add_UpsertSetting(input: {{owner: "owner-{index}", theme: "light-{copy}"}}) {{ _docID }} }}"#
                        ),
                    )
                    .await
                    .unwrap();
            }
        }
    }
    let node = store.node().clone();
    let rows = |owner: String| {
        let node = node.clone();
        async move {
            let response = ConfigAccess::local(node)
                .execute(&format!(
                    r#"{{ UpsertSetting(filter: {{owner: {{_eq: "{owner}"}}}}) {{ _docID theme }} }}"#
                ))
                .await
                .unwrap();
            response["data"]["UpsertSetting"]
                .as_array()
                .unwrap()
                .clone()
        }
    };
    let tool = BoundedWriteTool::new(
        store.agent_access(0),
        WriteToolDecl {
            notification: None,
            tool_name: "save_setting".into(),
            collection: "UpsertSetting".into(),
            description: String::new(),
            fields: ["owner", "theme"]
                .into_iter()
                .map(|name| WriteToolField {
                    name: name.into(),
                    required: false,
                    fill: None,
                })
                .collect(),
            output_obligation: None,
            key_fields: Some(vec!["owner".into()]),
        },
    );
    for (index, case) in cases.into_iter().enumerate() {
        let owner = format!("owner-{index}");
        let before = rows(owner.clone()).await;
        let mut args = serde_json::Map::new();
        if case.input.keyed {
            args.insert("owner".into(), json!(owner));
        }
        args.insert("theme".into(), json!("dark"));
        let outcome = match Tool::call(
            &tool,
            super::BoundedWriteParams(args),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        {
            Ok(output) => {
                let output: serde_json::Value = serde_json::from_str(&output).unwrap();
                let after = rows(owner.clone()).await;
                let written = output["written"].as_str().unwrap().to_owned();
                match written.as_str() {
                    "created" => assert_eq!(after.len(), before.len() + 1, "{output}"),
                    "updated" => {
                        assert_eq!(after.len(), before.len(), "{output}");
                        assert_eq!(after[0]["_docID"], output["document_id"]);
                        assert_eq!(after[0]["theme"], "dark");
                        let doc_id = output["document_id"].as_str().unwrap();
                        let signers = gents_store::provenance::document_signers(
                            &ConfigAccess::local(node.clone()),
                            doc_id,
                        )
                        .await
                        .unwrap();
                        assert!(!signers.unsigned, "{signers:?}");
                        assert_eq!(
                            signers.writers,
                            std::collections::BTreeSet::from([writer_did.clone()])
                        );
                    }
                    written => panic!("unknown written {written}"),
                }
                written
            }
            Err(error) => {
                assert_eq!(rows(owner.clone()).await, before);
                let message = error.to_string();
                if message.contains("give `owner` a value") {
                    "refused_missing_key".to_owned()
                } else if message.contains("updates only a document its writer signed") {
                    "refused_foreign".to_owned()
                } else if message.contains("updates exactly one") {
                    "refused_ambiguous".to_owned()
                } else {
                    panic!("unexpected refusal {message}")
                }
            }
        };
        case.check(outcome);
    }
    drop(tool);
    store.shutdown().await;
}

#[test]
fn filled_scalar_decoding_follows_the_session_source_field_fill_model() {
    use gents_lean_vocab::families::session_source_field_fill_decode_admitted as wire;

    let normalized = super::filled_value("Float32", "1.234567890123456".into()).unwrap();
    assert_eq!(
        normalized.as_f64(),
        Some(document::encoding::widen_f32(1.234567890123456_f64 as f32))
    );

    wire::replay(|input: &wire::Input<String, String>| {
        let schemas: &[&str] = match input.schema.as_str() {
            "string_like" => &["String", "ID", "DateTime", "Blob", "String!"],
            "int" => &["Int", "Int!"],
            "float32" => &["Float32", "Float32!"],
            "float64" => &["Float", "Float64", "Float!"],
            "boolean" => &["Boolean", "Boolean!"],
            "unsupported" => &["JSON", "[Float]"],
            other => panic!("unknown target schema {other}"),
        };
        let samples: &[&str] = match input.captured.as_str() {
            "text" => &["pkt-1"],
            "non_json_number" => &[" 42 ", "+42", "0042", ".5", "12.", "00.5"],
            "integer_exact_float32" => &["42", "-7", "0", "16777216"],
            "integer_only_exact_float64" => &["16777217", "9007199254740991"],
            "integer_lossy_float64" => &["9007199254740993"],
            "integer_out_of_i64" => &["18446744073709551615"],
            "zero_float" => &["0.0", "-0.0"],
            "decimal_float32" => &["12.5", "-4.25", "0.1", "1e-7"],
            "float64_only_overflow_float32" => &["1e39"],
            "float64_only_underflow_float32" => &["1e-60"],
            "underflow_float64" => &["1e-400"],
            "non_finite_float" => &["NaN", "inf", "-inf"],
            "boolean" => &["true", "false"],
            other => panic!("unknown captured text {other}"),
        };
        let first = super::filled_value(schemas[0], samples[0].to_owned()).is_ok();
        for &schema in schemas {
            for &sample in samples {
                let actual = super::filled_value(schema, sample.to_owned()).is_ok();
                assert_eq!(
                    actual, first,
                    "schema {schema:?} / sample {sample:?} disagreed with representative {:?} / {:?}",
                    schemas[0], samples[0]
                );
            }
        }
        first
    });
}

#[nuclei::test]
async fn query_filter_disposition_follows_the_session_source_field_fill_model() {
    use gents_lean_vocab::families::session_source_field_fill_query_filter_disposition as wire;

    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection(
        &gents_protocol::schemas::HomePolicyIds::node_store()
            .render("type ScopedPacket { packet_id: String }"),
    )
    .await
    .unwrap();
    gents_store::config_client::ConfigAccess::write_local(
        &node,
        "test.scoped_packet.seed",
        r#"mutation {
            a: add_ScopedPacket(input: { packet_id: "pkt-1" }) { _docID }
            b: add_ScopedPacket(input: { packet_id: "pkt-2" }) { _docID }
        }"#,
    )
    .await
    .unwrap();

    for case in wire::cases::<String, String, String>() {
        let filter_field = match case.input.role.as_str() {
            "optional_caller" => WriteToolField {
                name: "packet_id".into(),
                required: false,
                fill: None,
            },
            "required_caller" => WriteToolField {
                name: "packet_id".into(),
                required: true,
                fill: None,
            },
            "runtime_filled" => WriteToolField {
                name: "packet_id".into(),
                required: false,
                fill: Some(WriteToolFieldFill::SourceField("packet_id".into())),
            },
            other => panic!("unknown filter role {other}"),
        };
        let tool = crate::defra_tools::defra_query::BoundedQueryTool::new(
            ConfigAccess::local(node.clone()),
            gents_documents::QueryToolDecl {
                tool_name: "query_scoped_packets".into(),
                collection: "ScopedPacket".into(),
                description: "Query scoped packets".into(),
                fields: vec!["packet_id".into()],
                filter_fields: vec![filter_field],
            },
        );
        let mut args = serde_json::Map::from_iter([("fields".into(), json!(["packet_id"]))]);
        let mut source_fields = std::collections::BTreeMap::new();
        match (case.input.role.as_str(), case.input.value.as_str()) {
            ("runtime_filled", "missing") => {}
            ("runtime_filled", "blank") => {
                source_fields.insert("packet_id".into(), "   ".into());
            }
            ("runtime_filled", "non_blank") => {
                source_fields.insert("packet_id".into(), "pkt-1".into());
            }
            (_, "missing") => {}
            (_, "blank") => {
                args.insert("packet_id".into(), json!("   "));
            }
            (_, "non_blank") => {
                args.insert("packet_id".into(), json!("pkt-1"));
            }
            other => panic!("unexpected filter case {other:?}"),
        }
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            source_fields,
            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
        }
        .call();
        let observed = match Tool::call(
            &tool,
            crate::defra_tools::defra_query::bounded::BoundedQueryParams(args),
            &scope_call,
        )
        .await
        {
            Ok(output) => {
                let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
                match parsed["count"].as_u64().unwrap() {
                    1 => "apply",
                    2 => "omit",
                    other => panic!("unexpected row count {other}: {parsed}"),
                }
            }
            Err(error) => {
                let text = error.to_string();
                if text.contains("runtime-filled filter `packet_id`")
                    && text.contains("must be non-empty")
                {
                    "refuse_blank_filled"
                } else if text.contains("required filter `packet_id` missing")
                    || text.contains("requires source field `packet_id`")
                {
                    "refuse_missing"
                } else {
                    panic!("unexpected filter refusal: {text}")
                }
            }
        };
        case.check(observed.to_owned());
    }
}

#[nuclei::test]
async fn runtime_filled_float_and_scalar_fields_write_and_query_typed_columns() {
    let mut store = crate::test_support::MixedSigningStore::new(
        "type AxleAssessment { packet_id: String ambient: Float sensor: Float32 delta: Float count: Int calibrated: Boolean run_id: String status: String }",
    )
    .await;
    store.reopen(true).await;
    let access = store.agent_access(0);

    let write_tool = BoundedWriteTool::new(
        access.clone(),
        WriteToolDecl {
            notification: None,
            tool_name: "record_assessment".into(),
            collection: "AxleAssessment".into(),
            description: "Record axle temperature assessment".into(),
            fields: vec![
                WriteToolField {
                    name: "packet_id".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::SourceField("packet_id".into())),
                },
                WriteToolField {
                    name: "ambient".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::SourceField("ambient".into())),
                },
                WriteToolField {
                    name: "sensor".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::SourceField("sensor".into())),
                },
                WriteToolField {
                    name: "delta".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::SourceField("delta".into())),
                },
                WriteToolField {
                    name: "count".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::SourceField("count".into())),
                },
                WriteToolField {
                    name: "calibrated".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::SourceField("calibrated".into())),
                },
                WriteToolField {
                    name: "run_id".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Correlation),
                },
                WriteToolField {
                    name: "status".into(),
                    required: true,
                    fill: None,
                },
            ],
            output_obligation: None,
            key_fields: Some(vec!["packet_id".into(), "ambient".into(), "sensor".into()]),
        },
    );
    let query_tool = crate::defra_tools::defra_query::BoundedQueryTool::new(
        access,
        gents_documents::QueryToolDecl {
            tool_name: "query_assessments".into(),
            collection: "AxleAssessment".into(),
            description: "Query axle assessments at the triggering ambient temperature".into(),
            fields: vec![
                "packet_id".into(),
                "ambient".into(),
                "sensor".into(),
                "delta".into(),
                "count".into(),
                "calibrated".into(),
                "run_id".into(),
                "status".into(),
            ],
            filter_fields: vec![
                WriteToolField {
                    name: "ambient".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::SourceField("ambient".into())),
                },
                WriteToolField {
                    name: "sensor".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::SourceField("sensor".into())),
                },
                WriteToolField {
                    name: "count".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::SourceField("count".into())),
                },
                WriteToolField {
                    name: "calibrated".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::SourceField("calibrated".into())),
                },
                WriteToolField {
                    name: "run_id".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Correlation),
                },
            ],
        },
    );

    let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
        correlation: Some("001".into()),
        source_fields: [
            ("packet_id".into(), "pkt-1".into()),
            ("ambient".into(), "12.5".into()),
            ("sensor".into(), "1.234567890123456".into()),
            ("delta".into(), "-4.25".into()),
            ("count".into(), "42".into()),
            ("calibrated".into(), "true".into()),
        ]
        .into(),
        ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            nuclei::sync::CancellationToken::new(),
        )
    }
    .call();

    let created: serde_json::Value = serde_json::from_str(
        &Tool::call(
            &write_tool,
            super::BoundedWriteParams(json!({"status": "nominal"}).as_object().unwrap().clone()),
            &scope_call,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(created["written"], json!("created"));
    assert_eq!(created["document"]["packet_id"], json!("pkt-1"));
    assert_eq!(created["document"]["ambient"], json!(12.5));
    assert_eq!(
        created["document"]["sensor"].as_f64(),
        Some(document::encoding::widen_f32(1.234567890123456_f64 as f32))
    );
    assert_eq!(created["document"]["delta"], json!(-4.25));
    assert_eq!(created["document"]["count"], json!(42));
    assert_eq!(created["document"]["calibrated"], json!(true));
    assert_eq!(created["document"]["run_id"], json!("001"));
    assert_eq!(created["document"]["status"], json!("nominal"));

    let updated: serde_json::Value = serde_json::from_str(
        &Tool::call(
            &write_tool,
            super::BoundedWriteParams(json!({"status": "updated"}).as_object().unwrap().clone()),
            &scope_call,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(updated["written"], json!("updated"));
    assert_eq!(updated["document_id"], created["document_id"]);
    assert_eq!(updated["document"]["status"], json!("updated"));

    let queried: serde_json::Value = serde_json::from_str(
        &Tool::call(
            &query_tool,
            crate::defra_tools::defra_query::bounded::BoundedQueryParams(
                json!({"fields": ["packet_id", "ambient", "sensor", "delta", "count", "calibrated", "run_id", "status"]})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            &scope_call,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(queried["count"], json!(1), "{queried}");
    assert_eq!(queried["results"][0]["packet_id"], json!("pkt-1"));
    assert_eq!(queried["results"][0]["ambient"], json!(12.5));
    assert_eq!(
        queried["results"][0]["sensor"].as_f64(),
        Some(document::encoding::widen_f32(1.234567890123456_f64 as f32))
    );
    assert_eq!(queried["results"][0]["delta"], json!(-4.25));
    assert_eq!(queried["results"][0]["count"], json!(42));
    assert_eq!(queried["results"][0]["calibrated"], json!(true));
    assert_eq!(queried["results"][0]["run_id"], json!("001"));
    assert_eq!(queried["results"][0]["status"], json!("updated"));

    let mismatched_scope = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
        correlation: Some("001".into()),
        source_fields: [
            ("packet_id".into(), "pkt-2".into()),
            ("ambient".into(), "12.5".into()),
            ("sensor".into(), "1.234567890123456".into()),
            ("delta".into(), "-4.25".into()),
            ("count".into(), "12.5".into()),
            ("calibrated".into(), "true".into()),
        ]
        .into(),
        ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            nuclei::sync::CancellationToken::new(),
        )
    }
    .call();
    let write_err = Tool::call(
        &write_tool,
        super::BoundedWriteParams(json!({"status": "nominal"}).as_object().unwrap().clone()),
        &mismatched_scope,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        write_err.contains("invalid field `count`") && write_err.contains("does not match `Int`"),
        "{write_err}"
    );
    let query_err = Tool::call(
        &query_tool,
        crate::defra_tools::defra_query::bounded::BoundedQueryParams(
            json!({"fields": ["packet_id"]})
                .as_object()
                .unwrap()
                .clone(),
        ),
        &mismatched_scope,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        query_err.contains("invalid filter `count` for tool `query_assessments`")
            && query_err.contains("does not match `Int`"),
        "{query_err}"
    );

    drop(query_tool);
    drop(write_tool);
    store.shutdown().await;
}

#[nuclei::test]
async fn required_source_field_fill_rejects_missing_or_empty_value() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection(
        &gents_protocol::schemas::HomePolicyIds::node_store()
            .render("type RequiredFillNote { summary: String expected_total: String }"),
    )
    .await
    .unwrap();
    let tool = BoundedWriteTool::new(
        ConfigAccess::local(Arc::clone(&node)),
        WriteToolDecl {
            notification: None,
            tool_name: "write_required_fill".into(),
            collection: "RequiredFillNote".into(),
            description: "write with required runtime source field".into(),
            fields: vec![
                WriteToolField {
                    name: "summary".into(),
                    required: true,
                    fill: None,
                },
                WriteToolField {
                    name: "expected_total".into(),
                    required: true,
                    fill: Some(WriteToolFieldFill::SourceField("expected_total".into())),
                },
            ],
            output_obligation: None,
            key_fields: None,
        },
    );

    let mut args = serde_json::Map::new();
    args.insert("summary".into(), json!("ok"));

    let missing_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
        None,
        nuclei::sync::CancellationToken::new(),
    )
    .call();
    let missing_err = Tool::call(
        &tool,
        super::BoundedWriteParams(args.clone()),
        &missing_call,
    )
    .await
    .expect_err("missing required source field must fail");
    assert!(
        missing_err.to_string().contains("requires source field"),
        "{missing_err}"
    );

    let mut empty_sources = std::collections::BTreeMap::new();
    empty_sources.insert("expected_total".into(), "   ".into());
    let empty_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
        source_fields: empty_sources,
        ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            nuclei::sync::CancellationToken::new(),
        )
    }
    .call();
    let empty_err = Tool::call(&tool, super::BoundedWriteParams(args), &empty_call)
        .await
        .expect_err("whitespace-only required source field must fail");
    assert!(
        empty_err
            .to_string()
            .contains("requires non-empty source field"),
        "{empty_err}"
    );
}
