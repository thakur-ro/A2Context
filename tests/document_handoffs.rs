use a2context::{document_handoffs::HandoffStatus, inspect, otlp, replay, Availability};
use serde_json::{json, Value};

fn fixture() -> Value {
    serde_json::from_str(include_str!("../fixtures/retrieval.json")).unwrap()
}

fn spans(export: &mut Value) -> &mut Vec<Value> {
    export["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array_mut()
        .unwrap()
}

#[test]
fn connects_only_the_document_recorded_at_inference_and_retains_exact_evidence() {
    let runs = otlp::import(&fixture()).unwrap();
    let run = &runs[0];
    let retriever = &run.calls[0];
    let model = &run.calls[1];
    let documents = &retriever.retrieval.as_ref().unwrap().documents;
    assert_eq!(documents.len(), 2);
    assert_eq!(retriever.context[0].kind, "retrieval_query");
    assert!(retriever.decisions.is_empty());
    assert_eq!(
        documents[0]
            .document_identity
            .as_ref()
            .unwrap()
            .evidence
            .field,
        "retrieval.documents.0.document.id"
    );
    assert!(retriever.ended_at.is_some());
    let input = &model.context[1];
    assert_eq!(
        input.document_identity.as_ref().unwrap().id,
        "policy-current"
    );
    assert_eq!(input.source_id.as_deref(), Some("retail/returns-policy"));
    assert!(input.evidence.field.ends_with(".document.content"));
    let inspection = inspect(&runs).unwrap();
    let [handoff] = &inspection.document_handoffs[..] else {
        panic!("expected one matched input");
    };
    assert_eq!(handoff.call_id, model.id);
    assert_eq!(handoff.context_id, input.id);
    assert_eq!(handoff.status, HandoffStatus::Matched);
    let origin = handoff.origin.unwrap();
    assert_eq!(origin.call_id, retriever.id);
    assert_eq!(origin.document_id, documents[0].id);

    let body: Value = serde_json::from_str(&model.recorded_request.as_ref().unwrap().body).unwrap();
    let case: replay::Case = serde_json::from_value(json!({
        "version":1,"id":"test-return-window","runner_id":"Synthetic support","location":{
            "run_id":run.id,"call_id":model.id,"decision_id":model.decisions[0].id
        },
        "request":body,"samples":2,"interventions":[{
            "context_id":input.id,
            "pointer":"/messages/1/content/0/document/content",
            "replacement":"Returns are accepted within 60 days."
        }]
    }))
    .unwrap();
    let replay = replay::execute(&case, &runs, |request| {
        let content = request
            .pointer("/messages/1/content/0/document/content")
            .unwrap()
            .as_str()
            .unwrap();
        Some(replay::Choice {
            kind: "model_output".into(),
            label: "Model answer".into(),
            outcome: if content.contains("60") {
                json!("60 days")
            } else {
                json!("30 days")
            },
        })
    })
    .unwrap();
    assert_eq!(replay.variants[0].difference_pp, Some(-100.0));
}

#[test]
fn reports_ambiguous_changed_masked_and_untimed_matches_without_inventing_an_origin() {
    for (content, omit_end, duplicate, status) in [
        (
            "Returns are accepted within 30 days.",
            true,
            false,
            HandoffStatus::TimingUnavailable,
        ),
        (
            "Returns are accepted within 30 days.",
            false,
            true,
            HandoffStatus::Ambiguous,
        ),
        (
            "Returns are accepted within 90 days.",
            false,
            false,
            HandoffStatus::ContentDiffers,
        ),
        (
            "__REDACTED__",
            false,
            false,
            HandoffStatus::ContentUnavailable,
        ),
    ] {
        let mut export = fixture();
        let spans = spans(&mut export);
        let source = &mut spans[1];
        let attributes = source["attributes"].as_array_mut().unwrap();
        let entry = attributes
            .iter_mut()
            .find(|entry| entry["key"] == "retrieval.documents.0.document.content")
            .unwrap();
        entry["value"]["stringValue"] = json!(content);
        if omit_end {
            source
                .as_object_mut()
                .unwrap()
                .shift_remove("endTimeUnixNano");
        }
        if duplicate {
            let mut duplicate = source.clone();
            duplicate["spanId"] = json!("0000000000000013");
            spans.push(duplicate);
        }
        let runs = otlp::import(&export).unwrap();
        let inspection = inspect(&runs).unwrap();
        assert_eq!(inspection.document_handoffs[0].status, status);
        assert!(inspection.document_handoffs[0].origin.is_none());
        if content == "__REDACTED__" {
            let item = &runs[0].calls[0].retrieval.as_ref().unwrap().documents[0];
            assert_eq!(item.availability, Availability::Redacted);
            assert!(item.text.is_none());
        }
    }
}

#[test]
fn ignores_retrievals_that_finish_after_inference_starts_or_belong_to_another_trace() {
    let mut export = fixture();
    let entries = spans(&mut export);
    entries[1]["endTimeUnixNano"] = entries[2]["endTimeUnixNano"].clone();
    let runs = otlp::import(&export).unwrap();
    assert!(inspect(&runs).unwrap().document_handoffs.is_empty());

    let mut export = fixture();
    spans(&mut export)[1]["traceId"] = json!("a69d0af2445e46958e08977de02f61a5");
    let runs = otlp::import(&export).unwrap();
    assert_eq!(runs.len(), 2);
    assert!(inspect(&runs).unwrap().document_handoffs.is_empty());
}

#[test]
fn matches_span_level_documents_with_numeric_ids() {
    let mut export = fixture();
    let spans = spans(&mut export);
    let source = spans[1]["attributes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|attribute| attribute["key"] == "retrieval.documents.0.document.id")
        .unwrap();
    source["value"] = json!({"intValue": "4007"});
    let input = spans[2]["attributes"].as_array_mut().unwrap();
    input.retain(|attribute| {
        let field = attribute["key"].as_str().unwrap();
        !field.starts_with("llm.input_messages.1.") && field != "a2context.context.semantics"
    });
    input.push(json!({"key":"input.documents.7.document.id","value":{"stringValue":"4007"}}));
    input.push(json!({"key":"input.documents.7.document.content","value":{"stringValue":"Returns are accepted within 30 days."}}));
    let runs = otlp::import(&export).unwrap();
    let report = inspect(&runs).unwrap();
    assert_eq!(report.document_handoffs[0].status, HandoffStatus::Matched);
    assert_eq!(
        report.document_handoffs[0].context_id,
        "input.documents.7.document.content"
    );
}

#[test]
fn keeps_rendered_document_evidence_on_genai_messages() {
    use a2context::document_handoffs::request::{request_evidence, Location};
    let mut export = fixture();
    let entries = spans(&mut export);
    let original = "Returns from Café's shop are accepted.";
    let rendered = "Returns from Café&#x27;s shop are accepted.";
    let source = entries[1]["attributes"].as_array_mut().unwrap();
    let content = source
        .iter_mut()
        .find(|a| a["key"] == "retrieval.documents.0.document.content")
        .unwrap();
    content["value"]["stringValue"] = json!(original);
    let message = format!("Reference: {rendered}");
    let model = entries[2]["attributes"].as_array_mut().unwrap();
    model.retain(|a| {
        matches!(
            a["key"].as_str(),
            Some("openinference.span.kind" | "gen_ai.conversation.id")
        )
    });
    for (key, value) in [
        ("gen_ai.operation.name", "chat".to_owned()),
        ("gen_ai.request.model", "support".to_owned()),
        ("gen_ai.input.messages", json!([{"role":"user","parts":[{"type":"text","content":message}]}]).to_string()),
        ("gen_ai.output.messages", json!([{"role":"assistant","parts":[{"type":"text","content":"Returns are accepted."}]}]).to_string()),
        ("a2context.request.body", json!({"messages":[{"role":"user","content":message}]}).to_string()),
        ("input.documents.0.document.id", "policy-current".to_owned()),
        ("input.documents.0.document.content", rendered.to_owned()),
    ] {
        model.push(json!({"key":key,"value":{"stringValue":value}}));
    }
    for kind in [Some("LLM"), None, Some("TOOL")] {
        let mut export = export.clone();
        let model = spans(&mut export)[2]["attributes"].as_array_mut().unwrap();
        model.retain(|a| a["key"] != "openinference.span.kind");
        if let Some(kind) = kind {
            model.push(json!({"key":"openinference.span.kind","value":{"stringValue":kind}}));
        }
        let run = otlp::import(&export).unwrap().remove(0);
        let call = &run.calls[1];
        assert_eq!(call.context[0].text.as_deref(), Some(message.as_str()));
        assert_eq!(call.decisions[0].outcome, json!("Returns are accepted."));
        let report = request_evidence(&run, call);
        if kind == Some("TOOL") {
            assert!(report.delivered_documents.is_empty());
            continue;
        }
        let [pair] = &report.delivered_documents[..] else {
            panic!("expected the rendered document to bind to the captured request");
        };
        assert!(!pair.text_matches);
        assert_eq!(
            pair.received_evidence.field,
            "input.documents.0.document.content"
        );
        assert_eq!(
            pair.request_location,
            Location::Unique {
                pointer: "/messages/0/content".into(),
                bytes: ["Reference: ".len(), message.len()],
            }
        );
    }
}

#[test]
fn retrieves_exact_request_positions_and_distinguishes_gaps() {
    use a2context::document_handoffs::request::{request_evidence, Location};
    let mut run = otlp::import(&fixture()).unwrap().remove(0);
    let report = request_evidence(&run, &run.calls[1]);
    assert_eq!(report.sources.len(), 3);
    assert!(report.sources.iter().any(|s| matches!(&s.location,
        Location::Unique {pointer, ..} if pointer == "/messages/1/content/0/document/content")));
    let doc = &mut run.calls[0].retrieval.as_mut().unwrap().documents[0];
    doc.text = Some("éé".into());
    run.calls[1].recorded_request.as_mut().unwrap().body =
        json!({"input":[{"content":[{"type":"input_text","text":"🙂éé"}]}]}).to_string();
    let location = |run: &a2context::Run| {
        request_evidence(run, &run.calls[1])
            .sources
            .remove(1)
            .location
    };
    assert_eq!(
        location(&run),
        Location::Unique {
            pointer: "/input/0/content/0/text".into(),
            bytes: [4, 8]
        }
    );
    run.calls[1].recorded_request.as_mut().unwrap().body = json!({"input":"ééé"}).to_string();
    assert_eq!(location(&run), Location::Multiple);
    run.calls[1].recorded_request.as_mut().unwrap().body = json!({"input":"other"}).to_string();
    assert_eq!(location(&run), Location::NoLiteralMatch);
    let message = "🙂\n['Café\\'s menu']\nQuestion";
    run.calls[0].retrieval.as_mut().unwrap().documents[0].text = Some("Café's menu".into());
    run.calls[1].recorded_request.as_mut().unwrap().body = json!({"input":message}).to_string();
    let start = message.find("Café").unwrap();
    assert_eq!(
        location(&run),
        Location::QuotedListMatch {
            pointer: "/input".into(),
            bytes: [start, start + r"Café\'s menu".len()]
        }
    );
    run.calls[1].recorded_request.as_mut().unwrap().body =
        json!({"input":format!("{message}\nCafé's menu")}).to_string();
    assert_eq!(location(&run), Location::Multiple);
    run.calls[0].retrieval.as_mut().unwrap().documents[0].availability = Availability::Redacted;
    assert_eq!(location(&run), Location::SourceUnavailable);
    run.calls[1].recorded_request = None;
    assert_eq!(location(&run), Location::RequestUnavailable);
    run.calls[0].ended_at = None;
    let report = request_evidence(&run, &run.calls[1]);
    assert_eq!(report.unordered_retrievals, 1);
    assert!(report.sources.is_empty());
}

#[test]
fn locates_a_complete_json_content_string_without_accepting_ambiguous_copies() {
    use a2context::document_handoffs::request::{request_evidence, Location};
    let mut run = otlp::import(&fixture()).unwrap().remove(0);
    let source = "Café\nRead \"the return policy\".";
    run.calls[0].retrieval.as_mut().unwrap().documents[0].text = Some(source.into());
    let literal = r#""Caf\u00e9\nRead \"the return policy\".""#;
    let record = format!(r#"{{"reference_id":"1","content":{literal}}}"#);
    let prefix = "🙂 Retrieved sources\r\n";
    let message = format!("{prefix}  {record}\r\nQuestion");
    let start = message.find(literal).unwrap();
    let location = |run: &mut a2context::Run, message: &str| {
        run.calls[1].recorded_request.as_mut().unwrap().body =
            json!({"messages":[{"role":"system","content":message}]}).to_string();
        request_evidence(run, &run.calls[1])
            .sources
            .remove(1)
            .location
    };
    assert_eq!(
        location(&mut run, &message),
        Location::JsonContentMatch {
            pointer: "/messages/0/content".into(),
            bytes: [start, start + literal.len()],
        }
    );
    assert_eq!(
        serde_json::from_str::<String>(&message[start..start + literal.len()]).unwrap(),
        source
    );
    for duplicate in [
        format!("{message}\n{record}"),
        format!("{message}\n{source}"),
    ] {
        assert_eq!(location(&mut run, &duplicate), Location::Multiple);
    }
    for invalid in [
        format!(r#"{{"content":{{"text":{literal}}}}}"#),
        format!(r#"{{"content":"another value","label":{literal}}}"#),
        format!(r#"{{"content":{literal},"content":"another value"}}"#),
    ] {
        assert_eq!(location(&mut run, &invalid), Location::NoLiteralMatch);
    }
}

#[test]
fn locates_html_escaped_text_and_keeps_ambiguous_delivery_unresolved() {
    use a2context::document_handoffs::request::{request_evidence, Location};
    let mut run = otlp::import(&fixture()).unwrap().remove(0);
    let source = "Café's <new> menu & \"prices\"";
    let encoded = "Café&#x27;s &lt;new&#62; menu &amp; &quot;prices&#X22;";
    run.calls[0].retrieval.as_mut().unwrap().documents[0].text = Some(source.into());
    let prefix = "🧪 &amp;\n<reference>\n";
    let message = format!("{prefix}{encoded}\n</reference>");
    let location = |run: &mut a2context::Run, message: &str| {
        run.calls[1].recorded_request.as_mut().unwrap().body =
            json!({"messages":[{"role":"user","content":message}]}).to_string();
        request_evidence(run, &run.calls[1])
            .sources
            .remove(1)
            .location
    };
    let Location::HtmlEntityMatch { pointer, bytes } = location(&mut run, &message) else {
        panic!("expected a received range for the escaped source");
    };
    assert_eq!(pointer, "/messages/0/content");
    assert_eq!(bytes, [prefix.len(), prefix.len() + encoded.len()]);
    assert_eq!(&message[bytes[0]..bytes[1]], encoded);
    for duplicate in [
        format!("{message}\n{source}"),
        format!("{message}\n{encoded}"),
    ] {
        assert_eq!(location(&mut run, &duplicate), Location::Multiple);
    }
    for invalid in [
        encoded.replace("&#x27;", "&amp;#x27;"),
        encoded.replace("&#x27;", "&#x+27;"),
        encoded.replace("&#x27;", "&#x27"),
        encoded.replace("Café", "Caf&eacute;"),
    ] {
        assert_eq!(location(&mut run, &invalid), Location::NoLiteralMatch);
    }
}

#[test]
fn binds_changed_document_text_to_both_capture_stages() {
    use a2context::document_handoffs::request::{request_evidence, Location};
    let mut run = otlp::import(&fixture()).unwrap().remove(0);
    assert!(request_evidence(&run, &run.calls[1]).delivered_documents[0].text_matches);
    assert!(request_evidence(&run, &run.calls[1]).delivered_documents[0]
        .change
        .is_none());

    run.calls[0].retrieval.as_mut().unwrap().documents[0].text =
        Some("Returns are accepted within 90 days.".into());
    let report = request_evidence(&run, &run.calls[1]);
    let [delivery] = &report.delivered_documents[..] else {
        panic!("expected one document comparison");
    };
    assert_eq!(delivery.document_identity, "policy-current");
    assert_eq!(delivery.retrieval_call, run.calls[0].id);
    assert_eq!(delivery.received_item, run.calls[1].context[1].id);
    assert_eq!(
        delivery.retrieval_evidence.field,
        "retrieval.documents.0.document.content"
    );
    assert!(!delivery.text_matches);
    let change = delivery.change.as_ref().unwrap();
    assert_eq!(change.retrieved.excerpt, "9");
    assert_eq!(change.request.excerpt, "3");
    assert_eq!(change.retrieved.bytes, [28, 29]);
    assert_eq!(change.request.bytes, [28, 29]);
    assert_eq!(report.sources[1].location, Location::NoLiteralMatch);
    assert_eq!(
        delivery.request_location,
        Location::Unique {
            pointer: "/messages/1/content/0/document/content".into(),
            bytes: [0, "Returns are accepted within 30 days.".len()]
        }
    );

    let mut duplicate = run.calls[0].clone();
    duplicate.id.push_str("-duplicate");
    run.calls.push(duplicate);
    assert!(request_evidence(&run, &run.calls[1])
        .delivered_documents
        .is_empty());
    run.calls.pop();

    run.calls[0].ended_at = None;
    assert!(request_evidence(&run, &run.calls[1])
        .delivered_documents
        .is_empty());
    let mut run = otlp::import(&fixture()).unwrap().remove(0);
    run.calls[1].recorded_request.as_mut().unwrap().body = json!({"input":"Other"}).to_string();
    assert!(request_evidence(&run, &run.calls[1])
        .delivered_documents
        .is_empty());
}

#[test]
fn shows_removed_unicode_text_at_the_request_boundary_before_any_reply() {
    use a2context::document_handoffs::request::request_evidence;
    let mut run = otlp::import(&fixture()).unwrap().remove(0);
    let received = run.calls[1].context[1].text.as_deref().unwrap().to_owned();
    let removed = "Vérification required. ";
    run.calls[0].retrieval.as_mut().unwrap().documents[0].text =
        Some(format!("{removed}{received}"));
    run.calls[1].decisions.clear();

    let receipt = request_evidence(&run, &run.calls[1]);
    let [match_] = receipt.delivered_documents.as_slice() else {
        panic!("expected one document comparison");
    };
    let change = match_.change.as_ref().unwrap();
    assert_eq!(change.retrieved.excerpt, removed);
    assert_eq!(change.retrieved.bytes, [0, removed.len()]);
    assert_eq!(change.request.excerpt, "");
    assert_eq!(change.request.bytes, [0, 0]);
}

#[test]
fn preserves_reported_cardinality_without_disclosing_retrieval_content() {
    for (output, indexed, direct, expected) in [
        (None, false, false, None),
        (Some("__REDACTED__"), false, false, None),
        (Some("truncated"), false, false, None),
        (Some(r#"{"documents":false}"#), false, false, None),
        (None, true, false, None),
        (None, false, true, Some(0)),
        (Some(r#"{"documents":[]}"#), false, false, Some(0)),
        (
            Some(r#"{"documents":[{"text":"private passage"}]}"#),
            false,
            false,
            Some(1),
        ),
        (Some(r#"{"documents":[{}]}"#), false, true, None),
        (Some(r#"{"documents":[]}"#), true, false, None),
    ] {
        let mut export = fixture();
        let retriever = spans(&mut export)
            .iter_mut()
            .find(|s| {
                s["attributes"].as_array().unwrap().iter().any(|a| {
                    a["key"] == "openinference.span.kind"
                        && a["value"]["stringValue"] == "RETRIEVER"
                })
            })
            .unwrap();
        let id = retriever["spanId"].as_str().unwrap().to_owned();
        let attrs = retriever["attributes"].as_array_mut().unwrap();
        attrs.retain(|a| {
            !a["key"]
                .as_str()
                .unwrap()
                .starts_with("retrieval.documents")
                && a["key"] != "output.value"
        });
        if let Some(text) = output {
            attrs.push(json!({"key":"output.value","value":{"stringValue":text}}));
        }
        if indexed {
            attrs.push(json!({"key":"retrieval.documents.2.document.id","value":{"stringValue":"private id"}}));
        }
        if direct {
            attrs.push(json!({"key":"retrieval.documents","value":{"arrayValue":{"values":[]}}}));
        }
        for content in [false, true] {
            let policy = otlp::CapturePolicy {
                content,
                metadata: &Default::default(),
            };
            let batch = otlp::prepare_stored(&export, &policy, |_| Ok(Default::default())).unwrap();
            let (_, stored, run) = batch.into_updates().next().unwrap();
            let run = run.unwrap();
            let retrieval = run
                .calls
                .iter()
                .find(|c| c.id == id)
                .unwrap()
                .retrieval
                .as_ref()
                .unwrap();
            assert_eq!(retrieval.reported_count.as_ref().map(|r| r.value), expected);
            if let Some(count) = &retrieval.reported_count {
                assert_eq!(count.evidence.span_id.as_ref(), Some(&id));
                assert_eq!(
                    count.evidence.field,
                    if direct {
                        "retrieval.documents"
                    } else {
                        "output.value#/documents"
                    }
                );
            }
            if !content {
                let raw = serde_json::to_string(&stored).unwrap();
                assert!(!raw.contains("private passage") && !raw.contains("private id"));
            }
            let retry = otlp::prepare_stored(&export, &policy, |_| Ok(stored.clone())).unwrap();
            assert!(retry.is_empty());
        }
    }
}
