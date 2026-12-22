use relay_core::usage::estimate::{
    estimate_from_json, estimate_from_sse, estimate_input_tokens, estimate_output_tokens,
    estimate_tokens_text,
};
use serde_json::json;

#[test]
fn text_formula_matches_plan_examples() {
    assert_eq!(estimate_tokens_text(""), 1);
    assert_eq!(estimate_tokens_text("hello world"), 3);
    assert_eq!(estimate_tokens_text("你好"), 2);
}

#[test]
fn single_message_estimate_is_five() {
    let req = json!({"messages": [{"role": "user", "content": "hi"}]});
    let first = estimate_input_tokens(&req);
    assert_eq!(first, 5);
    let second = estimate_input_tokens(&req);
    assert_eq!(first, second);
}

#[test]
fn content_parts_and_tools_are_counted() {
    let parts_req = json!({
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "hi"},
                {"type": "text", "text": "hello world"}
            ]
        }]
    });
    assert_eq!(estimate_input_tokens(&parts_req), 4 + 1 + 3);

    let tools = json!([{
        "type": "function",
        "function": {
            "name": "lookup",
            "description": "look up a value",
            "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}
        }
    }]);
    let base = json!({"messages": [{"role": "user", "content": "hi"}]});
    let with_tools = json!({
        "messages": [{"role": "user", "content": "hi"}],
        "tools": tools
    });
    let expected_tools_tokens = estimate_tokens_text(&serde_json::to_string(&tools).unwrap());
    assert_eq!(
        estimate_input_tokens(&with_tools),
        estimate_input_tokens(&base) + expected_tools_tokens
    );
}

#[test]
fn output_estimation_is_deterministic() {
    assert_eq!(estimate_output_tokens("hello world", ""), 3);
    assert_eq!(estimate_output_tokens("hello world", "hi"), 4);
    assert_eq!(estimate_output_tokens("", ""), 0);
    assert_eq!(
        estimate_output_tokens("你好", "hello world"),
        estimate_output_tokens("你好", "hello world")
    );
}

#[test]
fn estimate_from_json_maps_input_and_output() {
    let req = json!({"messages": [{"role": "user", "content": "hi"}]});
    let resp = json!({
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "hello world",
                "reasoning_content": "hi"
            }
        }]
    });
    let usage = estimate_from_json(&req, &resp);
    assert!(usage.estimated);
    assert_eq!(usage.input_tokens, 5);
    assert_eq!(usage.output_tokens, 4);
    assert_eq!(usage.cache_read_tokens, 0);
    assert_eq!(usage.cache_write_tokens, 0);
    assert_eq!(usage.reasoning_tokens, 0);
    assert_eq!(usage, estimate_from_json(&req, &resp));
}

#[test]
fn estimate_from_sse_uses_collected_deltas() {
    let req = json!({"messages": [{"role": "user", "content": "hi"}]});
    let usage = estimate_from_sse(&req, "hello world", "hi");
    assert!(usage.estimated);
    assert_eq!(usage.input_tokens, 5);
    assert_eq!(usage.output_tokens, 4);
    assert_eq!(usage, estimate_from_sse(&req, "hello world", "hi"));
}
