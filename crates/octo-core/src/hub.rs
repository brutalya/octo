use crate::acp_run::AcpTurn;
use crate::actions::{Actions, Call, Tools};
use crate::apis::Endpoint;
use crate::approvals::{ApprovalBroker, PendingApproval};
use crate::attachments::{
    Loaded, MAX_ATTACHMENTS, MAX_READ_BYTES, MAX_TOTAL_BYTES, build_prompt, load, with_image_paths,
};
use crate::config::Config;
use crate::error::CoreError;
use crate::files::Files;
use crate::files::public::PublicFiles;
use crate::files::root::{self, MoveState, MoveStatus, RootCheck, RootError};
use crate::import::{self, SessionData, SessionSummary};
use crate::modules::ModuleError;
use crate::policy::PolicyError;
use crate::policy::{ModelReader, check_attachment, check_thread, is_local_url};
use crate::providers::{
    AgentEvent, AgyAcpDirs, ChatMessage, CliExtra, Effort, ImageData, Invocation, ModelInfo,
    ProviderKind, ProviderStatus, acp, antigravity, build_invocation, cli_models, detect, history,
    ollama, openrouter,
};
use crate::registry::ProcessRegistry;
use crate::run::{RunCtl, Store, drive};
use crate::settings::{Settings, SettingsPatch, SettingsView};
use crate::storage::{
    Approval, AttachmentRef, Message, NewImport, Origin, Role, Space, Storage, Thread,
};
use crate::tool_loop;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::mpsc;

mod apis;
mod takeover;
use takeover::{Launched, RunDir};

/// Upper bound on waiting for a cancelled run to end: longer than killing a process that
/// ignores SIGTERM takes, shorter than a tunneled request may take.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// Known context windows per (provider, url, model).
type ContextLimits = Arc<Mutex<HashMap<(ProviderKind, String, String), Option<u64>>>>;

/// Application facade used by the HTTP server (and later embedded in Tauri).
pub struct Hub {
    config: Config,
    storage: Arc<Storage>,
    registry: ProcessRegistry,
    files: Arc<Files>,
    settings: RwLock<Settings>,
    net: tokio::sync::watch::Sender<crate::settings::NetSettings>,
    http: reqwest::Client,
    /// For models at a local address: no proxy and no redirect can take a chat elsewhere.
    local_http: reqwest::Client,
    /// One entry per running thread (CLI and HTTP providers alike).
    runs: Arc<Mutex<HashMap<String, Arc<RunCtl>>>>,
    /// The next Octo is about to start: no new run starts here.
    leaving: AtomicBool,
    /// Runs handed over to it and what they had said: they still count as running here.
    left: Mutex<HashMap<String, takeover::Left>>,
    approvals: ApprovalBroker,
    /// Approval endpoint secrets of runs that use it: token -> (thread, event injector).
    run_tokens: Arc<Mutex<HashMap<String, RunApproval>>>,
    /// Serializes imports so the same session is never imported twice.
    import_lock: Mutex<()>,
    /// The last or running change of the files root (one at a time).
    files_move: Mutex<MoveStatus>,
    /// Serializes changes of the files root; the status lock is only held briefly so polling
    /// never waits for a folder check.
    files_root_lock: Mutex<()>,
    /// Ollama vision capability per (url, model), for the process lifetime.
    vision: Mutex<HashMap<(String, String), bool>>,
    /// Context windows of API models per (provider, url, model), for the process lifetime.
    context_limits: ContextLimits,
    /// Model lists of the CLI agents that have to be asked (agy), with when they were read.
    cli_models: Mutex<HashMap<ProviderKind, (std::time::Instant, Vec<ModelInfo>)>>,
    /// This device's node id (stamps private-file revisions, makes the suggested name distinct).
    node_id: String,
    /// Last `/context` per thread; one CLI run at a time per thread, later askers wait for it.
    breakdowns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<CachedBreakdown>>>>>,
}

/// A breakdown and the thread state it was read for (any message or model change is new).
struct CachedBreakdown {
    stamp: (i64, String, Option<String>),
    data: crate::providers::claude::ContextBreakdown,
}

/// Trusts the system's certificates; a minimal server may have none, then the built-in ones.
fn http_client(local: bool) -> reqwest::Result<reqwest::Client> {
    let builder = || {
        let b = reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
        if local {
            b.no_proxy().redirect(reqwest::redirect::Policy::none())
        } else {
            b
        }
    };
    builder().build().or_else(|_| {
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|c| reqwest::Certificate::from_der(c))
            .collect::<reqwest::Result<Vec<_>>>()?;
        builder().tls_certs_only(roots).build()
    })
}

impl Hub {
    /// `node_id` stamps the revisions of local private-file changes.
    pub fn new(config: Config, node_id: &str) -> Result<Self, CoreError> {
        std::fs::create_dir_all(&config.data_dir)?;
        let storage = Arc::new(Storage::open(&config.data_dir.join("octo.db"))?);
        let settings = Settings::load(&config.settings_path())?;
        let public = settings.public_dir(&config.data_dir);
        if let Some(r) = settings.files_root.as_deref().filter(|r| !r.is_dir()) {
            eprintln!(
                "octo: files folder {} is missing; Public files are in {} until it is back",
                r.display(),
                public.display()
            );
        }
        // the chosen folder is there: `public` inside it may be made, nothing above it
        let chosen = settings.files_root.as_deref().filter(|r| r.is_dir()).map(
            |r| -> Result<PublicFiles, CoreError> {
                Ok(PublicFiles::open_existing(&root::prepare(r)?)?)
            },
        );
        let missing = settings.files_root.is_some();
        let public = match chosen {
            Some(Ok(p)) => p,
            Some(Err(e)) => {
                eprintln!(
                    "octo: files folder cannot be used ({e}); Public files are in Octo's data folder"
                );
                PublicFiles::stand_in(&config.data_dir.join("public"))?
            }
            None if missing => PublicFiles::stand_in(&public)?,
            None => PublicFiles::open(&public)?,
        };
        let files = Files::open_with_public(&config.data_dir, public, node_id);
        let client =
            |local| http_client(local).map_err(|_| CoreError::Internal("cannot build http client"));
        let (http, local_http) = (client(false)?, client(true)?);
        Ok(Self {
            config: config.clone(),
            storage,
            registry: ProcessRegistry::default(),
            files: Arc::new(files),
            net: tokio::sync::watch::channel(settings.net()).0,
            settings: RwLock::new(settings),
            http,
            local_http,
            vision: Mutex::new(HashMap::new()),
            cli_models: Mutex::new(HashMap::new()),
            breakdowns: Mutex::new(HashMap::new()),
            context_limits: Arc::default(),
            node_id: node_id.to_owned(),
            approvals: ApprovalBroker::new(config.approval_timeout),
            run_tokens: Arc::default(),
            leaving: AtomicBool::new(false),
            left: Mutex::default(),
            runs: Arc::default(),
            import_lock: Mutex::new(()),
            files_move: Mutex::new(MoveStatus::default()),
            files_root_lock: Mutex::new(()),
        })
    }

