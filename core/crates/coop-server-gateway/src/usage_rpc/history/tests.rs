use super::*;

#[test]
fn summary_deduplicates_cached_input_across_day_boundary()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let home = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("usage-rpc-{}", crate::random_hex(12)));
    let root = home.join("sessions");
    fs::create_dir_all(&root)?;
    let event = json!({"timestamp":"2026-01-01T18:00:00Z","payload":{"type":"token_count","info":{"last_token_usage":{
        "input_tokens":100,"cached_input_tokens":80,"output_tokens":30,"reasoning_output_tokens":10}}}});
    let model = json!({"type":"turn_context","payload":{"model":"test"}});
    fs::write(
        root.join("one.jsonl"),
        format!("{model}\n{event}\n{event}\n"),
    )?;
    let input = json!({"sinceDay":"2026-01-02","untilDay":"2026-01-02","timeZone":"Asia/Singapore","resolution":"hour"});
    let settings = json!({"usagePriceOverrides":{"test":{"inputCostPerMillionTokens":1000000,"cacheReadCostPerMillionTokens":500000,"outputCostPerMillionTokens":2000000}}});
    let result = aggregate(&home, &input, &settings, &[("codex", root)])?;
    assert_eq!(result["buckets"][0]["records"], 1);
    assert_eq!(result["buckets"][0]["totals"]["uncachedInputTokens"], 20);
    assert_eq!(result["buckets"][0]["costUsd"], 120.);
    assert_eq!(result["sources"][0]["distinctSessions"], 1);
    fs::remove_dir_all(home)?;
    Ok(())
}
