//! The model provider: one trait, the OpenAI-compatible wire protocol, and
//! the wrappers that make it retry, time out and respect a budget.
//!
//! [`from_policy`] builds the whole stack for the policy's `[model]` table.
//! Tests use a scripted provider (`fake`) and never touch the network; it
//! is compiled only for tests, so the shipped binary cannot select it.

pub mod budget;
pub mod error;
#[cfg(any(test, feature = "test-support"))]
pub mod fake;
mod http;
pub mod models;
pub mod openai;
pub mod retry;
pub mod sse;
pub mod text_tools;
pub mod types;

use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anvil_types::policy::ModelPolicy;
use futures_util::Stream;

pub use crate::net::Egress;

pub use budget::{Budgeted, SharedBudget, TokenBudget};
pub use error::ProviderError;
#[cfg(any(test, feature = "test-support"))]
pub use fake::{FakeProvider, Script};
pub use openai::OpenAiProvider;
pub use text_tools::TextTools;
pub use types::{
    CompletionRequest, Event, Message, ReasoningBlock, StopReason, ToolCall, ToolResult, ToolSpec,
    Usage,
};

/// The stream a completion produces.
///
/// Yields zero or more non-terminal events, then exactly one terminal item,
/// either `Ok(Event::Done)` or `Err`, then ends.
pub type EventStream = Pin<Box<dyn Stream<Item = Result<Event, ProviderError>> + Send + 'static>>;

/// Something that turns a request into a stream of events.
///
/// The method is synchronous so the trait is usable as `dyn Provider`; the
/// work happens inside the returned stream.
pub trait Provider: Send + Sync {
    /// Starts one completion.
    ///
    /// # Arguments
    ///
    /// * `request` - The prompt, history and tools.
    ///
    /// # Returns
    ///
    /// The event stream; see [`EventStream`] for its contract.
    fn complete(&self, request: CompletionRequest) -> EventStream;
}

impl<P: Provider + ?Sized> Provider for Box<P> {
    fn complete(&self, request: CompletionRequest) -> EventStream {
        (**self).complete(request)
    }
}

impl<P: Provider + ?Sized> Provider for Arc<P> {
    fn complete(&self, request: CompletionRequest) -> EventStream {
        (**self).complete(request)
    }
}

/// How long to wait for a TCP connection before giving up on an attempt.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Wall-clock seconds allowed for one completion, streaming and retries
/// included.
pub const REQUEST_TIMEOUT_S: u64 = 600;

/// How many times a request is retried on HTTP 429 or 5xx.
pub const MAX_RETRIES: u32 = 4;

/// Builds the provider stack for the policy's model.
///
/// The result is the OpenAI-compatible adapter wrapped in [`Budgeted`].
///
/// # Arguments
///
/// * `model` - The policy's `[model]` table.
/// * `budget` - The session's token budget.
/// * `egress` - Where requests may go and how connections are made. The
///   endpoint is checked here, before the key is read, and every request
///   is checked again when it is sent.
///
/// # Returns
///
/// The provider.
///
/// # Errors
///
/// [`ProviderError::Refused`] when `egress` does not allow the endpoint,
/// [`ProviderError::MissingApiKey`] when the policy names a key variable
/// that is unset or empty, or [`ProviderError::Transport`] when the HTTP
/// client cannot be built (such as an unreadable `[model] ca_bundle`).
pub fn from_policy(
    model: &ModelPolicy,
    budget: SharedBudget,
    egress: &Egress,
) -> Result<Box<dyn Provider>, ProviderError> {
    egress
        .check(&model.endpoint)
        .map_err(|error| ProviderError::Refused {
            detail: error.to_string(),
        })?;
    let api_key = match &model.api_key_env {
        Some(env) => Some(read_api_key(env)?),
        None => None,
    };
    build(model, api_key, budget, egress)
}