    pub fn files(&self) -> &Arc<Files> {
        &self.files
    }

    fn settings_snapshot(&self) -> Settings {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Notifies when relay URL or node name change.
    pub fn watch_net(&self) -> tokio::sync::watch::Receiver<crate::settings::NetSettings> {
        self.net.subscribe()
    }

    /// Where this device keeps its data.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// A small text file from the web, such as the checksum of a release.
    pub async fn small_text(&self, url: &str) -> Result<String, CoreError> {
        const MAX: usize = 4096;
        let get = async {
            let mut r = self.http.get(url).send().await?.error_for_status()?;
            let mut text = Vec::new();
            while let Some(b) = r.chunk().await? {
                text.extend_from_slice(&b);
                if text.len() > MAX {
                    break;
                }
            }
            Ok::<_, reqwest::Error>(text)
        };
        let text = tokio::time::timeout(Duration::from_secs(20), get).await;
        let text = text.ok().and_then(Result::ok).filter(|t| t.len() <= MAX);
        text.and_then(|t| String::from_utf8(t).ok())
            .ok_or(CoreError::Internal("cannot fetch the file"))
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.config.data_dir
    }

    /// This device's node id.
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// Private files may be opened in other apps of this device.
    pub fn open_private(&self) -> bool {
        self.settings_snapshot().open_private
    }

    pub fn settings(&self) -> SettingsView {
        self.settings_snapshot()
            .view_with(&self.node_id, &self.files.public_dir())
    }

    /// Validates `picked` as the folder for Octo's files (`<picked>/octo`) and counts what the
    /// current and the new Public folder hold. Creates nothing.
    pub fn check_files_root(&self, picked: &Path) -> Result<RootCheck, CoreError> {
        let home = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf());
        Ok(root::check(
            picked,
            &self.config.data_dir,
            &self.files.public_dir(),
            home.as_deref(),
        )?)
    }

    fn set_move_status(&self, s: MoveStatus) -> MoveStatus {
        *self.files_move.lock().unwrap_or_else(|e| e.into_inner()) = s.clone();
        s
    }

    pub fn files_move_status(&self) -> MoveStatus {
        self.files_move
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Makes `<picked>/octo` Octo's files folder, its `public` folder the Public space.
    /// `move_files: false` switches at once and leaves the old files where they are. `true`
    /// starts a background move (needs a tokio runtime; see [`Self::files_move_status`]):
    /// the setting switches only after every file is moved, and threads working inside the
    /// old Public folder then work in the same place inside the new one.
    pub fn set_files_root(
        self: &Arc<Self>,
        picked: &Path,
        move_files: bool,
    ) -> Result<MoveStatus, CoreError> {
        let _one = self
            .files_root_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.files_move_status().state == MoveState::Moving {
            return Err(RootError::Moving.into());
        }
        let check = self.check_files_root(picked)?;
        // Nothing may land in the old folder while it is moved away. Frozen before runs are
        // counted: a run starting meanwhile sees the freeze (see `send_message`).
        let thaw = move_files.then(|| {
            self.files.set_public_moving(true);
            Thaw(self.files.clone())
        });
        if thaw.is_some()
            && !self
                .runs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        {
            return Err(RootError::Running.into());
        }
        let new_public = root::prepare(&check.root)?;
        let Some(thaw) = thaw else {
            self.switch_files_root(&check.root, &new_public, None)?;
            return Ok(self.set_move_status(MoveStatus {
                state: MoveState::Done,
                ..MoveStatus::default()
            }));
        };
        let started = self.set_move_status(MoveStatus {
            state: MoveState::Moving,
            total: check.current.files,
            ..MoveStatus::default()
        });
        let hub = self.clone();
        let old_public = self.files.public_dir();
        tokio::task::spawn_blocking(move || {
            let r = root::move_tree(&old_public, &new_public, &mut |done, total| {
                let mut s = hub.files_move.lock().unwrap_or_else(|e| e.into_inner());
                s.done = done;
                s.total = total;
            })
            .map_err(CoreError::from)
            .and_then(|renamed| {
                hub.switch_files_root(&check.root, &new_public, Some((&old_public, &renamed)))
            });
            drop(thaw);
            let mut s = hub.files_move.lock().unwrap_or_else(|e| e.into_inner());
            match r {
                Ok(()) => s.state = MoveState::Done,
                Err(e) => {
                    eprintln!("octo: moving Public files failed: {e}");
                    s.state = MoveState::Failed;
                    s.error = Some(e.to_string());
                }
            }
        });
        Ok(started)
    }

    /// Opens `new_public`, saves the setting, then points the Public space there; with
    /// `moved_from`, thread folders inside the old Public folder are rewritten to the same
    /// place. Once switched, a failed rewrite is only logged: the files are already moved.
    fn switch_files_root(
        &self,
        root_dir: &Path,
        new_public: &Path,
        moved_from: Option<(&Path, &root::Renamed)>,
    ) -> Result<(), CoreError> {
        let opened = PublicFiles::open_existing(new_public)?;
        {
            let mut s = self.settings.write().unwrap_or_else(|e| e.into_inner());
            let mut next = s.clone();
            next.files_root = Some(root_dir.to_path_buf());
            next.save(&self.config.settings_path())?;
            *s = next;
        }
        self.files.set_public(opened, moved_from.map(|(_, r)| r))?;
        if let Some((old, renamed)) = moved_from
            && let Err(e) = self.follow_moved_threads(old, new_public, renamed)
        {
            eprintln!("octo: Public files moved, but thread folders were not all updated: {e}");
        }
        Ok(())
    }

    /// Goes back to the chosen files folder once it is there again (a drive plugged in after
    /// the start).
    pub fn find_files_root(&self) {
        if !self.files.public_stands_in() {
            return;
        }
        let root = self.settings.read().unwrap_or_else(|e| e.into_inner());
        let root = root.files_root.clone().filter(|r| r.is_dir());
        let back = root.and_then(|r| PublicFiles::open_existing(&root::prepare(&r).ok()?).ok());
        if let Some(back) = back {
            self.files.public_is_back(back);
        }
    }

    /// Threads working inside `old` now work in the same place inside `new`.
    fn follow_moved_threads(
        &self,
        old: &Path,
        new: &Path,
        renamed: &root::Renamed,
    ) -> Result<(), CoreError> {
        let old_real = old.canonicalize().ok();
        for t in self.storage.list_threads()? {
            let Some(cwd) = t.cwd.as_deref() else {
                continue;
            };
            let cwd = Path::new(cwd);
            let rel = cwd
                .strip_prefix(old)
                .ok()
                .or_else(|| old_real.as_deref().and_then(|o| cwd.strip_prefix(o).ok()));
            if let Some(rel) = rel {
                let rel = renamed.place(rel);
                let next = if rel.as_os_str().is_empty() {
                    new.to_path_buf()
                } else {
                    new.join(rel)
                };
                // Claude Code finds a session by its working folder; agy by id alone
                if t.provider == ProviderKind::Claude
                    && let Some(session) = t.external_session_id.as_deref()
                    && let Err(e) = import::claude::copy_session(
                        &self.config.claude_projects_dir,
                        session,
                        &next,
                    )
                {
                    eprintln!("octo: thread {} cannot resume after the move: {e}", t.id);
                }
                self.storage.set_cwd(&t.id, &next.to_string_lossy())?;
            }
        }
        Ok(())
    }

    pub fn update_settings(&self, patch: SettingsPatch) -> Result<SettingsView, CoreError> {
        let mut s = self.settings.write().unwrap_or_else(|e| e.into_inner());
        let mut next = s.clone();
        next.apply(patch)?;
        next.save(&self.config.settings_path())?;
        *s = next;
        self.net.send_replace(s.net());
        Ok(s.view_with(&self.node_id, &self.files.public_dir()))
    }

    /// Pinned windows of devices in `known` (this device and the network's members); the pins
    /// of any other device are dropped for good.
    pub fn pins(
        &self,
        known: &[String],
    ) -> Result<(Vec<crate::windows::Window>, String), CoreError> {
        let mut s = self.settings.write().unwrap_or_else(|e| e.into_inner());
        let kept = crate::windows::prune(&s.pins, known);
        if kept.len() != s.pins.len() {
            let mut next = s.clone();
            next.pins = kept.clone();
            next.save(&self.config.settings_path())?;
            *s = next;
        }
        let tag = crate::windows::tag(&kept);
        Ok((kept, tag))
    }

    /// Replaces the pinned windows; pins of devices not in `known` are left out. With
    /// `expected` (the tag of the list the caller changed), a list changed since is not
    /// overwritten: `Conflict`.
    pub fn set_pins(
        &self,
        pins: Vec<crate::windows::Window>,
        known: &[String],
        expected: Option<&str>,
    ) -> Result<(Vec<crate::windows::Window>, String), CoreError> {
        let pins = crate::windows::normalize(pins).map_err(CoreError::Invalid)?;
        let mut s = self.settings.write().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = expected {
            let now = crate::windows::prune(&s.pins, known);
            if crate::windows::tag(&now) != t {
                return Err(CoreError::Conflict("pins changed elsewhere; reload them"));
            }
        }
        let mut next = s.clone();
        next.pins = crate::windows::prune(&pins, known);
        next.save(&self.config.settings_path())?;
        *s = next;
        let tag = crate::windows::tag(&s.pins);
        Ok((s.pins.clone(), tag))
    }

    pub async fn providers(&self) -> Vec<ProviderStatus> {
        let settings = self.settings_snapshot();
        let http = self.http_for(&settings.ollama_url);
        let mut all = futures_util::future::join_all(
            ProviderKind::BUILT_IN
                .map(|k| detect(k, &self.config, &settings, http, &self.registry)),
        )
        .await;
        all.extend(settings.apis.iter().map(|a| ProviderStatus {
            kind: ProviderKind::Api,
            installed: true,
            version: None,
            is_local: is_local_url(&a.url),
            connection: Some(a.as_ref()),
        }));
        all
    }

    /// Models a provider offers. A CLI's list is kept for a while: asking agy takes seconds.
    pub async fn models(&self, kind: ProviderKind) -> Result<Vec<ModelInfo>, CoreError> {
        const KEEP: Duration = Duration::from_secs(600);
        if !kind.is_http() {
            let cached = self
                .cli_models
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&kind)
                .filter(|(at, _)| at.elapsed() < KEEP)
                .map(|(_, m)| m.clone());
            if let Some(m) = cached {
                return Ok(m);
            }
            let m = cli_models(kind, &self.config, &self.registry).await;
            if !m.is_empty() {
                self.cli_models
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(kind, (std::time::Instant::now(), m.clone()));
            }
            return Ok(m);
        }
        let s = self.settings_snapshot();
        if kind == ProviderKind::Api {
            return Err(CoreError::Invalid("which API?"));
        }
        let at = s.endpoint(kind, None, &self.config.openrouter_base)?;
        let http = self.http_for(&at.url);
        if kind == ProviderKind::Ollama {
            return ollama::models(http, &at.url).await;
        }
        openrouter::models(http, &at).await
    }

