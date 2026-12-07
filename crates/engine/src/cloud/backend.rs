use super::cli::{
    CliSpawnResult, CloudCliPrompt, CloudCliSpawnOptions, CommandSpec, DevinCloudCli,
};
use super::client::{CloudError, DevinCloudApi, WorkerPollOutcome};
use super::tail::CloudWorkerCache;
use super::types::{CreateSessionRequest, DevinSession};
use std::ffi::OsStr;

/// Cohesive Devin Cloud worker backend used by the orchestrator. API transport
/// is preferred because it returns structured metadata; the CLI transport is
/// retained for installations that only have CLI authentication.
#[derive(Clone, Debug)]
pub struct DevinCloudBackend {
    api: Option<DevinCloudApi>,
    cli: DevinCloudCli,
}

impl Default for DevinCloudBackend {
    fn default() -> Self {
        Self::from_env()
    }
}

impl DevinCloudBackend {
    pub fn new(api: Option<DevinCloudApi>, cli: DevinCloudCli) -> Self {
        Self { api, cli }
    }

    pub fn from_env() -> Self {
        Self::new(DevinCloudApi::from_env().ok(), DevinCloudCli::default())
    }

    pub fn api(&self) -> Option<&DevinCloudApi> {
        self.api.as_ref()
    }

    pub fn cli(&self) -> &DevinCloudCli {
        &self.cli
    }

    /// Spawns through the API when configured, otherwise through the CLI. The
    /// returned variant tells the orchestrator which metadata guarantees exist.
    pub async fn spawn_prompt(
        &self,
        prompt: impl Into<String>,
    ) -> Result<CloudWorkerSpawn, CloudError> {
        let prompt = prompt.into();
        if let Some(api) = &self.api {
            return api
                .create_session(&CreateSessionRequest::new(prompt))
                .await
                .map(|session| CloudWorkerSpawn::Api(Box::new(session)));
        }
        self.cli
            .spawn(&CloudCliSpawnOptions {
                prompt: CloudCliPrompt::Inline(prompt),
                ..CloudCliSpawnOptions::default()
            })
            .await
            .map(CloudWorkerSpawn::Cli)
    }

    pub async fn spawn_api(
        &self,
        request: &CreateSessionRequest,
    ) -> Result<DevinSession, CloudError> {
        self.api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .create_session(request)
            .await
    }

    pub async fn spawn_cli(
        &self,
        options: &CloudCliSpawnOptions,
    ) -> Result<CliSpawnResult, CloudError> {
        self.cli.spawn(options).await
    }

    pub async fn poll_worker_tail(
        &self,
        session_id: &str,
        cache: &mut CloudWorkerCache,
    ) -> Result<WorkerPollOutcome, CloudError> {
        self.api
            .as_ref()
            .ok_or(CloudError::InvalidConfiguration(
                "Devin API is not configured",
            ))?
            .poll_worker_tail(session_id, cache)
            .await
    }

    pub fn attach_command(&self, session_id_or_url: impl AsRef<OsStr>) -> CommandSpec {
        self.cli.attach_command(session_id_or_url)
    }

    pub fn ssh_command<I, S>(
        &self,
        session_id_or_url: impl AsRef<OsStr>,
        extra_args: I,
    ) -> CommandSpec
    where
        I: IntoIterator<Item = S>,
        S: Into<std::ffi::OsString>,
    {
        self.cli.ssh_command(session_id_or_url, extra_args)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CloudWorkerSpawn {
    Api(Box<DevinSession>),
    Cli(CliSpawnResult),
}

impl CloudWorkerSpawn {
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Api(session) => Some(session.session_id.as_str()),
            Self::Cli(result) => result.session_id.as_deref(),
        }
    }

    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Api(session) => (!session.url.is_empty()).then_some(session.url.as_str()),
            Self::Cli(result) => result.url.as_deref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_spawn_metadata_across_transports() {
        let api = CloudWorkerSpawn::Api(Box::new(DevinSession {
            session_id: "devin-api".into(),
            url: "https://app.devin.ai/sessions/devin-api".into(),
            ..DevinSession::default()
        }));
        assert_eq!(api.session_id(), Some("devin-api"));
        assert_eq!(api.url(), Some("https://app.devin.ai/sessions/devin-api"));
        let cli = CloudWorkerSpawn::Cli(CliSpawnResult {
            stdout: String::new(),
            stderr: String::new(),
            session_id: Some("devin-cli".into()),
            url: None,
        });
        assert_eq!(cli.session_id(), Some("devin-cli"));
        assert_eq!(cli.url(), None);
    }
}
