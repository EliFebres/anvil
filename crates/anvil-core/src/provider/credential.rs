//! What authenticates a request to a model: nothing, or one secret header.
//!
//! Security rule: a credential leaves this module only as a header that
//! `net::HttpRequest::api_key` binds to the `host:port` of the model it is
//! for, so it cannot be sent anywhere else. Its value never appears in a
//! `Debug` print.

use anvil_types::policy::{Api, ModelPolicy, ProviderKind};

/// A header that carries a secret.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretHeader {
    /// The header's name.
    pub name: &'static str,
    /// The full header value, such as `Bearer <key>`.
    pub value: String,
    /// The secret itself, removed from any error text a server sends back.
    pub secret: String,
}

impl std::fmt::Debug for SecretHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretHeader")
            .field("name", &self.name)
            .field("value", &"[redacted]")
            .finish()
    }
}

/// How the requests to one model are authenticated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credential {
    /// Requests carry no key.
    None,
    /// A static API key, read once from the variable the policy names.
    Static(SecretHeader),
}

impl Credential {
    /// The credential for a static key, in the header the server expects.
    ///
    /// An OpenAI-compatible server takes a bearer token. A Foundry resource
    /// takes the key in `api-key` on its OpenAI route and in `x-api-key`
    /// on its Claude route.
    ///
    /// # Arguments
    ///
    /// * `model` - The policy's `[model]` table.
    /// * `api` - The route of the model the key is for.
    /// * `key` - The key.
    ///
    /// # Returns
    ///
    /// The credential.
    pub fn static_key(model: &ModelPolicy, api: Api, key: String) -> Self {
        let (name, value) = match (model.provider, api) {
            (ProviderKind::OpenAiCompatible, _) => ("authorization", format!("Bearer {key}")),
            (ProviderKind::AzureFoundry, Api::Openai) => ("api-key", key.clone()),
            (ProviderKind::AzureFoundry, Api::Anthropic) => ("x-api-key", key.clone()),
        };
        Self::Static(SecretHeader {
            name,
            value,
            secret: key,
        })
    }

    /// The header to attach to the next request.
    ///
    /// # Returns
    ///
    /// The header, or `None` when requests carry no key.
    pub fn header(&self) -> Option<SecretHeader> {
        match self {
            Self::None => None,
            Self::Static(header) => Some(header.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::model_policy;

    #[test]
    fn each_server_gets_the_key_in_the_header_it_expects() {
        let generic = model_policy("https://m.example/v1");
        let foundry = ModelPolicy {
            provider: ProviderKind::AzureFoundry,
            ..generic.clone()
        };
        let header = |model: &ModelPolicy, api| {
            Credential::static_key(model, api, "k1".to_owned())
                .header()
                .expect("a header")
        };
        let bearer = header(&generic, Api::Openai);
        assert_eq!(
            (bearer.name, bearer.value.as_str()),
            ("authorization", "Bearer k1")
        );
        let openai = header(&foundry, Api::Openai);
        assert_eq!((openai.name, openai.value.as_str()), ("api-key", "k1"));
        let claude = header(&foundry, Api::Anthropic);
        assert_eq!((claude.name, claude.value.as_str()), ("x-api-key", "k1"));
        assert_eq!(Credential::None.header(), None);
    }

    #[test]
    fn a_credential_does_not_print_its_secret() {
        let credential = Credential::static_key(
            &model_policy("https://m.example/v1"),
            Api::Openai,
            "s3cret".to_owned(),
        );
        assert!(!format!("{credential:?}").contains("s3cret"));
    }
}