    pub fn list_threads(&self) -> Result<Vec<Thread>, CoreError> {
        Ok(self.storage.list_threads()?)
    }

    /// Whether the model of a chat may do actions here.
    pub fn has_tools(&self, id: &str) -> Result<bool, CoreError> {
        let t = self.storage.get_thread(id)?;
        Ok(t.is_some_and(|t| !t.tools.is_empty()))
    }

    /// Space and provider of a thread, `None` if it does not exist.
    pub fn thread_meta(&self, id: &str) -> Result<Option<(Space, ProviderKind)>, CoreError> {
        Ok(self.storage.get_thread(id)?.map(|t| (t.space, t.provider)))
    }

    /// CLI threads run in `cwd`, by default the public space dir. HTTP providers have none.
    pub fn create_thread_in(
        &self,
        provider: ProviderKind,
        space: Space,
        approval: Approval,
        model: Option<&str>,
        cwd: Option<&str>,
    ) -> Result<Thread, CoreError> {
        if provider == ProviderKind::Api {
            return Err(CoreError::Invalid("which API?"));
        }
        check_thread(space, provider, &self.settings_snapshot().ollama_url)?;
        let model = model.map(str::trim).filter(|m| !m.is_empty());
        check_model(provider, model, None)?;
        let cwd = (!provider.is_http()).then(|| {
            cwd.map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| self.files.public_dir().to_string_lossy().into_owned())
        });
        if let Some(c) = &cwd {
            self.check_cwd(Path::new(c))?;
        }
        Ok(self
            .storage
            .create_thread_in(provider, space, approval, model, cwd.as_deref())?)
    }

    /// CLI agents are not sandboxed, so their working directory must not expose Octo's own
    /// data (private blobs, keys, database). Only the public space dir is allowed inside
    /// the data directory. A directory that does not exist yet is checked again at run time.
    fn check_cwd(&self, cwd: &Path) -> Result<(), CoreError> {
        let Ok(cwd) = cwd.canonicalize() else {
            return Ok(());
        };
        let data = self.config.data_dir.canonicalize()?;
        let public = self.files.public_dir().canonicalize()?;
        // the default Public folder holds only Public files, also after the files root moved
        let default_public = self.config.data_dir.join("public").canonicalize().ok();
        let in_public = cwd.starts_with(&public)
            || default_public
                .as_deref()
                .is_some_and(|d| cwd.starts_with(d));
        if cwd.starts_with(&data) && !in_public {
            return Err(PolicyError::CwdInDataDir.into());
        }
        Ok(())
    }

    /// Applies from the next run on; a running process keeps its flags.
    pub fn set_approval(&self, id: &str, approval: Approval) -> Result<Thread, CoreError> {
        if !self.storage.set_approval(id, approval)? {
            return Err(CoreError::NotFound);
        }
        self.storage.get_thread(id)?.ok_or(CoreError::NotFound)
    }

    /// Changes the modes of actions the chat may use, the named ones only; applies to the next
    /// call.
    pub fn set_tools(&self, id: &str, tools: &Tools) -> Result<Thread, CoreError> {
        tools.check()?;
        let thread = self.storage.get_thread(id)?.ok_or(CoreError::NotFound)?;
        if thread.provider != ProviderKind::Api && !tools.is_empty() {
            return Err(CoreError::Invalid("this assistant cannot use tools yet"));
        }
        self.storage.merge_tools(id, tools)?;
        self.storage.get_thread(id)?.ok_or(CoreError::NotFound)
    }

    /// What the model did in this chat, oldest first.
    pub fn calls(&self, id: &str) -> Result<Vec<Call>, CoreError> {
        self.storage.get_thread(id)?.ok_or(CoreError::NotFound)?;
        Ok(self.storage.list_calls(id)?)
    }

    /// Model for the next turns; the conversation goes on in the same session.
    pub fn set_model(
        &self,
        id: &str,
        model: Option<&str>,
        effort: Option<Effort>,
    ) -> Result<Thread, CoreError> {
        let thread = self.storage.get_thread(id)?.ok_or(CoreError::NotFound)?;
        let model = model.map(str::trim).filter(|m| !m.is_empty());
        check_model(thread.provider, model, effort)?;
        if !self.storage.set_model(id, model, effort)? {
            return Err(CoreError::NotFound);
        }
        self.storage.get_thread(id)?.ok_or(CoreError::NotFound)
    }

    pub fn delete_thread(&self, id: &str) -> Result<(), CoreError> {
        self.cancel(id);
        if self.storage.delete_thread(id)? {
            Ok(())
        } else {
            Err(CoreError::NotFound)
        }
    }

    pub fn list_messages(&self, id: &str) -> Result<Vec<Message>, CoreError> {
        let thread = self.storage.get_thread(id)?.ok_or(CoreError::NotFound)?;
        self.refresh_from_source(&thread)?;
        Ok(self.storage.list_messages(id)?)
    }

    /// Imported threads: replace the cache when the session changed. An Antigravity
    /// source that can only be read through the lossy prompts fallback never replaces
    /// the cache. Octo-created threads keep their own messages. A vanished or unreadable
    /// source keeps the cache; a thread with a run in progress is left alone.
    fn refresh_from_source(&self, t: &Thread) -> Result<(), CoreError> {
        let Some(ext) = t.external_session_id.as_deref() else {
            return Ok(());
        };
        if t.origin != Origin::Imported || self.is_running(&t.id) {
            return Ok(());
        }
        let data = match t.provider {
            ProviderKind::Claude => import::claude::read(&self.config.claude_projects_dir, ext),
            ProviderKind::Antigravity => import::antigravity::read(&self.config.agy_dir, ext),
            _ => None,
        };
        let Some(data) = data.filter(|d| !d.lossy) else {
            return Ok(());
        };
        if self.storage.sync_stamp(&t.id)?.as_deref() == Some(data.session.stamp.as_str()) {
            return Ok(());
        }
        self.storage.replace_messages(
            &t.id,
            &data.messages,
            &data.session.stamp,
            data.session.updated_at,
        )?;
        Ok(())
    }

    fn require_cli(kind: ProviderKind) -> Result<(), CoreError> {
        if kind.is_http() {
            return Err(CoreError::Invalid("provider has no CLI sessions"));
        }
        Ok(())
    }

    /// Sessions in the CLI's own storage, newest first, filtered by `q` (title or cwd).
    /// Blocking file and SQLite I/O.
    pub fn import_sessions(
        &self,
        kind: ProviderKind,
        q: &str,
    ) -> Result<Vec<SessionSummary>, CoreError> {
        Self::require_cli(kind)?;
        let sessions = match kind {
            ProviderKind::Claude => import::claude::list(&self.config.claude_projects_dir),
            _ => import::antigravity::list(&self.config.agy_dir),
        };
        let linked: HashMap<String, String> = self
            .storage
            .list_threads()?
            .into_iter()
            .filter(|t| t.provider == kind)
            .filter_map(|t| t.external_session_id.map(|e| (e, t.id)))
            .collect();
        let q = q.trim().to_lowercase();
        Ok(sessions
            .into_iter()
            .filter(|s| {
                q.is_empty()
                    || s.title.to_lowercase().contains(&q)
                    || s.cwd
                        .as_deref()
                        .is_some_and(|c| c.to_lowercase().contains(&q))
            })
            .map(|s| SessionSummary {
                imported_thread_id: linked.get(&s.external_id).cloned(),
                external_id: s.external_id,
                title: s.title,
                cwd: s.cwd,
                updated_at: s.updated_at,
                messages: s.messages,
            })
            .collect())
    }

    /// Imports a CLI session as a public thread; returns the existing thread if the
    /// session is already linked. Blocking file and SQLite I/O.
    pub fn import_session(
        &self,
        kind: ProviderKind,
        external_id: &str,
    ) -> Result<Thread, CoreError> {
        Self::require_cli(kind)?;
        let _guard = self.import_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = self.storage.find_by_external(kind, external_id)? {
            return Ok(t);
        }
        let data: SessionData = match kind {
            ProviderKind::Claude => {
                import::claude::read(&self.config.claude_projects_dir, external_id)
            }
            _ => import::antigravity::read(&self.config.agy_dir, external_id),
        }
        .ok_or(CoreError::NotFound)?;
        let s = &data.session;
        Ok(self.storage.import_thread(&NewImport {
            provider: kind,
            external_id,
            title: &s.title,
            cwd: s.cwd.as_deref(),
            updated_at: s.updated_at,
            stamp: &s.stamp,
            messages: &data.messages,
        })?)
    }

    /// Secret of the thread's approval endpoint; `None` unless the current run was started
    /// with it (Claude, `confirm`, API address known). For tests and diagnostics.
    pub fn run_token(&self, thread: &str) -> Option<String> {
        self.run_tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(_, r)| r.thread == thread)
            .map(|(t, _)| t.clone())
    }

    /// Open approval requests of a thread.
    pub fn pending_approvals(&self, thread: &str) -> Vec<PendingApproval> {
        self.approvals.pending(thread)
    }

    /// Decides an open request; `NotFound` if it is unknown (or belongs to another thread).
    pub fn resolve_approval(&self, thread: &str, id: &str, allow: bool) -> Result<(), CoreError> {
        if self.approvals.resolve(thread, id, allow) {
            Ok(())
        } else {
            Err(CoreError::NotFound)
        }
    }

    /// The `approve` MCP tool: blocks until the user decides (timeout = deny; Stop or run
    /// end = not allowed, without a "Denied" line).
    /// `NotFound` for an unknown or finished run token.
    pub async fn mcp_approve(
        &self,
        token: &str,
        tool: &str,
        input: &serde_json::Value,
    ) -> Result<bool, CoreError> {
        let (thread, events) = self.lookup_token(token).ok_or(CoreError::NotFound)?;
        let (p, rx) = self.approvals.request(&thread, tool, input);
        let summary = p.summary.clone();
        // ended without a decision (Stop, run end): not allowed, but not a deny either
        let Some(allow) = self.approvals.ask(&thread, (p, rx), &events).await else {
            return Ok(false);
        };
        let word = if allow { "Allowed" } else { "Denied" };
        let text = format!("\n\n> {word}: {summary}\n\n");
        self.registry.note(&thread, &text);
        let _ = events.send(AgentEvent::TextDelta { text }).await;
        Ok(allow)
    }

    /// Whether `token` belongs to a run in progress.
    pub fn run_token_valid(&self, token: &str) -> bool {
        self.lookup_token(token).is_some()
    }

    fn lookup_token(&self, token: &str) -> Option<(String, mpsc::Sender<AgentEvent>)> {
        let g = self.run_tokens.lock().unwrap_or_else(|e| e.into_inner());
        // compare against every token: no early exit on the first differing byte
        g.iter().fold(None, |found, (t, r)| {
            if ct_eq(t.as_bytes(), token.as_bytes()) {
                Some((r.thread.clone(), r.events.clone()))
            } else {
                found
            }
        })
    }

    /// Mints the run token when this run will use the approval endpoint. Returns the
    /// endpoint URL and the receiver of injected events.
    fn mint_approval(
        &self,
        thread: &Thread,
    ) -> Option<(String, String, mpsc::Receiver<AgentEvent>)> {
        let addr = self.config.local_api?;
        if thread.provider != ProviderKind::Claude || thread.approval != Approval::Confirm {
            return None;
        }
        let mut raw = [0u8; 32];
        rand::fill(&mut raw[..]);
        let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let (tx, rx) = mpsc::channel(16);
        self.run_tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                token.clone(),
                RunApproval {
                    thread: thread.id.clone(),
                    events: tx,
                },
            );
        // the holder's own address: this Octo's may change while the agent works
        let host = match self.config.holder {
            Some(_) => crate::held::CALLBACK_HOST.to_string(),
            None => addr.to_string(),
        };
        Some((format!("http://{host}/mcp/{token}"), token, rx))
    }

    /// `/context` of an idle Claude thread (empty before its first turn). Runs the CLI on the
    /// thread's session without persisting anything; `Busy` while a turn runs. Concurrent
    /// asks share one run, and the answer is reused until the thread changes.
    pub async fn context_breakdown(
        &self,
        id: &str,
    ) -> Result<crate::providers::claude::ContextBreakdown, CoreError> {
        let thread = self.storage.get_thread(id)?.ok_or(CoreError::NotFound)?;
        if thread.provider != ProviderKind::Claude {
            return Err(CoreError::Invalid(
                "context breakdown is only for Claude threads",
            ));
        }
        self.public_still(&thread)?;
        let Some(session) = thread.external_session_id.as_deref() else {
            return Ok(Default::default());
        };
        if self.is_running(id) {
            return Err(CoreError::Busy);
        }
        let cwd: PathBuf = thread
            .cwd
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| self.files.public_dir());
        if !cwd.is_dir() {
            return Err(CoreError::Invalid("working directory does not exist"));
        }
        self.check_cwd(&cwd)?;
        let slot = self
            .breakdowns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(id.to_string())
            .or_default()
            .clone();
        let mut cached = slot.lock().await;
        let stamp = (thread.updated_at, session.to_string(), thread.model.clone());
        if let Some(c) = cached.as_ref().filter(|c| c.stamp == stamp) {
            return Ok(c.data.clone());
        }
        let data = crate::providers::claude_context(
            &self.config,
            &self.registry,
            &format!("context:{id}"),
            session,
            thread.model.as_deref(),
            &cwd,
            Duration::from_secs(30),
        )
        .await?;
        // an empty answer (CLI failed or timed out) is asked again next time
        *cached = (!data.categories.is_empty()).then(|| CachedBreakdown {
            stamp,
            data: data.clone(),
        });
        Ok(data)
    }

    /// A Public thread works in the Public folder: no new run while that folder moves.
    fn public_still(&self, thread: &Thread) -> Result<(), CoreError> {
        if thread.space == Space::Public && self.files.public_moving() {
            return Err(crate::files::FilesError::Moving.into());
        }
        Ok(())
    }

    /// What the thread's running agent has replied so far; `None` when none runs.
    pub fn reply_so_far(&self, id: &str) -> Option<String> {
        self.run_ctl(id).map(|c| c.reply()).or_else(|| {
            let left = self.left.lock().unwrap_or_else(|e| e.into_inner());
            left.get(id).map(|l| l.reply.clone())
        })
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(id)
            || self
                .left
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(id)
    }

    /// Asks the thread's run to end and does not wait for it.
    pub fn cancel(&self, id: &str) {
        if let Some(ctl) = self.run_ctl(id) {
            ctl.cancel();
        }
        if let Some(l) = self
            .left
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(id)
        {
            l.stopped = true;
        }
        self.approvals.cancel_thread(id);
        self.registry.cancel(id);
    }

    /// Cancels the thread's run and returns once it is over and its partial reply is
    /// stored, so a client that reads the thread next sees it. Gives up after `STOP_WAIT`.
    pub async fn stop(&self, id: &str) {
        let ctl = self.run_ctl(id);
        self.cancel(id);
        if let Some(ctl) = ctl
            && tokio::time::timeout(STOP_WAIT, ctl.ended()).await.is_err()
        {
            eprintln!("octo: a cancelled run did not end in time");
        }
    }

    fn run_ctl(&self, id: &str) -> Option<Arc<RunCtl>> {
        self.runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    /// Cancels every running thread; their processes are killed and reaped.
    pub fn shutdown(&self) {
        let ids: Vec<String> = self
            .runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
        for id in ids {
            self.cancel(&id);
        }
    }

    /// Reads the attachments (policy first). Text and PDF text are inlined into the prompt;
    /// images are returned separately (HTTP providers) or referenced by path (CLIs).
    async fn prompt_with_attachments(
        &self,
        thread: &Thread,
        at: &Endpoint,
        content: &str,
        attachments: &[AttachmentRef],
    ) -> Result<(String, Vec<ImageData>), CoreError> {
        for a in attachments {
            check_attachment(thread.space, a.space)?;
        }
        if attachments.len() > MAX_ATTACHMENTS {
            return Err(CoreError::TooLarge(format!(
                "more than {MAX_ATTACHMENTS} attachments"
            )));
        }
        let store = self.files.clone();
        let refs = attachments.to_vec();
        let (chat, provider) = (thread.space, thread.provider);
        let url = at.url.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let mut out = vec![];
            let mut total = 0usize;
            for a in &refs {
                // sizes first (metadata / index): nothing big is ever read or decrypted
                let label = &a.path;
                let size = store.size(a.space, label)? as usize;
                if size > MAX_READ_BYTES {
                    return Err(CoreError::UnsupportedMedia(format!(
                        "{label}: larger than 20 MB"
                    )));
                }
                total += size;
                if total > MAX_TOTAL_BYTES {
                    return Err(CoreError::TooLarge("attachments larger than 40 MB".into()));
                }
            }
            for a in &refs {
                let reader = ModelReader {
                    space: chat,
                    provider,
                    url: &url,
                };
                let data = store.read_for_model(&reader, a.space, &a.path)?;
                out.push((a.path.clone(), a.space, load(&a.path, &data)?));
            }
            Ok::<_, CoreError>(out)
        })
        .await
        .map_err(|_| CoreError::Internal("file task failed"))??;
        let mut files = vec![];
        let mut images = vec![];
        let mut image_paths = vec![];
        for (path, space, l) in loaded {
            match l {
                Loaded::Text(t) => files.push((path, t)),
                Loaded::Image { mime, data } => {
                    if space == Space::Public {
                        // it may have another name on this disk
                        let abs = self.files.public_path(&path)?;
                        image_paths.push(abs.to_string_lossy().into_owned());
                    }
                    images.push(ImageData { mime, data });
                }
            }
        }
        if !images.is_empty() && thread.provider == ProviderKind::Ollama {
            self.require_vision(&at.url, thread).await?;
        }
        let mut prompt = build_prompt(content, &files);
        if thread.provider.is_http() {
            return Ok((prompt, images));
        }
        prompt = with_image_paths(&prompt, &image_paths);
        Ok((prompt, vec![]))
    }

    /// 415 unless the Ollama model has the `vision` capability (checked once per model).
    async fn require_vision(&self, url: &str, thread: &Thread) -> Result<(), CoreError> {
        let model = thread
            .model
            .clone()
            .ok_or(CoreError::Invalid("model is required"))?;
        let key = (url.to_string(), model.clone());
        let cached = self
            .vision
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .copied();
        let ok = match cached {
            Some(v) => v,
            None => {
                let v = ollama::has_vision(self.http_for(url), url, &model).await?;
                // only positive answers are cached: a model may be pulled or updated later
                if v {
                    self.vision
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, true);
                }
                v
            }
        };
        if ok {
            Ok(())
        } else {
            Err(CoreError::UnsupportedMedia(format!(
                "model {model} cannot read images"
            )))
        }
    }

    fn history(
        &self,
        thread: &Thread,
        prompt: String,
        budget: usize,
    ) -> Result<Vec<ChatMessage>, CoreError> {
        let mut h: Vec<ChatMessage> = self
            .storage
            .list_messages(&thread.id)?
            .into_iter()
            .filter_map(|m| {
                let role = match m.role {
                    Role::User => "user",
                    Role::Assistant => "assistant",
                    Role::Error => return None,
                };
                Some(ChatMessage {
                    role,
                    content: m.content,
                })
            })
            .collect();
        h.push(ChatMessage {
            role: "user",
            content: prompt,
        });
        if thread.provider == ProviderKind::Api {
            let h = history::budget(history::merge_roles(h), budget);
            return Ok(history::from_user(h));
        }
        Ok(history::budget(h, budget))
    }

    /// Starts a run; fails fast (policy, busy, spawn) before any event is produced. The future
    /// must be driven to its end: dropped half way it leaves the thread busy.
    pub async fn send_message(
        &self,
        id: &str,
        content: &str,
        attachments: &[AttachmentRef],
    ) -> Result<mpsc::Receiver<AgentEvent>, CoreError> {
        let content = content.trim();
        if content.is_empty() {
            return Err(CoreError::Invalid("empty message"));
        }
        let thread = self.storage.get_thread(id)?.ok_or(CoreError::NotFound)?;
        let settings = self.settings_snapshot();
        let at = settings.endpoint(
            thread.provider,
            thread.connection.as_deref(),
            &self.config.openrouter_base,
        )?;
        check_thread(thread.space, thread.provider, &at.url)?;
        let model = thread.model.clone();
        if thread.provider.is_http() && model.is_none() {
            return Err(CoreError::Invalid("model is required"));
        }
        if thread.provider == ProviderKind::OpenRouter && at.key.is_none() {
            return Err(CoreError::Invalid("OpenRouter API key is not configured"));
        }
        let (prompt, images) = self
            .prompt_with_attachments(&thread, &at, content, attachments)
            .await?;

        self.public_still(&thread)?;
        let ctl = Arc::new(RunCtl::default());
        {
            let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
            if runs.contains_key(id) {
                return Err(CoreError::Busy);
            }
            // looked at under this lock: `hand_over` counts the runs after it is set
            if self.leaving.load(Ordering::SeqCst) {
                return Err(CoreError::Invalid("Octo is about to restart"));
            }
            runs.insert(id.to_string(), ctl.clone());
        }
        // a move frozen the folder just now: it counted runs before this one was added
        if let Err(e) = self.public_still(&thread) {
            self.runs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
            ctl.end();
            return Err(e);
        }
        let approval = self.mint_approval(&thread);
        let started = self.begin(
            &thread,
            &settings,
            &prompt,
            images,
            at,
            model,
            &ctl,
            content,
            attachments,
            approval.as_ref().map(|a| (a.0.as_str(), a.1.as_str())),
        );
        let events = match started.await {
            Ok(rx) => rx,
            Err(e) => {
                self.forget_run(id, approval.as_ref().map(|a| a.1.as_str()));
                ctl.end();
                return Err(e);
            }
        };
        let (token, injected) = match approval {
            Some((_, token, injected)) => (Some(token), Some(injected)),
            None => (None, None),
        };
        let (events, dir) = events;
        Ok(self.watch(&thread, ctl, events, injected, RunEnd { token, dir }))
    }

    /// Stores what a started run brings and passes it on to the returned stream.
    fn watch(
        &self,
        thread: &Thread,
        ctl: Arc<RunCtl>,
        events: mpsc::Receiver<AgentEvent>,
        injected: Option<mpsc::Receiver<AgentEvent>>,
        end: RunEnd,
    ) -> mpsc::Receiver<AgentEvent> {
        let events = match injected {
            Some(injected) => merge(events, injected),
            None => events,
        };
        if end.dir.is_some() {
            ctl.set_held();
        }
        let (out, rx) = mpsc::channel(64);
        let storage = self.storage.clone();
        let runs = self.runs.clone();
        let tokens = self.run_tokens.clone();
        let broker = self.approvals.clone_handle();
        let id = thread.id.clone();
        let has_session = thread.external_session_id.is_some();
        tokio::spawn(async move {
            let run_id = end.dir.as_ref().and_then(RunDir::id);
            let store = Store {
                storage: &storage,
                thread_id: &id,
                run_id: run_id.as_deref(),
            };
            let stored = drive(&store, &ctl, has_session, events, &out).await;
            if let Some(dir) = end.dir.filter(|_| stored) {
                dir.remove();
            }
            // release the thread before the client sees the stream end
            // no new requests can arrive once the token is gone; then deny the open ones
            if let Some(t) = end.token {
                tokens.lock().unwrap_or_else(|e| e.into_inner()).remove(&t);
            }
            broker.cancel_thread(&id);
            runs.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            ctl.end();
            drop(out);
        });
        rx
    }

    fn forget_run(&self, id: &str, token: Option<&str>) {
        if let Some(t) = token {
            self.run_tokens
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(t);
        }
        self.runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    /// Validates, stores the user message, then spawns. Nothing stays stored when the
    /// spawn fails; a cancel that landed before the spawn is honoured right after it.
    #[allow(clippy::too_many_arguments)]
    async fn begin(
        &self,
        thread: &Thread,
        settings: &Settings,
        prompt: &str,
        images: Vec<ImageData>,
        at: Endpoint,
        model: Option<String>,
        ctl: &Arc<RunCtl>,
        content: &str,
        attachments: &[AttachmentRef],
        approval: Option<(&str, &str)>,
    ) -> Result<Launched, CoreError> {
        let plan = self.prepare(thread, settings, prompt, images, approval.map(|a| a.0))?;
        let msg = self
            .storage
            .add_message_with(&thread.id, Role::User, content, attachments)?;
        let launched = self
            .storage
            .set_title_if_empty(&thread.id, content)
            .map_err(CoreError::from);
        let launched = match launched {
            Ok(()) => {
                self.launch(thread, plan, at, model, ctl, approval.map(|a| a.1))
                    .await
            }
            Err(e) => Err(e),
        };
        match launched {
            Ok(rx) => {
                if ctl.is_cancelled() {
                    // cancel arrived after the run was registered but before the spawn
                    self.registry.cancel(&thread.id);
                }
                Ok(rx)
            }
            Err(e) => {
                let _ = self.storage.delete_message(&msg.id);
                Err(e)
            }
        }
    }

    /// Everything that can fail before a process or request exists.
    fn prepare(
        &self,
        thread: &Thread,
        settings: &Settings,
        prompt: &str,
        images: Vec<ImageData>,
        mcp_url: Option<&str>,
    ) -> Result<Plan, CoreError> {
        let kind = thread.provider;
        if kind.is_http() {
            let h = self.history(thread, prompt.to_string(), settings.history_char_budget)?;
            return Ok(Plan::Http { history: h, images });
        }
        let cwd: PathBuf = thread
            .cwd
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| self.files.public_dir());
        if !cwd.is_dir() {
            return Err(CoreError::Invalid("working directory does not exist"));
        }
        self.check_cwd(&cwd)?;
        let public_dir = self.files.public_dir();
        let acp = kind == ProviderKind::Antigravity && thread.approval == Approval::Confirm;
        let agy_acp = if acp {
            Some(self.agy_acp_settings()?)
        } else {
            None
        };
        let extra = CliExtra {
            model: thread.model.as_deref(),
            effort: thread.effort,
            add_dir: (thread.space == Space::Public).then_some(public_dir.as_path()),
            mcp_url,
            agy_acp: agy_acp.as_ref(),
        };
        let inv = build_invocation(
            kind,
            &self.config,
            prompt,
            thread.external_session_id.as_deref(),
            thread.approval,
            extra,
            &cwd,
        )
        .ok_or(CoreError::Internal("not a CLI provider"))?;
        if acp {
            return Ok(Plan::Acp {
                command: inv.command,
                turn: AcpTurn {
                    prompt: prompt.to_string(),
                    session: thread.external_session_id.clone(),
                    cwd,
                    model: antigravity::model_id(thread.model.as_deref(), thread.effort),
                },
            });
        }
        Ok(Plan::Cli(inv))
    }

    /// Writes Octo's own agy settings dir (`toolPermission: strict`, plus the model of the
    /// user's agy settings, which are only read) and returns the dirs that point agy at it.
    /// Fails closed: without it agy would run on the user's own permission settings.
    ///
    /// agy joins `--cli_dir_name` lexically under its app data dir, so every path here is
    /// canonical (no symlink a `..` could climb out of), agy is given that canonical app data
    /// dir explicitly, and the turn is refused unless the lexical join and the physical path
    /// both land on Octo's dir.
    fn agy_acp_settings(&self) -> Result<AgyAcpDirs, CoreError> {
        const NO_DIR: CoreError =
            CoreError::Invalid("cannot use a separate Antigravity settings dir for confirm mode");
        // agy's own app data dir: the anchor; it exists once agy was set up (logged in)
        let base = canonical(&self.config.agy_dir).map_err(|_| NO_DIR)?;
        if !base.is_dir() {
            return Err(NO_DIR);
        }
        let gemini_dir = base.parent().ok_or(NO_DIR)?.to_path_buf();
        let app_data_dir = base.file_name().and_then(|n| n.to_str()).ok_or(NO_DIR)?;
        let dir = self.config.data_dir.join(AGY_ACP_DIR);
        std::fs::create_dir_all(&dir)?;
        let dir = canonical(&dir).map_err(|_| NO_DIR)?;
        let rel = acp::cli_dir_name(&base, &dir).ok_or(NO_DIR)?;
        let agy_base = gemini_dir.join(app_data_dir);
        let lexical = acp::join_like_agy(&agy_base, &rel);
        let physical = canonical(&agy_base.join(&rel)).ok();
        if lexical.as_ref() != Some(&dir) || physical.as_ref() != Some(&dir) {
            return Err(NO_DIR);
        }
        let mut settings = serde_json::json!({"toolPermission": "strict"});
        let user = std::fs::read_to_string(self.config.agy_dir.join("settings.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
        if let Some(m) = user.as_ref().and_then(|u| u["model"].as_str()) {
            settings["model"] = m.into();
        }
        std::fs::create_dir_all(&dir)?;
        // a unique temp name: runs of other threads may write at the same time
        let tmp = dir.join(format!(".settings-{}.tmp", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, settings.to_string())?;
        std::fs::rename(&tmp, dir.join("settings.json"))?;
        Ok(AgyAcpDirs {
            gemini_dir,
            app_data_dir: app_data_dir.to_string(),
            cli_dir_name: rel,
        })
    }

    /// The actions of a run; `None` when the chat has no tools.
    async fn open_actions(&self, thread: &Thread, url: &str) -> Result<Option<Actions>, CoreError> {
        if thread.provider != ProviderKind::Api || thread.tools.is_empty() {
            return Ok(None);
        }
        let (files, storage) = (self.files.clone(), self.storage.clone());
        let broker = self.approvals.clone_handle();
        let (thread, url) = (thread.clone(), url.to_string());
        tokio::task::spawn_blocking(move || Actions::open(files, storage, broker, thread, url))
            .await
            .map_err(|_| CoreError::Internal("cannot open the modules"))?
            .map(Some)
            .map_err(|e| match e {
                ModuleError::Files(e) => e.into(),
                e => CoreError::Upstream(e.to_string()),
            })
    }

    /// Spawns the provider and returns its event source.
    async fn launch(
        &self,
        thread: &Thread,
        plan: Plan,
        at: Endpoint,
        model: Option<String>,
        ctl: &Arc<RunCtl>,
        token: Option<&str>,
    ) -> Result<Launched, CoreError> {
        let kind = thread.provider;
        let (history, images) = match plan {
            Plan::Acp { command, turn } => {
                return self
                    .launch_cli(thread, command, None, Some(turn), token)
                    .await;
            }
            Plan::Cli(inv) => {
                return self
                    .launch_cli(thread, inv.command, Some(inv.stdin), None, token)
                    .await;
            }
            Plan::Http { history, images } => (history, images),
        };
        let actions = self.open_actions(thread, &at.url).await?;
        let budget = self.settings_snapshot().history_char_budget;
        let (tx, rx) = mpsc::channel(64);
        let http = self.http_for(&at.url).clone();
        let ctl = ctl.clone();
        let model = model.unwrap_or_default();
        // asked only when the turn reports usage, then cached
        let lookup = context_limit(
            self.context_limits.clone(),
            http.clone(),
            kind,
            at.clone(),
            model.clone(),
        );
        tokio::spawn(async move {
            let (inner_tx, inner_rx) = mpsc::channel(64);
            let run = async move {
                if kind == ProviderKind::Ollama {
                    ollama::stream_chat(&http, &at.url, &model, &history, &images, &inner_tx).await
                } else if let Some(a) = &actions {
                    let body = openrouter::body(&model, &history, &images);
                    tool_loop::run(&http, &at, body, a, budget, &inner_tx).await
                } else {
                    openrouter::stream_chat(&http, &at, &model, &history, &images, &inner_tx).await
                }
            };
            let forward = with_limit(inner_rx, lookup, &tx);
            tokio::select! {
                _ = futures_util::future::join(run, forward) => {}
                () = ctl.cancelled() => {}
            }
        });
        Ok((rx, None))
    }
}

/// The context window of an HTTP provider's model. An API's is cached once known; Ollama's is
/// the window the model is loaded with, which can change between loads.
async fn context_limit(
    cache: ContextLimits,
    http: reqwest::Client,
    kind: ProviderKind,
    at: Endpoint,
    model: String,
) -> Option<u64> {
    if kind == ProviderKind::Ollama {
        return ollama::context_length(&http, &at.url, &model).await;
    }
    let cache_key = (kind, at.url.clone(), model);
    if let Some(n) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&cache_key)
    {
        return *n;
    }
    let (_, _, model) = &cache_key;
    let list = openrouter::models(&http, &at);
    let found = if kind == ProviderKind::Api {
        // many report no window or no models at all: the reply waits for that once, and briefly
        tokio::time::timeout(Duration::from_secs(2), list)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    } else {
        list.await.ok()?
    };
    let found = found
        .into_iter()
        .find(|m| &m.id == model)
        .and_then(|m| m.context);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(cache_key, found);
    found
}

/// Forwards events, filling in a usage report's missing limit from `lookup`.
async fn with_limit(
    mut events: mpsc::Receiver<AgentEvent>,
    lookup: impl std::future::Future<Output = Option<u64>>,
    out: &mpsc::Sender<AgentEvent>,
) {
    let mut lookup = Some(lookup);
    let mut known = None;
    while let Some(mut e) = events.recv().await {
        if let AgentEvent::Usage { limit, .. } = &mut e
            && limit.is_none()
        {
            if let Some(f) = lookup.take() {
                known = f.await;
            }
            *limit = known;
        }
        if out.send(e).await.is_err() {
            break;
        }
    }
}

/// Events of the process plus events injected by the approval endpoint, in arrival order.
/// Ends when the process events end.
fn merge(
    mut events: mpsc::Receiver<AgentEvent>,
    mut injected: mpsc::Receiver<AgentEvent>,
) -> mpsc::Receiver<AgentEvent> {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        loop {
            let e = tokio::select! {
                biased;
                Some(e) = injected.recv() => e,
                e = events.recv() => match e {
                    Some(e) => e,
                    None => return,
                },
            };
            if tx.send(e).await.is_err() {
                return;
            }
        }
    });
    rx
}

