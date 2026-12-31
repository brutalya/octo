//! The APIs of the settings and the chats on them.
use super::Hub;
use super::check_model;
use crate::apis::ApiInput;
use crate::error::CoreError;
use crate::policy::{check_thread, is_local_url};
use crate::providers::{ModelInfo, ProviderKind, openrouter};
use crate::settings::{Settings, SettingsView};
use crate::storage::{Approval, Space, Thread};

impl Hub {
    /// The client for a model server at `url`.
    pub(super) fn http_for(&self, url: &str) -> &reqwest::Client {
        if is_local_url(url) {
            &self.local_http
        } else {
            &self.http
        }
    }

    /// Adds an API, or changes the one with the input's id.
    pub fn save_api(&self, input: ApiInput) -> Result<SettingsView, CoreError> {
        self.change_apis(|s| {
            let api = s.api_from(input)?;
            let model = Some(api.model.as_str()).filter(|m| !m.is_empty());
            check_model(ProviderKind::Api, model, None)?;
            s.put_api(api)
        })
    }

    /// Its chats stay and can be read.
    pub fn remove_api(&self, id: &str) -> Result<SettingsView, CoreError> {
        self.change_apis(|s| {
            s.api(id).ok_or(CoreError::NotFound)?;
            s.apis.retain(|a| a.id != id);
            Ok(())
        })
    }

    fn change_apis(
        &self,
        change: impl FnOnce(&mut Settings) -> Result<(), CoreError>,
    ) -> Result<SettingsView, CoreError> {
        let mut s = self.settings.write().unwrap_or_else(|e| e.into_inner());
        let mut next = s.clone();
        change(&mut next)?;
        next.save(&self.config.settings_path())?;
        *s = next;
        // asked anew: the server may have been changed too
        self.context_limits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        Ok(s.view_with(&self.node_id, &self.files.public_dir()))
    }

    /// The models at an address that is not saved yet.
    pub async fn check_api(&self, input: ApiInput) -> Result<Vec<ModelInfo>, CoreError> {
        let mut s = self.settings_snapshot();
        let api = s.api_from(input)?;
        let id = api.id.clone();
        s.put_api(api)?;
        self.models_of(&s, &id).await
    }

    pub async fn api_models(&self, id: &str) -> Result<Vec<ModelInfo>, CoreError> {
        self.models_of(&self.settings_snapshot(), id).await
    }

    async fn models_of(&self, s: &Settings, id: &str) -> Result<Vec<ModelInfo>, CoreError> {
        let at = s.endpoint(ProviderKind::Api, Some(id), "")?;
        openrouter::models(self.http_for(&at.url), &at).await
    }

    /// `model`: `None` for the API's own.
    pub fn create_api_thread(
        &self,
        space: Space,
        approval: Approval,
        connection: &str,
        model: Option<&str>,
    ) -> Result<Thread, CoreError> {
        let s = self.settings_snapshot();
        let api = s.api(connection).ok_or(CoreError::Invalid("no such API"))?;
        check_thread(space, ProviderKind::Api, &api.url)?;
        let model = model.map(str::trim).filter(|m| !m.is_empty());
        let model = model.unwrap_or(&api.model);
        check_model(ProviderKind::Api, Some(model), None)?;
        Ok(self
            .storage
            .create_api_thread(space, approval, &api.id, model)?)
    }
}
