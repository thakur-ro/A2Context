use a2context::otlp::{self, CapturePolicy, StoredTrace};
use serde_json::{json, Value};

const FIELD: &str = "gen_ai.tool.definitions";
const TRACE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn export(spans: Vec<Value>) -> Value {
    json!({"resourceSpans":[{"scopeSpans":[{"spans":spans}]}]})
}

fn span(id: usize, catalog: &Value) -> Value {
    json!({"traceId":TRACE,"spanId":format!("{id:016x}"),"attributes":[
        {"key":"gen_ai.operation.name","value":{"stringValue":"chat"}},
        {"key":"a2context.request.body","value":{"stringValue":"{\"messages\":[]}"}},
        {"key":FIELD,"value":catalog}
    ]})
}

fn capture(
    spans: Vec<Value>,
    previous: &StoredTrace,
    content: bool,
) -> Result<otlp::Batch, String> {
    let policy = CapturePolicy {
        content,
        metadata: &Default::default(),
    };
    otlp::prepare_stored(&export(spans), &policy, |_| Ok(previous.clone()))
}

#[test]
fn versions_and_anchors_survive_compaction_restart_and_retries() {
    let catalog =
        |version| json!([{"name":"lookup","description":"a".repeat(1100),"version":version}]);
    for string in [true, false] {
        let encode = |v: &Value| {
            if string {
                json!({"stringValue":v.to_string()})
            } else {
                let tool = &v[0];
                json!({"arrayValue":{"values":[{"kvlistValue":{"values":[
                    {"key":"name","value":{"stringValue":"lookup"}},
                    {"key":"description","value":{"stringValue":tool["description"]}},
                    {"key":"version","value":{"intValue":tool["version"].as_i64().unwrap().to_string()}}
                ]}}]}})
            }
        };
        let (v1, v2) = (encode(&catalog(1)), encode(&catalog(2)));
        let docs = vec![span(8, &v1), span(2, &v1), span(5, &v2), span(4, &v2)];
        let plain = otlp::import(&export(docs.clone())).unwrap().remove(0);
        let (_, snapshot, run) = capture(docs.clone(), &StoredTrace::default(), true)
            .unwrap()
            .into_updates()
            .next()
            .unwrap();
        assert_eq!(run.unwrap().calls, plain.calls);
        let stored = serde_json::to_string(&snapshot).unwrap();
        assert_eq!(stored.matches("catalog_source").count(), 2);
        assert_eq!(stored.matches(&"a".repeat(1100)).count(), 2);
        let restored: StoredTrace = serde_json::from_str(&stored).unwrap();
        let rebuilt = restored.normalize(TRACE).unwrap().unwrap();
        assert_eq!(rebuilt.calls, plain.calls);
        for call in &rebuilt.calls {
            let pending = restored.pending_request(&call.id).unwrap();
            let raw = &pending.attributes[FIELD];
            let schema: Value = if string {
                serde_json::from_str(raw.as_str().unwrap()).unwrap()
            } else {
                raw.clone()
            };
            let item = &call.context[0];
            assert_eq!(item.evidence.span_id.as_ref(), Some(&call.id));
            assert_eq!(item.evidence.part_index, Some(0));
            assert_eq!(
                serde_json::from_str::<Value>(item.text.as_ref().unwrap()).unwrap(),
                schema[0]
            );
        }
        assert!(capture(docs.clone(), &restored, true).unwrap().is_empty());
        assert!(capture(vec![span(2, &v2)], &restored, true).is_err());
        let (_, old, _) = otlp::Archive::default()
            .prepare(&export(docs.clone()))
            .unwrap()
            .into_updates()
            .next()
            .unwrap();
        let (_, upgraded, upgraded_run) = capture(vec![span(11, &v1)], &old, true)
            .unwrap()
            .into_updates()
            .next()
            .unwrap();
        assert_eq!(upgraded_run.unwrap().calls.len(), 5);
        assert_eq!(
            serde_json::to_string(&upgraded)
                .unwrap()
                .matches("catalog_source")
                .count(),
            3
        );
        let (_, private, _) = capture(docs, &StoredTrace::default(), false)
            .unwrap()
            .into_updates()
            .next()
            .unwrap();
        assert!(!serde_json::to_string(&private)
            .unwrap()
            .contains(&"a".repeat(1100)));
    }
}

#[test]
fn expanded_catalog_entries_are_bounded_before_normalization() {
    let values = vec![json!({"name":"a"}); 2049];
    let field = json!({"stringValue":serde_json::to_string(&values).unwrap()});
    let err = capture(
        (1..=9).map(|i| span(i, &field)).collect(),
        &StoredTrace::default(),
        true,
    )
    .err()
    .unwrap();
    assert_eq!(err, otlp::CATALOG_EXPANSION_LIMIT);
}