/// Thaws Public changes when a move job ends, even one that panicked.
struct Thaw(Arc<Files>);

impl Drop for Thaw {
    fn drop(&mut self) {
        self.0.set_public_moving(false);
    }
}

/// What is cleaned up when a run is over.
struct RunEnd {
    /// The run's approval secret.
    token: Option<String>,
    dir: Option<RunDir>,
}

struct RunApproval {
    thread: String,
    events: mpsc::Sender<AgentEvent>,
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Octo's agy settings dir for `confirm` mode, under the data dir.
const AGY_ACP_DIR: &str = "agy-acp";

/// `canonicalize`, without Windows' `\\?\` prefix on drive paths: agy (Go) is given these
/// as plain paths and joins them as such.
fn canonical(p: &Path) -> std::io::Result<PathBuf> {
    let c = p.canonicalize()?;
    #[cfg(windows)]
    if let Some(s) = c.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
        && s.as_bytes().get(1) == Some(&b':')
    {
        return Ok(PathBuf::from(s));
    }
    Ok(c)
}

enum Plan {
    Cli(Invocation),
    /// Antigravity in `confirm` mode: an ACP session.
    Acp {
        command: tokio::process::Command,
        turn: AcpTurn,
    },
    Http {
        history: Vec<ChatMessage>,
        images: Vec<ImageData>,
    },
}

/// A model id goes to a CLI as an argument and to HTTP APIs: it must not look like a flag
/// and has no whitespace or control characters. HTTP providers need one and have no effort.
fn check_model(
    provider: ProviderKind,
    model: Option<&str>,
    effort: Option<Effort>,
) -> Result<(), CoreError> {
    if let Some(m) = model {
        let bad = m.len() > 200
            || m.starts_with('-')
            || m.chars().any(|c| c.is_whitespace() || c.is_control());
        if bad {
            return Err(CoreError::Invalid("invalid model"));
        }
    }
    // agy's effort is part of the model id; its default model has none
    if provider == ProviderKind::Antigravity && model.is_none() && effort.is_some() {
        return Err(CoreError::Invalid("effort needs a model"));
    }
    if provider.is_http() {
        if model.is_none() {
            return Err(CoreError::Invalid("model is required"));
        }
        if effort.is_some() {
            return Err(CoreError::Invalid("this provider has no reasoning effort"));
        }
    }
    Ok(())
}
