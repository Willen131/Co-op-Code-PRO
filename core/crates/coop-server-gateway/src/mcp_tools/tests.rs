use super::*;

#[test]
fn schema_unions_preserve_sibling_constraints_and_exclusivity() {
    let schema = json!({
        "type":"object","additionalProperties":false,
        "properties":{"id":{"type":"string"},"count":{"type":"integer"}},
        "oneOf":[{"required":["id"]},{"required":["count"]}]
    });
    assert!(schema::validate_tool_args(&schema, &json!({"id":"x"})).is_ok());
    for bad in [
        json!({"id":"x","count":1}),
        json!({"id":3}),
        json!({"id":"x","extra":1}),
    ] {
        assert!(schema::validate_tool_args(&schema, &bad).is_err(), "{bad}");
    }
}
