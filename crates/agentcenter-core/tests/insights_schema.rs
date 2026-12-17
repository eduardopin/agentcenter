//! Schema contract of the `insights --json` document: the version is always
//! serialized, and a document written before the field existed still reads.

use agentcenter_core::insights::{INSIGHTS_SCHEMA_VERSION, Insights};
use serde_json::json;

#[test]
fn insights_serializes_the_schema_version() {
    let doc: Insights = serde_json::from_value(json!({
        "schema_version": 1,
        "taken_at_ms": 1,
        "briefing": {"text": "rule text", "source": "rules", "rejected": null},
        "findings": []
    }))
    .unwrap();
    let value = serde_json::to_value(&doc).unwrap();
    assert_eq!(value["schema_version"], json!(INSIGHTS_SCHEMA_VERSION));
    assert_eq!(value["schema_version"], json!(1));
}

#[test]
fn insights_without_schema_version_reads_as_version_one() {
    let doc: Insights = serde_json::from_value(json!({
        "taken_at_ms": 7,
        "briefing": {"text": "rule text", "source": "rules", "rejected": "model refused"},
        "findings": [{
            "id": "all_clear",
            "severity": "info",
            "score": 0,
            "text": "nothing needs attention",
            "must": ["0"]
        }]
    }))
    .unwrap();
    assert_eq!(doc.schema_version, 1);
    assert_eq!(doc.taken_at_ms, 7);
    assert_eq!(doc.findings[0].id, "all_clear");
    let value = serde_json::to_value(&doc).unwrap();
    assert_eq!(value["schema_version"], json!(1));
}