/// Reads the API key from the one environment variable the policy names.
///
/// # Arguments
///
/// * `env` - The variable's name, the policy's `[model] api_key_env`.
///
/// # Returns
///
/// The key.
///
/// # Errors
///
/// [`ProviderError::MissingApiKey`] when the variable is unset or empty.
pub fn read_api_key(env: &str) -> Result<String, ProviderError> {
    match std::env::var(env) {
        Ok(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(ProviderError::MissingApiKey {
            env: env.to_owned(),
        }),
    }
}

/// Builds the provider stack with an explicit API key, or none.
pub(crate) fn build(
    model: &ModelPolicy,
    api_key: Option<String>,
    budget: SharedBudget,
    egress: &Egress,
) -> Result<Box<dyn Provider>, ProviderError> {
    let client = crate::net::http_client(egress, CONNECT_TIMEOUT)
        .map_err(|error| ProviderError::transport(error.to_string()))?;
    let adapter = OpenAiProvider::new(model, api_key, client);
    Ok(Box::new(Budgeted::new(adapter, budget)))
}

/// Locks a mutex, recovering the data if another holder panicked.
pub(crate) fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::model_policy;

    #[test]
    fn a_named_key_variable_that_is_not_set_is_a_missing_api_key() {
        let model = ModelPolicy {
            api_key_env: Some("ANVIL_TEST_KEY_THAT_IS_NEVER_SET".to_owned()),
            ..model_policy("http://localhost:8000/v1")
        };
        let egress = Egress::from_model(&model).expect("usable");
        let result = from_policy(&model, TokenBudget::shared(10), &egress);
        assert!(matches!(
            result,
            Err(ProviderError::MissingApiKey { env }) if env == "ANVIL_TEST_KEY_THAT_IS_NEVER_SET"
        ));
    }

    #[test]
    fn a_policy_without_a_key_variable_builds_a_provider_that_sends_no_key() {
        let model = model_policy("http://localhost:8000/v1");
        let egress = Egress::from_model(&model).expect("usable");
        assert!(from_policy(&model, TokenBudget::shared(10), &egress).is_ok());
    }

    #[test]
    fn an_endpoint_the_rules_do_not_allow_is_refused_before_the_key_is_read() {
        let model = ModelPolicy {
            api_key_env: Some("ANVIL_TEST_KEY_THAT_IS_NEVER_SET".to_owned()),
            ..model_policy("http://localhost:8000/v1")
        };
        let elsewhere =
            Egress::from_model(&model_policy("http://localhost:8001/v1")).expect("usable");
        let result = from_policy(&model, TokenBudget::shared(10), &elsewhere);
        assert!(
            matches!(result, Err(ProviderError::Refused { .. })),
            "refused, not a missing key"
        );
    }

    #[tokio::test]
    async fn a_provider_redirected_elsewhere_sends_its_key_nowhere_else() {
        use futures_util::StreamExt;
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let home = MockServer::start().await;
        let other = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/v1/chat/completions", other.uri())),
            )
            .mount(&home)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&other)
            .await;
        let model = model_policy(&format!("{}/v1", home.uri()));
        let egress = Egress::from_model(&model).expect("usable");
        let provider = build(
            &model,
            Some("k1".to_owned()),
            TokenBudget::shared(1000),
            &egress,
        )
        .expect("builds");
        let items: Vec<_> = provider
            .complete(CompletionRequest::default())
            .collect()
            .await;
        assert!(
            matches!(
                items.last(),
                Some(Err(ProviderError::Http { status: 302, .. }))
            ),
            "{items:?}"
        );
        let sent = home.received_requests().await.expect("recorded");
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0]
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok()),
            Some("Bearer k1"),
            "the key went to its own host"
        );
        let leaked = other.received_requests().await.expect("recorded");
        assert!(leaked.is_empty(), "the other host received nothing");
    }

    #[tokio::test]
    async fn boxed_provider_is_provider() {
        use futures_util::StreamExt;
        let boxed: Box<dyn Provider> =
            Box::new(FakeProvider::new(vec![FakeProvider::text_turn("x")]));
        let shared: Arc<dyn Provider> =
            Arc::new(FakeProvider::new(vec![FakeProvider::text_turn("y")]));
        let wrapped = Budgeted::new(boxed, TokenBudget::shared(100));
        let items: Vec<_> = wrapped
            .complete(CompletionRequest::default())
            .collect()
            .await;
        assert_eq!(items[0], Ok(Event::TextDelta("x".to_owned())));
        let items: Vec<_> = shared
            .complete(CompletionRequest::default())
            .collect()
            .await;
        assert_eq!(items[0], Ok(Event::TextDelta("y".to_owned())));
    }
}
