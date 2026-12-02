//! A manual smoke test against a real endpoint. Ignored by default.
//!
//! Run with:
//!
//! ```text
//! ANVIL_LIVE_ENDPOINT=https://host/v1 ANVIL_LIVE_MODEL=name \
//! ANVIL_LIVE_KEY_ENV=ANVIL_API_KEY \
//! cargo test -p anvil-core --test live -- --ignored --nocapture
//! ```

use anvil_core::provider::{self, CompletionRequest, Event, Message, TokenBudget};
use anvil_types::policy::ModelPolicy;
use futures_util::StreamExt;

#[tokio::test]
#[ignore = "needs a live endpoint; see the module docs"]
async fn live_endpoint_answers_pong() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
    let model = ModelPolicy {
        endpoint: var("ANVIL_LIVE_ENDPOINT"),
        name: var("ANVIL_LIVE_MODEL"),
        context_window: 32_000,
        api_key_env: std::env::var("ANVIL_LIVE_KEY_ENV").ok(),
        ca_bundle: None,
        client_cert: None,
        client_key: None,
        proxy: None,
        tool_calls: anvil_types::policy::ToolCalls::Native,
    };
    let egress = provider::Egress::from_model(&model).expect("a usable endpoint");
    let provider = provider::from_policy(&model, TokenBudget::shared(100_000), &egress)
        .expect("provider builds");
    let request = CompletionRequest {
        system: "You are terse.".to_owned(),
        messages: vec![Message::user("Reply with the single word: pong")],
        max_output_tokens: Some(256),
        ..CompletionRequest::default()
    };
    let mut events = provider.complete(request);
    let mut text = String::new();
    let mut done = false;
    while let Some(item) = events.next().await {
        let event = item.expect("stream item");
        println!("{event:?}");
        match event {
            Event::TextDelta(delta) => text.push_str(&delta),
            Event::Done { .. } => done = true,
            _ => {}
        }
    }
    assert!(done, "stream must end with Done");
    assert!(text.to_lowercase().contains("pong"), "got: {text}");
}
