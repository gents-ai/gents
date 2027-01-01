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
        gents_store::graphql::created_doc_id(&response, "ActionRequest").is_ok()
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
                    "literal" => Some(WriteToolFieldFill::Literal(json!(format!(
                        "literal-{}",
                        field.name
                    )))),
                    other => panic!("unknown fill {other}"),
                },
            })
            .collect::<Vec<_>>();
        let tool = BoundedWriteTool::new(
            ConfigAccess::local(Arc::clone(&node)),
            WriteToolDecl {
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
                    .filter(|_| {
                        text.contains("is runtime-filled")
                            || text.contains("is fixed by the surface")
                    })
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
                    } else if *value == json!(format!("literal-{}", field.name)) {
                        "literal"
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
fn write_grant_guidance_never_emits_self_widening_tools_update() {
    let group: gents_documents::DatastoreTools = serde_json::from_value(json!({
        "enable_defra_query": true,
        "write_collections": ["Kept"],
    }))
    .unwrap();
    let names = ["Board".to_owned()];

    for guidance in [
        super::write_grant_guidance(Some(&group), &names, false, true),
        super::write_grant_guidance(None, &names, false, true),
        super::write_grant_guidance(Some(&group), &[], false, true),
    ] {
        assert_eq!(guidance["writable"], false);
        assert!(guidance.get("next_call").is_none(), "{guidance}");
        let how = guidance["how"].as_str().unwrap();
        assert!(
            how.contains("datastore.write_collections")
                && how.contains("cannot be self-widened")
                && how.contains("create a DatastoreToolSurface")
                && how.contains("datastore_tool_surface_ids"),
            "{how}"
        );
    }

    let without_tools = super::write_grant_guidance(Some(&group), &names, false, false);
    let without_how = without_tools["how"].as_str().unwrap();
    assert!(
        without_how.contains("ask an operator or Engineer to configure a DatastoreToolSurface")
            && !without_how.contains("create a DatastoreToolSurface"),
        "{without_how}"
    );

    let granted = super::write_grant_guidance(Some(&group), &["Kept".to_owned()], true, true);
    assert_eq!(granted["writable"], true);

    let denied_despite_saved =
        super::write_grant_guidance(Some(&group), &["Kept".to_owned()], false, true);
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
            "literal_filled" => WriteToolField {
                name: "packet_id".into(),
                required: false,
                fill: Some(WriteToolFieldFill::Literal(json!("pkt-1"))),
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
            ("literal_filled", "missing") => {}
            ("literal_filled", "blank") => {
                source_fields.insert("packet_id".into(), "   ".into());
            }
            ("literal_filled", "non_blank") => {
                source_fields.insert("packet_id".into(), "pkt-2".into());
            }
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

struct AcpAgent {
    did: String,
    access: ConfigAccess,
}

async fn start_acp_fixture(
    name: &str,
    agent_count: usize,
    policy_yaml: &str,
    schema_template: &str,
) -> (gents_store::test_support::TestStore, Vec<AcpAgent>) {
    use gents_store::config_client::NodePermission;
    use gents_store::node_scope::ContextCalls as _;

    let store = gents_store::test_support::TestStore::start(
        name,
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = store.node.clone();
    let node_did = store.node_identity.did().to_owned();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(&node_did).unwrap());
    let mut agents = Vec::with_capacity(agent_count);
    for _ in 0..agent_count {
        let binding =
            gents_store::identity::provision_agent_identity(store.node_identity.as_ref()).unwrap();
        let agent =
            gents_store::identity::resolve_agent_identity(store.node_identity.as_ref(), &binding)
                .unwrap();
        let did = identity::Did::new(agent.did()).unwrap();
        for perm in [
            NodePermission::DocumentRead,
            NodePermission::DocumentUpdate,
            NodePermission::CollectionGet,
            NodePermission::DacRelationAdd,
        ] {
            node_access.grant_node_permission(&did, perm).await.unwrap();
        }
        let access =
            ConfigAccess::local_managed_agent(node.clone(), did.clone(), agent.as_ref()).unwrap();
        agents.push(AcpAgent {
            did: agent.did().to_owned(),
            access,
        });
    }
    let policy = node
        .add_dac_policy_as(
            &defra_core::RequestContext::default().with_identity(Some(node_did)),
            policy_yaml,
        )
        .await
        .unwrap();
    let sdl = schema_template.replace(
        "{POLICY}",
        &gents_store::graphql::escape_graphql_string(&policy),
    );
    node_access
        .add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(&sdl))
        .await
        .unwrap();
    (store, agents)
}

#[nuclei::test]
async fn bounded_updates_follow_the_datastore_update_model() {
    use gents_documents::UpdateToolDecl;
    use gents_store::node_scope::ContextCalls as _;

    const CORRELATION: &str = "run-update-42";
    let (store, agents) = start_acp_fixture(
        "datastore-update-conformance",
        2,
        "name: Ticket update conformance\nresources:\n  - name: tickets\n    relations:\n      - name: reader\n      - name: editor\n    permissions:\n      - name: read\n        expr: reader + editor\n      - name: update\n        expr: editor\n      - name: delete\n",
        "type Ticket @policy(id: \"{POLICY}\", resource: \"tickets\") { ticket_id: String status: String notes: String reviewer: String run_id: String note: String }",
    )
    .await;
    let owner = &agents[0];
    let updater = &agents[1];

    for (index, case) in gents_lean_vocab::families::datastore_write_update_tool_call::cases::<
        String,
        String,
        String,
        String,
    >()
    .into_iter()
    .enumerate()
    {
        let input = &case.input;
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
                    "literal" => Some(WriteToolFieldFill::Literal(json!(format!(
                        "literal-{}",
                        field.name
                    )))),
                    other => panic!("unknown fill {other}"),
                },
            })
            .collect::<Vec<_>>();
        let decl = UpdateToolDecl {
            tool_name: "update_ticket".into(),
            collection: input.collection.clone(),
            description: "Update a ticket".into(),
            fields: fields.clone(),
            key_fields: (!input.keys.is_empty()).then(|| input.keys.clone()),
            output_obligation: None,
        };

        let key_value = format!("ticket-{index}");
        let mut seeded_ids = Vec::new();
        if input.collection == "Ticket" {
            let count = match input.match_count.as_str() {
                "none" => 0,
                "one" => 1,
                "several" => 2,
                other => panic!("unknown match_count {other}"),
            };
            for copy in 0..count {
                let created = owner
                    .access
                    .write(
                        "test.update.seed",
                        &format!(
                            r#"mutation {{ create_Ticket(input: {{ ticket_id: "{key_value}", status: "open-{copy}", notes: "seed" }}) {{ _docID }} }}"#
                        ),
                    )
                    .await
                    .unwrap();
                let doc_id = gents_store::graphql::created_doc_id(&created, "Ticket")
                    .unwrap()
                    .to_owned();
                let relation = if input.acp_allows_update {
                    "editor"
                } else {
                    "reader"
                };
                store
                    .node
                    .add_dac_actor_relationship_by(
                        &owner.did,
                        "Ticket",
                        &doc_id,
                        relation,
                        &updater.did,
                    )
                    .await
                    .unwrap();
                seeded_ids.push(doc_id);
            }
        }

        let snapshot_rows = |owner_access: ConfigAccess, key_value: String| async move {
            owner_access
                .execute(&format!(
                    r#"{{ Ticket(filter: {{ ticket_id: {{ _eq: "{key_value}" }} }}) {{ _docID ticket_id status notes reviewer run_id note }} }}"#
                ))
                .await
                .unwrap()["data"]["Ticket"]
                .clone()
        };
        let before = if input.collection == "Ticket" {
            Some(snapshot_rows(owner.access.clone(), key_value.clone()).await)
        } else {
            None
        };

        let tool = super::BoundedUpdateTool::new(updater.access.clone(), decl.clone());
        let exposed = if input.collection == "Ticket" {
            let definition = Tool::definition(&tool, String::new()).await;
            let properties = definition.parameters["properties"].as_object().unwrap();
            let actual_keys: std::collections::BTreeSet<&str> =
                properties.keys().map(String::as_str).collect();
            let mut ordered = Vec::new();
            if input.keys.is_empty() {
                if properties.contains_key("_docID") {
                    ordered.push("_docID".to_owned());
                }
            } else {
                for key in &input.keys {
                    if properties.contains_key(key) {
                        ordered.push(key.clone());
                    }
                }
            }
            for field in &fields {
                if !input.keys.contains(&field.name) && properties.contains_key(&field.name) {
                    ordered.push(field.name.clone());
                }
            }
            let expected_keys: std::collections::BTreeSet<&str> =
                ordered.iter().map(String::as_str).collect();
            assert_eq!(
                actual_keys, expected_keys,
                "case {index}: unexpected properties leaked into schema"
            );
            ordered
        } else {
            let mirror = Arc::new(
                gents_store::test_support::node_builder()
                    .build()
                    .await
                    .unwrap(),
            );
            mirror
                .add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(
                    &format!(
                        "type {} {{ ticket_id: String status: String notes: String reviewer: String run_id: String note: String }}",
                        input.collection
                    ),
                ))
                .await
                .unwrap();
            let mirror_tool =
                super::BoundedUpdateTool::new(ConfigAccess::local(mirror.clone()), decl.clone());
            let mirror_def = Tool::definition(&mirror_tool, String::new()).await;
            let mirror_props = mirror_def.parameters["properties"].as_object().unwrap();
            let mut ordered = Vec::new();
            if input.keys.is_empty() && mirror_props.contains_key("_docID") {
                ordered.push("_docID".to_owned());
            }
            for field in &fields {
                if !input.keys.contains(&field.name) && mirror_props.contains_key(&field.name) {
                    ordered.push(field.name.clone());
                }
            }
            assert_eq!(
                mirror_props.len(),
                ordered.len(),
                "case {index}: unexpected properties leaked into protected mirror schema"
            );
            drop(mirror_tool);
            mirror.shutdown().await.unwrap();
            ordered
        };

        let mut args = serde_json::Map::new();
        for key in &input.supplied {
            let value = if key == "_docID" {
                seeded_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "bae-00000000-0000-0000-0000-000000000000".to_owned())
            } else if key == "ticket_id" {
                key_value.clone()
            } else {
                format!("{key}-value")
            };
            args.insert(key.clone(), json!(value));
        }
        let captured = input
            .captured
            .iter()
            .map(|entry| {
                let value = if entry.non_empty {
                    if entry.name == "ticket_id" {
                        key_value.clone()
                    } else {
                        format!("captured-{}", entry.name)
                    }
                } else {
                    "   ".to_owned()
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

        let result = Tool::call(&tool, super::BoundedUpdateParams(args), &scope_call).await;
        let outcome = match &result {
            Ok(receipt) => {
                let receipt: serde_json::Value = serde_json::from_str(receipt).unwrap();
                assert_eq!(receipt["written"], "updated");
                assert_eq!(receipt["document_id"], seeded_ids[0]);
                "updated"
            }
            Err(error) => {
                if let Some(expected_before) = &before {
                    let after = snapshot_rows(owner.access.clone(), key_value.clone()).await;
                    assert_eq!(
                        &after, expected_before,
                        "case {index}: refused update mutated persisted rows"
                    );
                }
                let text = error.to_string();
                if text.contains("is protected") {
                    "refused_protected"
                } else if text.contains("is runtime-filled")
                    || text.contains("is fixed by the surface")
                {
                    "refused_runtime_filled"
                } else if text.contains("requires a non-empty `_docID`")
                    || text.contains("finds its document by")
                {
                    "refused_missing_target"
                } else if text.contains("is not permitted by tool")
                    || text.contains("invalid field")
                {
                    "refused_invalid"
                } else if text.contains("requires a non-empty correlation")
                    || text.contains("requires source field")
                    || text.contains("requires non-empty source field")
                {
                    "refused_uncorrelated"
                } else if text.contains("requires at least one writable field value") {
                    "refused_no_write_fields"
                } else if text.contains("found no") {
                    "refused_not_found"
                } else if text.contains("documents have these key values") {
                    "refused_ambiguous"
                } else if text.to_lowercase().contains("permission")
                    || text.to_lowercase().contains("authorized")
                    || text.to_lowercase().contains("not allowed")
                {
                    "refused_acp"
                } else {
                    panic!("case {index} ({input:?}): unexpected error: {text}")
                }
            }
        };

        let written = if outcome == "updated" {
            let doc_id = &seeded_ids[0];
            let selection = fields
                .iter()
                .filter(|field| !input.keys.contains(&field.name))
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let row = &owner
                .access
                .execute(&format!(
                    "{{ Ticket(docID: \"{doc_id}\") {{ _docID {selection} }} }}"
                ))
                .await
                .unwrap()["data"]["Ticket"][0];
            Some(
                fields
                    .iter()
                    .filter(|field| !input.keys.contains(&field.name))
                    .map(|field| {
                        let value = &row[&field.name];
                        if *value == json!(format!("{}-value", field.name)) {
                            "caller"
                        } else if *value == json!(CORRELATION) {
                            "correlation"
                        } else if *value == json!(format!("captured-{}", field.name)) {
                            "source_field"
                        } else if *value == json!(format!("literal-{}", field.name)) {
                            "literal"
                        } else {
                            "absent"
                        }
                        .to_string()
                    })
                    .collect::<Vec<_>>(),
            )
        } else {
            None
        };

        case.check(
            gents_lean_vocab::families::datastore_write_update_tool_call::UpdateCallOutput {
                exposed,
                outcome: outcome.to_string(),
                written,
            },
        );
    }

    drop(agents);
    store.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn cross_writer_update_with_immutable_key_and_literal_fill_respects_acp_and_upsert_hints_update(
) {
    use gents_documents::{QueryToolDecl, UpdateToolDecl};
    use gents_store::node_scope::ContextCalls as _;

    let (store, agents) = start_acp_fixture(
        "datastore-update-acp-e2e",
        3,
        "name: Article review\nresources:\n  - name: articles\n    relations:\n      - name: reader\n      - name: reviewer\n    permissions:\n      - name: read\n        expr: reader + reviewer\n      - name: update\n        expr: reviewer\n      - name: delete\n",
        "type Article @policy(id: \"{POLICY}\", resource: \"articles\") { slug: String @index(unique: true) @immutable status: String approved_version: Int published: Boolean score: Float64 rating: Float32 tags: [String] notes: String }",
    )
    .await;
    let [author, reviewer, outsider] = agents.as_slice() else {
        unreachable!();
    };

    let create_tool = BoundedWriteTool::new(
        author.access.clone(),
        WriteToolDecl {
            tool_name: "create_draft".into(),
            collection: "Article".into(),
            description: "Create a draft article".into(),
            fields: vec![
                WriteToolField {
                    name: "slug".into(),
                    required: true,
                    fill: None,
                },
                WriteToolField {
                    name: "status".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Literal(json!("draft"))),
                },
                WriteToolField {
                    name: "approved_version".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Literal(json!(0))),
                },
                WriteToolField {
                    name: "published".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Literal(json!(false))),
                },
                WriteToolField {
                    name: "score".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Literal(json!(0.5))),
                },
                WriteToolField {
                    name: "tags".into(),
                    required: false,
                    fill: None,
                },
            ],
            output_obligation: None,
            key_fields: None,
        },
    );
    let def = Tool::definition(&create_tool, String::new()).await;
    let props = def.parameters["properties"].as_object().unwrap();
    assert_eq!(props.keys().collect::<Vec<_>>(), vec!["slug", "tags"]);
    let override_err = Tool::call(
        &create_tool,
        super::BoundedWriteParams(
            json!({"slug": "hello", "status": "published"})
                .as_object()
                .unwrap()
                .clone(),
        ),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        override_err.contains("is fixed by the surface"),
        "{override_err}"
    );
    let created: serde_json::Value = serde_json::from_str(
        &Tool::call(
            &create_tool,
            super::BoundedWriteParams(
                json!({"slug": "hello", "tags": ["a"]})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let doc_id = created["document_id"].as_str().unwrap().to_owned();
    assert_eq!(created["document"]["status"], "draft");
    assert_eq!(created["document"]["approved_version"], 0);
    assert_eq!(created["document"]["published"], false);
    assert_eq!(created["document"]["score"], 0.5);

    store
        .node
        .add_dac_actor_relationship_by(&author.did, "Article", &doc_id, "reviewer", &reviewer.did)
        .await
        .unwrap();
    store
        .node
        .add_dac_actor_relationship_by(&author.did, "Article", &doc_id, "reader", &outsider.did)
        .await
        .unwrap();

    let upsert_tool = BoundedWriteTool::new(
        reviewer.access.clone(),
        WriteToolDecl {
            tool_name: "upsert_article".into(),
            collection: "Article".into(),
            description: String::new(),
            fields: vec![
                WriteToolField {
                    name: "slug".into(),
                    required: true,
                    fill: None,
                },
                WriteToolField {
                    name: "status".into(),
                    required: true,
                    fill: None,
                },
            ],
            output_obligation: None,
            key_fields: Some(vec!["slug".into()]),
        },
    );
    let upsert_err = Tool::call(
        &upsert_tool,
        super::BoundedWriteParams(
            json!({"slug": "hello", "status": "published"})
                .as_object()
                .unwrap()
                .clone(),
        ),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        upsert_err.contains("an upsert updates only a document its writer signed")
            && upsert_err.contains(r#"kind "update""#),
        "{upsert_err}"
    );

    let update_decl = UpdateToolDecl {
        tool_name: "publish_article".into(),
        collection: "Article".into(),
        description: "Publish an approved article".into(),
        fields: vec![
            WriteToolField {
                name: "status".into(),
                required: false,
                fill: Some(WriteToolFieldFill::Literal(json!("published"))),
            },
            WriteToolField {
                name: "approved_version".into(),
                required: false,
                fill: Some(WriteToolFieldFill::Literal(json!(1))),
            },
            WriteToolField {
                name: "published".into(),
                required: false,
                fill: Some(WriteToolFieldFill::Literal(json!(true))),
            },
            WriteToolField {
                name: "tags".into(),
                required: false,
                fill: None,
            },
            WriteToolField {
                name: "notes".into(),
                required: false,
                fill: None,
            },
        ],
        key_fields: Some(vec!["slug".into()]),
        output_obligation: None,
    };

    let outsider_update =
        super::BoundedUpdateTool::new(outsider.access.clone(), update_decl.clone());
    let acp_err = Tool::call(
        &outsider_update,
        super::BoundedUpdateParams(
            json!({"slug": "hello", "notes": "unauthorized"})
                .as_object()
                .unwrap()
                .clone(),
        ),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        acp_err.to_lowercase().contains("permission")
            || acp_err.to_lowercase().contains("not authorized")
            || acp_err.to_lowercase().contains("not allowed"),
        "{acp_err}"
    );

    let reviewer_update = super::BoundedUpdateTool::new(reviewer.access.clone(), update_decl);
    let updated: serde_json::Value = serde_json::from_str(
        &Tool::call(
            &reviewer_update,
            super::BoundedUpdateParams(
                json!({"slug": "hello", "tags": [], "notes": "looks great"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(updated["written"], "updated");
    assert_eq!(updated["document_id"], doc_id);
    assert_eq!(updated["document"]["status"], "published");
    assert_eq!(updated["document"]["approved_version"], 1);
    assert_eq!(updated["document"]["published"], true);
    assert_eq!(updated["document"]["tags"], serde_json::Value::Null);
    assert_eq!(updated["document"]["notes"], "looks great");

    let missing_err = Tool::call(
        &reviewer_update,
        super::BoundedUpdateParams(json!({"slug": "nonexistent"}).as_object().unwrap().clone()),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        missing_err.contains("found no") && missing_err.contains("never creates"),
        "{missing_err}"
    );
    let rows = author
        .access
        .execute("{ Article { _docID slug status } }")
        .await
        .unwrap()["data"]["Article"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(rows.len(), 1, "update must never create a new document");
    assert_eq!(rows[0]["status"], "published");

    for bad_float in [json!(1e40_f64), json!(16_777_217_i64)] {
        let bad_f32 = super::BoundedUpdateTool::new(
            reviewer.access.clone(),
            UpdateToolDecl {
                tool_name: "bad_rating".into(),
                collection: "Article".into(),
                description: String::new(),
                fields: vec![WriteToolField {
                    name: "rating".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Literal(bad_float)),
                }],
                key_fields: Some(vec!["slug".into()]),
                output_obligation: None,
            },
        );
        assert!(bad_f32.ensure_well_formed().is_err());
    }

    let (rendered_empty, normalized_empty) =
        super::input::normalize_and_render("[String]", &json!([])).unwrap();
    assert_eq!(rendered_empty, "null");
    assert_eq!(normalized_empty, serde_json::Value::Null);

    let signer_query = crate::defra_tools::defra_query::BoundedQueryTool::new(
        author.access.clone(),
        QueryToolDecl {
            tool_name: "only_author_signed".into(),
            collection: "Article".into(),
            description: String::new(),
            fields: vec!["slug".into()],
            filter_fields: vec![WriteToolField {
                name: gents_documents::SIGNER_FIELD.into(),
                required: false,
                fill: Some(WriteToolFieldFill::Literal(json!(author.did))),
            }],
        },
    );
    let signed_only_author: serde_json::Value = serde_json::from_str(
        &Tool::call(
            &signer_query,
            crate::defra_tools::defra_query::bounded::BoundedQueryParams(serde_json::Map::new()),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(signed_only_author["count"], 0);

    let created_author_only = author
        .access
        .write(
            "test.article.author_only",
            r#"mutation { create_Article(input: { slug: "solo", status: "draft" }) { _docID } }"#,
        )
        .await
        .unwrap();
    assert!(gents_store::graphql::created_doc_id(&created_author_only, "Article").is_ok());
    let signed_only_author_after: serde_json::Value = serde_json::from_str(
        &Tool::call(
            &signer_query,
            crate::defra_tools::defra_query::bounded::BoundedQueryParams(serde_json::Map::new()),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(signed_only_author_after["count"], 1);
    assert_eq!(signed_only_author_after["results"][0]["slug"], "solo");

    drop(signer_query);
    drop(create_tool);
    drop(upsert_tool);
    drop(outsider_update);
    drop(reviewer_update);
    drop(agents);
    store.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn bounded_write_recreating_deleted_document_returns_actionable_tombstone_guidance() {
    let store = gents_store::test_support::TestStore::start(
        "bounded-write-tombstone",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    store
        .node
        .add_collection("type Parcel { code: String }")
        .await
        .unwrap();
    let access = ConfigAccess::local(store.node.clone());
    let tool = BoundedWriteTool::new(
        access.clone(),
        WriteToolDecl {
            tool_name: "create_parcel".into(),
            collection: "Parcel".into(),
            description: "Create a parcel".into(),
            fields: vec![gents_documents::WriteToolField {
                name: "code".into(),
                required: true,
                fill: None,
            }],
            key_fields: None,
            output_obligation: None,
        },
    );
    let env = gents_loop::tool::ToolCallEnvelope::default();
    let args = || super::BoundedWriteParams(json!({"code": "P-1"}).as_object().unwrap().clone());
    let created: serde_json::Value =
        serde_json::from_str(&Tool::call(&tool, args(), &env).await.unwrap()).unwrap();
    let doc_id = created["document_id"].as_str().unwrap().to_owned();
    let delete_id = doc_id.clone();
    access
        .transact_write("test.delete_parcel", |txn| {
            let delete_id = delete_id.clone();
            Box::pin(async move {
                txn.execute_with_variables(
                    "mutation($ids: [ID!]) { delete_Parcel(docIDs: $ids) { _docID } }",
                    &json!({"ids": [delete_id]}),
                )
                .await
            })
        })
        .await
        .unwrap();

    let err = Tool::call(&tool, args(), &env)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains(&doc_id), "{err}");
    assert!(
        err.contains("tombstone") && err.contains("Vary at least one field"),
        "{err}"
    );
    assert!(!err.contains("QueryResponseError"), "{err}");

    store.node.shutdown().await.expect("shutdown test node");
}

/// The asking Agent owns its questions, so it may write their status; only core code running as
/// that Agent does. No datastore tool the Agent calls reaches a question or an answer.
#[nuclei::test]
async fn the_asking_agent_has_no_datastore_tool_onto_its_questions() {
    use gents_protocol::document_query::{fields::question as fields, Create, Input, Selection};
    use gents_protocol::schemas::{QUESTION_ANSWER_NAME, QUESTION_NAME};
    let home = crate::test_support::AgentHome::start("question-tool-refused").await;
    let now = "2026-12-16T00:00:00Z";
    let filed = Create::new(
        Input::new()
            .set(fields::QUESTION_KEY, "asked")
            .set(fields::NODE_DID, home.node_did())
            .set(fields::ASKER_DID, home.agent_did())
            .set(fields::ADDRESSEE_DID, home.user_access.actor_did().unwrap())
            .set(fields::STATUS, "open")
            .set(fields::TITLE, "Plan")
            .set(
                fields::QUESTION,
                json!({"prompt": "Which plan?", "options": [
                    {"id": "small", "label": "Small"},
                    {"id": "large", "label": "Large"}
                ]})
                .to_string(),
            )
            .set(fields::CREATED_AT, now)
            .set(fields::UPDATED_AT, now),
    )
    .returning(Selection::doc_id())
    .render();
    let question = home
        .agent_access
        .transact_write("test.question.filed", |txn| {
            let filed = &filed;
            Box::pin(async move {
                let value = txn.run(filed).await?;
                gents_store::graphql::created_doc_id(&value, QUESTION_NAME)
            })
        })
        .await
        .unwrap();
    let field = |name: &str| WriteToolField {
        name: name.into(),
        required: true,
        fill: None,
    };
    let writes = [
        (
            QUESTION_NAME,
            vec![field("question_key"), field("status")],
            json!({"question_key": "asked", "status": "withdrawn"}),
        ),
        (
            QUESTION_ANSWER_NAME,
            vec![field("question_doc_id"), field("answer")],
            json!({"question_doc_id": question, "answer": "{\"option_ids\":[\"small\"]}"}),
        ),
    ];
    for (collection, fields, input) in writes {
        let tool = BoundedWriteTool::new(
            home.agent_access.clone(),
            WriteToolDecl {
                tool_name: format!("write_{collection}"),
                collection: collection.into(),
                description: String::new(),
                key_fields: Some(vec![fields[0].name.clone()]),
                fields,
                output_obligation: None,
            },
        );
        let written = Tool::call(
            &tool,
            serde_json::from_value(input).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await;
        assert!(
            written
                .as_ref()
                .is_err_and(|error| error.to_string().contains("managed by Gents")),
            "{collection}: {written:?}"
        );
    }
    let stored = home
        .agent_access
        .read(
            &gents_protocol::document_query::Query::select(
                Selection::doc_id().field(fields::STATUS),
            )
            .render(),
        )
        .await
        .unwrap();
    assert_eq!(
        stored["data"][QUESTION_NAME][0]["status"], "open",
        "{stored}"
    );
    assert_eq!(
        stored["data"][QUESTION_NAME].as_array().map(Vec::len),
        Some(1),
        "{stored}"
    );
}

#[nuclei::test]
async fn bounded_deletes_follow_the_datastore_delete_model() {
    use gents_documents::DeleteToolDecl;
    use gents_store::config_client::NodePermission;
    use gents_store::node_scope::ContextCalls as _;

    const CORRELATION: &str = "run-delete-42";
    let (store, agents) = start_acp_fixture(
        "datastore-delete-conformance",
        2,
        "name: Ticket delete conformance\nresources:\n  - name: tickets\n    relations:\n      - name: reader\n      - name: deleter\n    permissions:\n      - name: read\n        expr: reader + deleter\n      - name: update\n        expr: deleter\n      - name: delete\n        expr: deleter\n",
        "type Ticket @policy(id: \"{POLICY}\", resource: \"tickets\") { ticket_id: String status: String run_id: String }",
    )
    .await;
    let owner = &agents[0];
    let deleter = &agents[1];
    let node_access = ConfigAccess::local_as(
        store.node.clone(),
        identity::Did::new(store.node_identity.did()).unwrap(),
    );
    node_access
        .grant_node_permission(
            &identity::Did::new(&deleter.did).unwrap(),
            NodePermission::DocumentDelete,
        )
        .await
        .unwrap();

    for (index, case) in gents_lean_vocab::families::datastore_write_delete_tool_call::cases::<
        String,
        String,
        String,
    >()
    .into_iter()
    .enumerate()
    {
        let input = &case.input;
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
                    "literal" => Some(WriteToolFieldFill::Literal(json!(format!(
                        "literal-{}",
                        field.name
                    )))),
                    other => panic!("unknown fill {other}"),
                },
            })
            .collect::<Vec<_>>();
        let decl = DeleteToolDecl {
            tool_name: "delete_ticket".into(),
            collection: input.collection.clone(),
            description: "Delete a ticket".into(),
            key_fields: (!input.keys.is_empty()).then(|| input.keys.clone()),
            fields: fields.clone(),
        };

        let key_value = format!("ticket-del-{index}");
        let sibling_key = format!("ticket-sibling-{index}");
        let mut seeded_ids = Vec::new();
        let mut sibling_doc_id = None;
        if input.collection == "Ticket" {
            let sibling_created = owner
                .access
                .write(
                    "test.delete.seed_sibling",
                    &format!(
                        r#"mutation {{ create_Ticket(input: {{ ticket_id: "{sibling_key}", status: "keep", run_id: "keep" }}) {{ _docID }} }}"#
                    ),
                )
                .await
                .unwrap();
            let sib_id = gents_store::graphql::created_doc_id(&sibling_created, "Ticket")
                .unwrap()
                .to_owned();
            store
                .node
                .add_dac_actor_relationship_by(
                    &owner.did,
                    "Ticket",
                    &sib_id,
                    "deleter",
                    &deleter.did,
                )
                .await
                .unwrap();
            sibling_doc_id = Some(sib_id);

            let count = match input.match_count.as_str() {
                "none" => 0,
                "one" => 1,
                "several" => 2,
                other => panic!("unknown match_count {other}"),
            };
            for copy in 0..count {
                let status = if fields.iter().any(|f| {
                    f.name == "status" && matches!(f.fill, Some(WriteToolFieldFill::Literal(_)))
                }) {
                    "literal-status".to_owned()
                } else {
                    format!("open-{copy}")
                };
                let run_id = if fields.iter().any(|f| {
                    f.name == "run_id" && matches!(f.fill, Some(WriteToolFieldFill::Correlation))
                }) {
                    CORRELATION.to_owned()
                } else {
                    format!("run-{copy}")
                };
                let created = owner
                    .access
                    .write(
                        "test.delete.seed",
                        &format!(
                            r#"mutation {{ create_Ticket(input: {{ ticket_id: "{key_value}", status: "{status}", run_id: "{run_id}" }}) {{ _docID }} }}"#
                        ),
                    )
                    .await
                    .unwrap();
                let doc_id = gents_store::graphql::created_doc_id(&created, "Ticket")
                    .unwrap()
                    .to_owned();
                let relation = if input.acp_allows_delete {
                    "deleter"
                } else {
                    "reader"
                };
                store
                    .node
                    .add_dac_actor_relationship_by(
                        &owner.did,
                        "Ticket",
                        &doc_id,
                        relation,
                        &deleter.did,
                    )
                    .await
                    .unwrap();
                seeded_ids.push(doc_id);
            }
        }

        let snapshot_rows = |owner_access: ConfigAccess, key_value: String| async move {
            owner_access
                .execute(&format!(
                    r#"{{ Ticket(filter: {{ ticket_id: {{ _eq: "{key_value}" }} }}) {{ _docID ticket_id status run_id }} }}"#
                ))
                .await
                .unwrap()["data"]["Ticket"]
                .clone()
        };
        let count_all_tickets = |owner_access: ConfigAccess| async move {
            owner_access.execute("{ Ticket { _docID } }").await.unwrap()["data"]["Ticket"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0)
        };
        let before = if input.collection == "Ticket" {
            Some(snapshot_rows(owner.access.clone(), key_value.clone()).await)
        } else {
            None
        };
        let before_total = count_all_tickets(owner.access.clone()).await;

        let tool = super::BoundedDeleteTool::new(deleter.access.clone(), decl.clone());
        let exposed = if input.collection == "Ticket" {
            let definition = Tool::definition(&tool, String::new()).await;
            let properties = definition.parameters["properties"].as_object().unwrap();
            let actual_keys: std::collections::BTreeSet<&str> =
                properties.keys().map(String::as_str).collect();
            let mut ordered = Vec::new();
            if input.keys.is_empty() {
                if properties.contains_key("_docID") {
                    ordered.push("_docID".to_owned());
                }
            } else {
                for key in &input.keys {
                    if properties.contains_key(key) {
                        ordered.push(key.clone());
                    }
                }
            }
            let expected_keys: std::collections::BTreeSet<&str> =
                ordered.iter().map(String::as_str).collect();
            assert_eq!(
                actual_keys, expected_keys,
                "case {index}: unexpected properties leaked into schema"
            );
            ordered
        } else {
            let mirror = Arc::new(
                gents_store::test_support::node_builder()
                    .build()
                    .await
                    .unwrap(),
            );
            mirror
                .add_collection(
                    &gents_protocol::schemas::HomePolicyIds::node_store().render(&format!(
                        "type {} {{ ticket_id: String status: String run_id: String }}",
                        input.collection
                    )),
                )
                .await
                .unwrap();
            let mirror_tool =
                super::BoundedDeleteTool::new(ConfigAccess::local(mirror.clone()), decl.clone());
            let mirror_def = Tool::definition(&mirror_tool, String::new()).await;
            let mirror_props = mirror_def.parameters["properties"].as_object().unwrap();
            let mut ordered = Vec::new();
            if input.keys.is_empty() && mirror_props.contains_key("_docID") {
                ordered.push("_docID".to_owned());
            }
            assert_eq!(
                mirror_props.len(),
                ordered.len(),
                "case {index}: unexpected properties leaked into protected mirror schema"
            );
            drop(mirror_tool);
            mirror.shutdown().await.unwrap();
            ordered
        };

        let mut args = serde_json::Map::new();
        for key in &input.supplied {
            let value = if key == "_docID" {
                seeded_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "bae-00000000-0000-0000-0000-000000000000".to_owned())
            } else if key == "ticket_id" {
                key_value.clone()
            } else {
                format!("{key}-value")
            };
            args.insert(key.clone(), json!(value));
        }
        let captured = input
            .captured
            .iter()
            .map(|entry| {
                let value = if entry.non_empty {
                    if entry.name == "ticket_id" {
                        key_value.clone()
                    } else {
                        format!("captured-{}", entry.name)
                    }
                } else {
                    "   ".to_owned()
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

        let result = Tool::call(&tool, super::BoundedDeleteParams(args), &scope_call).await;
        let after_total = count_all_tickets(owner.access.clone()).await;
        let deleted_count = before_total
            .checked_sub(after_total)
            .expect("delete call must never create rows") as u64;
        if let Some(sib_id) = &sibling_doc_id {
            let sibling_rows = owner
                .access
                .execute(&format!(r#"{{ Ticket(docID: "{sib_id}") {{ _docID }} }}"#))
                .await
                .unwrap()["data"]["Ticket"]
                .clone();
            assert_eq!(
                sibling_rows.as_array().map(Vec::len),
                Some(1),
                "case {index}: non-matching sibling document must survive"
            );
        }
        let outcome = match &result {
            Ok(receipt) => {
                let receipt: serde_json::Value = serde_json::from_str(receipt).unwrap();
                assert_eq!(receipt["deleted"], true);
                assert_eq!(receipt["document_id"], seeded_ids[0]);
                assert_eq!(receipt["collection"], "Ticket");
                let remaining = snapshot_rows(owner.access.clone(), key_value.clone()).await;
                assert_eq!(
                    remaining.as_array().map(Vec::len),
                    Some(0),
                    "case {index}: deleted ticket must be removed"
                );
                "deleted"
            }
            Err(error) => {
                if let Some(expected_before) = &before {
                    let after = snapshot_rows(owner.access.clone(), key_value.clone()).await;
                    assert_eq!(
                        &after, expected_before,
                        "case {index}: refused delete mutated persisted rows"
                    );
                }
                let text = error.to_string();
                if text.contains("is protected") {
                    "refused_protected"
                } else if text.contains("is managed by Gents") {
                    "refused_invalid"
                } else if text.contains("is runtime-filled")
                    || text.contains("is fixed by the surface")
                {
                    "refused_runtime_filled"
                } else if text.contains("requires a non-empty `_docID`")
                    || text.contains("finds its document by")
                {
                    "refused_missing_target"
                } else if text.contains("is not permitted by tool")
                    || text.contains("invalid key field")
                {
                    "refused_invalid"
                } else if text.contains("requires a non-empty correlation")
                    || text.contains("requires source field")
                    || text.contains("requires non-empty source field")
                {
                    "refused_uncorrelated"
                } else if text.contains("found no") {
                    "refused_not_found"
                } else if text.contains("documents have these key values") {
                    "refused_ambiguous"
                } else if text.to_lowercase().contains("permission")
                    || text.to_lowercase().contains("authorized")
                    || text.to_lowercase().contains("not allowed")
                {
                    "refused_acp"
                } else {
                    panic!("case {index} ({input:?}): unexpected error: {text}")
                }
            }
        };

        case.check(
            gents_lean_vocab::families::datastore_write_delete_tool_call::DeleteCallOutput {
                exposed,
                outcome: outcome.to_string(),
                deleted_count,
            },
        );
    }

    drop(agents);
    store.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn bounded_delete_rejects_empty_array_key_that_normalizes_to_null() {
    use gents_documents::DeleteToolDecl;

    let store = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    store
        .add_collection("type TaggedItem { name: String tags: [String] }")
        .await
        .unwrap();
    let access = ConfigAccess::local(store.clone());
    access
        .write(
            "test.delete.seed_null_tags",
            r#"mutation { create_TaggedItem(input: { name: "untagged" }) { _docID } }"#,
        )
        .await
        .unwrap();

    let tool = super::BoundedDeleteTool::new(
        access.clone(),
        DeleteToolDecl {
            tool_name: "delete_by_tags".into(),
            collection: "TaggedItem".into(),
            description: "Delete by tags".into(),
            key_fields: Some(vec!["tags".into()]),
            fields: Vec::new(),
        },
    );
    let err = Tool::call(
        &tool,
        serde_json::from_value(json!({"tags": []})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("empty array key normalizing to null must be refused");
    assert!(
        err.to_string()
            .contains("key values cannot be empty or null"),
        "unexpected error: {err}"
    );
    let remaining = access
        .execute("{ TaggedItem { _docID name } }")
        .await
        .unwrap()["data"]["TaggedItem"]
        .clone();
    assert_eq!(
        remaining.as_array().map(Vec::len),
        Some(1),
        "untagged row must not be deleted: {remaining}"
    );
    drop(tool);
    store.shutdown().await.unwrap();
}
