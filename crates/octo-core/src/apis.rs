//! Direct connections to OpenAI-compatible APIs: a model without a CLI agent around it.
use crate::error::CoreError;
use crate::policy::is_local_url;
use crate::providers::ProviderKind;
use crate::settings::{Settings, mask_key, valid_url};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

const MAX_APIS: usize = 50;
const MAX_NAME: usize = 64;
const GONE: CoreError = CoreError::Invalid("this chat's API is no longer in Settings");

/// A connection as stored in the settings file.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiConnection {
    pub id: String,
    pub name: String,
    /// API root, e.g. `http://127.0.0.1:11434/v1`.
    pub url: String,
    pub key: Option<String>,
    /// The model new chats start with.
    pub model: String,
}

/// What the API returns: the key is masked.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ApiView {
    pub id: String,
    pub name: String,
    pub url: String,
    pub key: Option<String>,
    pub model: String,
    /// Private chats may use it.
    pub is_local: bool,
}

/// A new connection, or with `id` a change of one.
#[derive(Clone, Deserialize, TS)]
#[ts(export)]
pub struct ApiInput {
    #[ts(optional)]
    pub id: Option<String>,
    pub name: String,
    pub url: String,
    /// Absent: the stored key, if the address stays the same. `""`: none.
    #[ts(optional)]
    pub key: Option<String>,
    pub model: String,
}

/// A connection as an assistant for a new chat.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ApiRef {
    pub id: String,
    pub name: String,
    pub model: String,
}

impl ApiConnection {
    pub fn view(&self) -> ApiView {
        ApiView {
            id: self.id.clone(),
            name: self.name.clone(),
            url: self.url.clone(),
            key: self.key.as_deref().map(mask_key),
            model: self.model.clone(),
            is_local: is_local_url(&self.url),
        }
    }

    pub fn as_ref(&self) -> ApiRef {
        ApiRef {
            id: self.id.clone(),
            name: self.name.clone(),
            model: self.model.clone(),
        }
    }
}

/// Where a chat's HTTP provider is reached. Empty for CLI agents.
#[derive(Clone, Default)]
pub(crate) struct Endpoint {
    /// For error messages.
    pub name: String,
    pub url: String,
    pub key: Option<String>,
}

impl Settings {
    pub fn api(&self, id: &str) -> Option<&ApiConnection> {
        self.apis.iter().find(|a| a.id == id)
    }

    /// Validates `input` and fills in the stored key. The key belongs to its address: another
    /// one never gets it.
    pub(crate) fn api_from(&self, input: ApiInput) -> Result<ApiConnection, CoreError> {
        let old = match &input.id {
            Some(id) => Some(self.api(id).ok_or(CoreError::NotFound)?),
            None => None,
        };
        let name = input.name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control)
        {
            return Err(CoreError::Invalid("the name must have 1 to 64 characters"));
        }
        let url = input.url.trim().trim_end_matches('/');
        if !valid_url(url, &["http", "https"]) {
            return Err(CoreError::Invalid(
                "the address must start with http:// or https://",
            ));
        }
        if url.contains(['?', '#']) {
            return Err(CoreError::Invalid(
                "the address must end with its path, without ? or #",
            ));
        }
        let key = match input.key.as_deref().map(str::trim) {
            Some(k) if k.chars().any(|c| !c.is_ascii_graphic()) => {
                return Err(CoreError::Invalid(
                    "the key has characters a key cannot have",
                ));
            }
            Some(k) => (!k.is_empty()).then(|| k.to_string()),
            None => old.filter(|o| o.url == url).and_then(|o| o.key.clone()),
        };
        Ok(ApiConnection {
            id: input.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            name: name.into(),
            url: url.into(),
            key,
            model: input.model.trim().into(),
        })
    }

    pub(crate) fn put_api(&mut self, api: ApiConnection) -> Result<(), CoreError> {
        if let Some(a) = self.apis.iter_mut().find(|a| a.id == api.id) {
            *a = api;
        } else if self.apis.len() < MAX_APIS {
            self.apis.push(api);
        } else {
            return Err(CoreError::Invalid("too many APIs"));
        }
        Ok(())
    }

    /// The endpoint of `kind`, for an API the one of `connection`.
    pub(crate) fn endpoint(
        &self,
        kind: ProviderKind,
        connection: Option<&str>,
        openrouter_base: &str,
    ) -> Result<Endpoint, CoreError> {
        Ok(match kind {
            ProviderKind::Claude | ProviderKind::Antigravity => Endpoint::default(),
            ProviderKind::Ollama => Endpoint {
                name: "Ollama".into(),
                url: self.ollama_url.clone(),
                key: None,
            },
            ProviderKind::OpenRouter => Endpoint {
                name: "OpenRouter".into(),
                url: openrouter_base.into(),
                key: self.openrouter_api_key.clone(),
            },
            ProviderKind::Api => {
                let a = connection.and_then(|c| self.api(c)).ok_or(GONE)?;
                Endpoint {
                    name: a.name.clone(),
                    url: a.url.clone(),
                    key: a.key.clone(),
                }
            }
        })
    }
}
