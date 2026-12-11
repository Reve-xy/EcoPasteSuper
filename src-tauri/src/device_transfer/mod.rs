mod config;
mod content;
mod wire;

pub(crate) use config::is_pairing_text;
pub(crate) use config::PortableDeviceConfig;
pub use config::{Pairing, PeerInput, PeerView, Preferences, Trigger};

use std::collections::VecDeque;
use std::convert::Infallible;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::Utc;
use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Mutex};
use tokio::task::{JoinHandle, JoinSet};

use crate::clipboard::{
    apply_companion_secret_policy, build_item_with_settings, collect_rich_formats,
    persist_with_formats_and_notify, write_item_to_clipboard, write_raw_text, ClipboardPayload,
    ImageStore, WritebackGuard,
};
use crate::core::{paths, AppError};
use crate::db::formats::ItemFormat;
use crate::db::models::{ClipboardApp, ClipboardItem, ClipboardKind};
use crate::db::{formats, items, DatabaseState};
use crate::i18n::{
    commands::{label, Key},
    current_language,
};
use crate::settings::{Clipboard, Language, SettingsStore};

use config::{Config, Peer, PushMode, RECEIVE_PATH};
use wire::{Ack, Header, Kind, REQUEST_TIMEOUT};

const SOURCE_PREFIX: &str = "device-transfer:";
const UPDATED_EVENT: &str = "device-transfer://updated";
const CREDENTIAL_ACCOUNT: &str = "device-transfer-v1";
const QUEUE_CAPACITY: usize = 48;
const RECENT_RECEIPT_COUNT: usize = 256;
const RECENT_FAILURE_COUNT: usize = 12;

#[derive(Debug, Clone, Copy)]
pub enum Error {
    InvalidSettings,
    InvalidAddress,
    InvalidToken,
    InvalidPairing,
    MissingDevice,
    MissingContent,
    Disabled,
    Unreachable,
    PortUnavailable,
    Rejected,
    Unreadable,
    TooLarge,
    Busy,
    Internal,
}

type Result<T> = std::result::Result<T, Error>;

impl Error {
    fn internal(error: impl std::fmt::Debug) -> Self {
        log::warn!("device transfer operation failed: {error:?}");
        Self::Internal
    }

    fn key(self) -> Key {
        match self {
            Self::InvalidSettings => Key::TransferInvalidSettings,
            Self::InvalidAddress => Key::TransferInvalidAddress,
            Self::InvalidToken => Key::TransferInvalidToken,
            Self::InvalidPairing => Key::TransferInvalidPairing,
            Self::MissingDevice => Key::TransferMissingDevice,
            Self::MissingContent => Key::TransferMissingContent,
            Self::Disabled => Key::TransferDisabled,
            Self::Unreachable => Key::TransferUnreachable,
            Self::PortUnavailable => Key::TransferPortUnavailable,
            Self::Rejected => Key::TransferRejected,
            Self::Unreadable => Key::TransferUnreadable,
            Self::TooLarge => Key::TransferTooLarge,
            Self::Busy => Key::TransferBusy,
            Self::Internal => Key::TransferInternal,
        }
    }

    pub fn localized(self, lang: Language) -> AppError {
        AppError::Clipboard(label(lang, self.key()).to_owned())
    }

    fn status(self) -> StatusCode {
        match self {
            Self::InvalidToken => StatusCode::FORBIDDEN,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Busy => StatusCode::TOO_MANY_REQUESTS,
            Self::Disabled => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::UNPROCESSABLE_ENTITY,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferActivity {
    pub peer: String,
    pub at: String,
    pub success: bool,
    pub tested: bool,
    pub clipboard_failed: bool,
    pub message: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub preferences: Preferences,
    pub peers: Vec<PeerView>,
    pub running: bool,
    pub address: String,
    pub receiver_error: Option<String>,
    pub activity: Option<TransferActivity>,
    pub failures: Vec<FailureView>,
    pub last_file_received_at: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureView {
    id: String,
    peer: String,
    at: String,
    message: String,
    retryable: bool,
}

#[derive(Clone)]
struct FailedSend {
    receipt: Option<Attempt>,
    job: AutoJob,
    view: FailureView,
    peer_token: blake3::Hash,
}

#[derive(Clone)]
struct Attempt {
    request_id: String,
    content_hash: blake3::Hash,
    kind: Kind,
}

#[derive(Clone)]
struct AutoJob {
    id: String,
    trigger: Trigger,
    target: String,
    generation: u64,
}

#[derive(Default)]
struct Receiver {
    task: Option<JoinHandle<()>>,
    error: Option<Error>,
}

pub struct DeviceTransfer {
    config: RwLock<Config>,
    receiver: Mutex<Receiver>,
    client: reqwest::Client,
    sending: Mutex<()>,
    receipts: Mutex<VecDeque<(String, Ack)>>,
    activity: RwLock<Option<TransferActivity>>,
    failures: RwLock<VecDeque<FailedSend>>,
    last_file_received_at: RwLock<Option<String>>,
    jobs: mpsc::Sender<AutoJob>,
}

fn credential_entry(app: &AppHandle) -> keyring::Result<keyring::Entry> {
    let suffix = if cfg!(dev) { ".dev" } else { "" };
    let service = format!("{}{suffix}", app.config().identifier);
    keyring::Entry::new(&service, CREDENTIAL_ACCOUNT)
}

fn read_config(app: &AppHandle) -> Result<Config> {
    let entry = credential_entry(app).map_err(Error::internal)?;
    match entry.get_password() {
        Ok(raw) => serde_json::from_str(&raw).map_err(Error::internal),
        Err(keyring::Error::NoEntry) => Ok(Config::default()),
        Err(error) => Err(Error::internal(error)),
    }
}

fn persist_config(app: &AppHandle, config: &Config) -> Result<()> {
    let value = serde_json::to_string(config).map_err(Error::internal)?;
    credential_entry(app)
        .and_then(|entry| entry.set_password(&value))
        .map_err(Error::internal)
}

/// 启动专用队列和已开启的接收端。系统凭据或端口不可用只影响直传。
pub fn init(app: &AppHandle) {
    let config = read_config(app).unwrap_or_default();
    let (jobs, mut pending) = mpsc::channel(QUEUE_CAPACITY);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(3))
        .timeout(REQUEST_TIMEOUT)
        .build()
        .expect("device transfer HTTP client");
    app.manage(DeviceTransfer {
        config: RwLock::new(config),
        receiver: Mutex::new(Receiver::default()),
        client,
        sending: Mutex::new(()),
        receipts: Mutex::new(VecDeque::new()),
        activity: RwLock::new(None),
        failures: RwLock::new(VecDeque::new()),
        last_file_received_at: RwLock::new(None),
        jobs,
    });

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<DeviceTransfer>();
        state.start_saved_receiver(&app).await;
        while let Some(job) = pending.recv().await {
            state.send_automatic(&app, job).await;
        }
    });
}

impl DeviceTransfer {
    fn snapshot(&self) -> Config {
        self.config
            .read()
            .expect("device transfer config poisoned")
            .clone()
    }

    fn apply(&self, app: &AppHandle, mut config: Config) -> Result<()> {
        persist_config(app, &config)?;
        config.generation = config.generation.wrapping_add(1);
        *self
            .config
            .write()
            .expect("device transfer config poisoned") = config;
        Ok(())
    }

    async fn start_saved_receiver(&self, app: &AppHandle) {
        let mut receiver = self.receiver.lock().await;
        let config = self.snapshot();
        if !config.preferences.receive_enabled
            || !config::valid_token(&config.token)
            || paths::is_storage_fallback_active(app)
        {
            return;
        }
        match bind(config.preferences.port).await {
            Ok(listener) => receiver.task = Some(spawn_listener(app.clone(), listener)),
            Err(error) => receiver.error = Some(error),
        }
    }

    pub async fn view(&self, app: &AppHandle) -> View {
        let receiver = self.receiver.lock().await;
        let config = self.snapshot();
        let running = receiver
            .task
            .as_ref()
            .is_some_and(|task| !task.is_finished());
        let ip = advertised_ip();
        let failures = self
            .failures
            .read()
            .expect("device transfer failures poisoned")
            .iter()
            .map(|failure| {
                let mut view = failure.view.clone();
                view.retryable = Self::retry_peer(&config, failure).is_some();
                view
            })
            .collect();
        View {
            address: format!("http://{ip}:{}{RECEIVE_PATH}", config.preferences.port),
            peers: config.peers.iter().map(PeerView::from).collect(),
            preferences: config.preferences,
            running,
            receiver_error: receiver
                .error
                .map(|error| label(current_language(app), error.key()).to_owned()),
            activity: self
                .activity
                .read()
                .expect("device transfer activity poisoned")
                .clone(),
            failures,
            last_file_received_at: self
                .last_file_received_at
                .read()
                .expect("received file state poisoned")
                .clone(),
        }
    }

    /// 先取得新端口，再持久化并替换监听器。保存失败时旧端口继续服务。
    pub async fn save_preferences(&self, app: &AppHandle, preferences: Preferences) -> Result<()> {
        let mut receiver = self.receiver.lock().await;
        let mut next = self.snapshot();
        next.preferences = preferences;
        self.replace_receiver_config(app, &mut receiver, next).await
    }

    pub(crate) fn export_config_file(&self) -> PortableDeviceConfig {
        self.snapshot().into()
    }

    /// 恢复配置后，使用与手动保存相同的监听器切换和凭据写入流程。
    pub(crate) async fn import_config_file(
        &self,
        app: &AppHandle,
        imported: PortableDeviceConfig,
    ) -> Result<()> {
        let mut receiver = self.receiver.lock().await;
        let mut next = self.snapshot();
        next.apply_portable(imported)?;
        self.replace_receiver_config(app, &mut receiver, next).await
    }

    /// 持有 receiver 锁时准备新监听器，配置写入失败会继续使用旧监听器。
    async fn replace_receiver_config(
        &self,
        app: &AppHandle,
        receiver: &mut Receiver,
        mut next: Config,
    ) -> Result<()> {
        let preferences = &next.preferences;
        next.validate_preferences(preferences)?;
        let previous_port = self
            .config
            .read()
            .expect("device transfer config poisoned")
            .preferences
            .port;
        let running = receiver
            .task
            .as_ref()
            .is_some_and(|task| !task.is_finished());
        let needs_bind =
            preferences.receive_enabled && (!running || preferences.port != previous_port);
        let listener = if needs_bind {
            if paths::is_storage_fallback_active(app) {
                return Err(Error::Disabled);
            }
            Some(bind(preferences.port).await?)
        } else {
            None
        };
        if preferences.receive_enabled && !config::valid_token(&next.token) {
            next.token = config::generate_token();
        }
        let enabled = preferences.receive_enabled;
        self.apply(app, next)?;
        if !enabled || listener.is_some() {
            if let Some(task) = receiver.task.take() {
                task.abort();
            }
        }
        if let Some(listener) = listener {
            receiver.task = Some(spawn_listener(app.clone(), listener));
        }
        receiver.error = None;
        notify(app);
        Ok(())
    }

    pub async fn save_peer(&self, app: &AppHandle, input: PeerInput) -> Result<()> {
        let _control = self.receiver.lock().await;
        let mut config = self.snapshot();
        config.save_peer(input)?;
        self.apply(app, config)?;
        notify(app);
        Ok(())
    }

    pub async fn remove_peer(&self, app: &AppHandle, id: &str) -> Result<()> {
        let _control = self.receiver.lock().await;
        let mut config = self.snapshot();
        config.remove_peer(id);
        self.apply(app, config)?;
        notify(app);
        Ok(())
    }

    pub async fn copy_address(&self, app: &AppHandle, token: bool, pairing: bool) -> Result<()> {
        let view = self.view(app).await;
        if !view.running {
            return Err(Error::Disabled);
        }
        let value = if pairing {
            Pairing {
                name: device_name(),
                address: view.address,
                token: self.snapshot().token,
            }
            .encode()?
        } else if token {
            self.snapshot().token
        } else {
            view.address
        };
        let guard = app.state::<Arc<WritebackGuard>>();
        write_raw_text(guard.inner().as_ref(), &value).map_err(Error::internal)
    }

    /// Resolve and check local file paths before the send dialog offers to transmit them.
    pub async fn check_item(&self, app: &AppHandle, id: &str) -> Result<()> {
        let item = load_item(app, id).await?;
        if item.kind != ClipboardKind::Files {
            return Ok(());
        }
        tauri::async_runtime::spawn_blocking(move || content::check_files(&item))
            .await
            .map_err(Error::internal)?
    }

    pub async fn send_to(
        &self,
        app: &AppHandle,
        peer_id: &str,
        item_id: Option<&str>,
    ) -> Result<TransferActivity> {
        let _sending = self.sending.try_lock().map_err(|_| Error::Busy)?;
        let peer = self
            .snapshot()
            .peers
            .into_iter()
            .find(|peer| peer.id == peer_id)
            .ok_or(Error::MissingDevice)?;
        self.send_item(app, &peer, item_id, None, None).await
    }

    async fn send_automatic(&self, app: &AppHandle, job: AutoJob) {
        let _sending = self.sending.lock().await;
        let config = self.snapshot();
        if config.generation != job.generation
            || config.preferences.target.as_deref() != Some(job.target.as_str())
            || config.preferences.mode == PushMode::Manual
        {
            return;
        }
        if let Some(peer) = config.peers.iter().find(|peer| peer.id == job.target) {
            let _ = self
                .send_item(app, peer, Some(&job.id), Some(&job), None)
                .await;
        }
    }

    fn retry_peer<'a>(config: &'a Config, failure: &FailedSend) -> Option<&'a Peer> {
        if config.preferences.target.as_deref() != Some(&failure.job.target)
            || config.preferences.mode == PushMode::Manual
        {
            return None;
        }
        config.peers.iter().find(|peer| {
            peer.id == failure.job.target
                && blake3::hash(peer.token.as_bytes()) == failure.peer_token
        })
    }

    /// Revalidate the original item and target. Reuse a request ID only for identical bytes so a
    /// receiver can return a lost receipt without saving the same files again.
    pub async fn retry_failure(&self, app: &AppHandle, id: &str) -> Result<TransferActivity> {
        let _sending = self.sending.try_lock().map_err(|_| Error::Busy)?;
        let failure = self
            .failures
            .read()
            .expect("device transfer failures poisoned")
            .iter()
            .find(|failure| failure.view.id == id)
            .cloned()
            .ok_or(Error::MissingContent)?;
        let config = self.snapshot();
        let peer = Self::retry_peer(&config, &failure).ok_or(Error::MissingDevice)?;
        let job = AutoJob {
            generation: config.generation,
            ..failure.job
        };
        self.send_item(app, peer, Some(&job.id), Some(&job), failure.receipt)
            .await
    }

    async fn send_item(
        &self,
        app: &AppHandle,
        peer: &Peer,
        id: Option<&str>,
        job: Option<&AutoJob>,
        mut attempt: Option<Attempt>,
    ) -> Result<TransferActivity> {
        let result = async {
            if paths::is_storage_fallback_active(app) {
                return Err(Error::Disabled);
            }
            let (kind, content) = if let Some(id) = id {
                let item = load_item(app, id).await?;
                if job.is_some_and(|job| {
                    !config::matches_rule(&self.snapshot().preferences, job.trigger, &item)
                }) {
                    // A filtered item never started a transfer.
                    return Ok(None);
                }
                let pool = app.state::<DatabaseState>().pool().await;
                let formats = formats::find_item_formats_for(&pool, &item)
                    .await
                    .map_err(Error::internal)?;
                let image_path = (item.kind == ClipboardKind::Image)
                    .then(|| app.state::<ImageStore>().origin_path(&item.content));
                tauri::async_runtime::spawn_blocking(move || {
                    content::prepare(&item, &formats, image_path.as_deref())
                })
                .await
                .map_err(Error::internal)??
            } else {
                (Kind::Test, Vec::new())
            };

            let mut header = Header::new(kind, device_name());
            if job.is_some() {
                let content_hash = blake3::hash(&content);
                if let Some(previous) = attempt.as_ref().filter(|previous| {
                    previous.content_hash == content_hash && previous.kind == kind
                }) {
                    header.id.clone_from(&previous.request_id);
                }
                attempt = Some(Attempt {
                    request_id: header.id.clone(),
                    content_hash,
                    kind,
                });
            }
            let packet = wire::request(&header, &content, &peer.token)?;
            drop(content);
            if job.is_some_and(|job| self.snapshot().generation != job.generation) {
                return Ok(None);
            }
            wire::send(&self.client, peer, &header, packet)
                .await
                .map(Some)
        }
        .await;
        let result = match result {
            Ok(Some(ack)) => Ok(ack),
            Ok(None) => return Err(Error::Disabled),
            Err(error) => Err(error),
        };
        if let Some(job) = job {
            self.track_failure(app, peer, job, attempt, result.err());
        }
        let activity = self.record_activity(app, &peer.name, id.is_none(), result);
        result.map(|_| activity)
    }

    fn track_failure(
        &self,
        app: &AppHandle,
        peer: &Peer,
        job: &AutoJob,
        receipt: Option<Attempt>,
        error: Option<Error>,
    ) {
        let mut failures = self
            .failures
            .write()
            .expect("device transfer failures poisoned");
        let previous = failures
            .iter()
            .position(|record| record.job.target == job.target && record.job.id == job.id)
            .and_then(|index| failures.remove(index));
        let Some(error) = error else {
            return;
        };
        let id = previous.map_or_else(
            || uuid::Uuid::new_v4().simple().to_string(),
            |record| record.view.id,
        );
        failures.push_front(FailedSend {
            receipt,
            job: job.clone(),
            peer_token: blake3::hash(peer.token.as_bytes()),
            view: FailureView {
                id,
                peer: peer.name.clone(),
                at: Utc::now().to_rfc3339(),
                message: label(current_language(app), error.key()).to_owned(),
                retryable: true,
            },
        });
        failures.truncate(RECENT_FAILURE_COUNT);
    }

    fn record_activity(
        &self,
        app: &AppHandle,
        peer: &str,
        tested: bool,
        result: Result<Ack>,
    ) -> TransferActivity {
        let activity = TransferActivity {
            peer: peer.to_owned(),
            at: Utc::now().to_rfc3339(),
            success: result.is_ok(),
            tested,
            clipboard_failed: matches!(result, Ok(Ack::ClipboardFailed)),
            message: result
                .err()
                .map(|error| label(current_language(app), error.key()).to_owned()),
        };
        *self
            .activity
            .write()
            .expect("device transfer activity poisoned") = Some(activity.clone());
        notify(app);
        activity
    }
}

pub fn has_peers(app: &AppHandle) -> bool {
    app.try_state::<DeviceTransfer>().is_some_and(|state| {
        !state
            .config
            .read()
            .expect("device transfer config poisoned")
            .peers
            .is_empty()
    })
}

/// 监听或收藏入口只投递条目 ID。实际发送在有限队列中重新检查规则、来源和敏感标记。
pub fn queue(app: &AppHandle, trigger: Trigger, ids: impl IntoIterator<Item = String>) {
    let Some(state) = app.try_state::<DeviceTransfer>() else {
        return;
    };
    let config = state
        .config
        .read()
        .expect("device transfer config poisoned");
    let matches_trigger = matches!(
        (config.preferences.mode, trigger),
        (PushMode::Favorites, Trigger::Favorite)
            | (PushMode::Categories | PushMode::Files, Trigger::Capture)
    );
    if !matches_trigger {
        return;
    }
    let Some(target) = config.preferences.target.as_ref() else {
        return;
    };
    for id in ids {
        if let Err(error) = state.jobs.try_send(AutoJob {
            id,
            trigger,
            target: target.clone(),
            generation: config.generation,
        }) {
            if let Some(peer) = config.peers.iter().find(|peer| &peer.id == target) {
                let job = error.into_inner();
                state.track_failure(app, peer, &job, None, Some(Error::Busy));
                state.record_activity(app, &peer.name, false, Err(Error::Busy));
            }
        }
    }
}

async fn bind(port: u16) -> Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
        .await
        .map_err(|error| {
            log::warn!("device transfer listener could not bind port {port}: {error}");
            Error::PortUnavailable
        })
}

fn advertised_ip() -> Ipv4Addr {
    let resolve = || -> Option<Ipv4Addr> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
        match socket.local_addr().ok()? {
            SocketAddr::V4(address) if config::local_ip(*address.ip()) => Some(*address.ip()),
            _ => None,
        }
    };
    resolve().unwrap_or(Ipv4Addr::LOCALHOST)
}

fn device_name() -> String {
    let host = hostname::get().unwrap_or_default();
    let name: String = host
        .to_string_lossy()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(30)
        .collect();
    if name.is_empty() {
        "EcoPasteSuper".into()
    } else {
        name
    }
}

fn notify(app: &AppHandle) {
    if let Err(error) = app.emit(UPDATED_EVENT, ()) {
        log::debug!("device transfer status emit failed: {error}");
    }
}

fn spawn_listener(app: AppHandle, listener: TcpListener) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                _ = connections.join_next(), if !connections.is_empty() => {}
                result = listener.accept() => {
                    let (stream, remote) = match result {
                        Ok(connection) => connection,
                        Err(error) => {
                            log::warn!("device transfer listener stopped: {error}");
                            notify(&app);
                            break;
                        }
                    };
                    if !matches!(remote, SocketAddr::V4(address) if config::local_ip(*address.ip())) || connections.len() >= 2 {
                        continue;
                    }
                    let app = app.clone();
                    connections.spawn(async move {
                        let handler = service_fn(|request| handle_request(&app, request));
                        let connection = http1::Builder::new().keep_alive(false)
                            .serve_connection(TokioIo::new(stream), handler);
                        let _ = tokio::time::timeout(REQUEST_TIMEOUT + Duration::from_secs(5), connection).await;
                    });
                }
            }
        }
    })
}

async fn handle_request(
    app: &AppHandle,
    request: Request<Incoming>,
) -> std::result::Result<Response<Full<Bytes>>, Infallible> {
    if request.method() != Method::POST || request.uri().path() != RECEIVE_PATH {
        return Ok(response(StatusCode::NOT_FOUND, Bytes::new()));
    }
    let state = app.state::<DeviceTransfer>();
    let config = state.snapshot();
    if !config.preferences.receive_enabled || paths::is_storage_fallback_active(app) {
        return Ok(response(StatusCode::SERVICE_UNAVAILABLE, Bytes::new()));
    }
    let result = accept_body(
        request.into_body(),
        &config.token,
        &state.receipts,
        |header, data| receive_content(app, header, data, config.preferences.auto_copy),
    )
    .await;
    Ok(match result {
        Ok(bytes) => response(StatusCode::OK, bytes),
        Err(error) => response(error.status(), Bytes::new()),
    })
}

/// 接受一个已配对的请求，入库完成后签发回执。重复报文重用已完成的回执。
async fn accept_body<F, Fut>(
    body: Incoming,
    token: &str,
    receipts: &Mutex<VecDeque<(String, Ack)>>,
    receive: F,
) -> Result<Bytes>
where
    F: FnOnce(Header, Vec<u8>) -> Fut,
    Fut: Future<Output = Result<Ack>>,
{
    let (header, data) = wire::read_request(body, token).await?;
    let mut receipts = receipts.try_lock().map_err(|_| Error::Busy)?;
    if let Some((_, ack)) = receipts.iter().find(|(id, _)| id == &header.id) {
        return wire::receipt(&header.id, *ack, token);
    }
    let id = header.id.clone();
    let ack = if header.kind == Kind::Test {
        Ack::Received
    } else {
        receive(header, data).await?
    };
    if receipts.len() == RECENT_RECEIPT_COUNT {
        receipts.pop_front();
    }
    receipts.push_back((id.clone(), ack));
    wire::receipt(&id, ack, token)
}

fn response(status: StatusCode, bytes: Bytes) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(bytes));
    *response.status_mut() = status;
    response
}

async fn receive_content(
    app: &AppHandle,
    header: Header,
    data: Vec<u8>,
    auto_copy: bool,
) -> Result<Ack> {
    let paths = app.state::<paths::StoragePaths>();
    let _storage = paths.switch_lock.try_lock().map_err(|_| Error::Busy)?;
    let settings = app.state::<SettingsStore>().snapshot().clipboard;
    let kind = header.kind;
    let downloads = if kind == Kind::Files {
        received_files_dir(app)?
    } else {
        PathBuf::new()
    };
    let (mut item, formats, download) = tauri::async_runtime::spawn_blocking({
        let app = app.clone();
        move || {
            let store = app.state::<ImageStore>();
            prepare_received(&store, &settings, &downloads, kind, data)
        }
    })
    .await
    .map_err(Error::internal)??;
    let now = Utc::now();
    let id = format!(
        "{SOURCE_PREFIX}{}",
        blake3::hash(header.source.as_bytes()).to_hex()
    );
    item.source_app_id = Some(id.clone());
    let source = ClipboardApp {
        id,
        name: header.source.clone(),
        icon_file: None,
        platform: item.platform,
        created_at: now,
        updated_at: now,
    };
    let pool = app.state::<DatabaseState>().pool().await;
    // 直传必须保留来源，自动规则依靠它排除收到的记录。
    crate::db::apps::upsert_app(&pool, &source)
        .await
        .map_err(Error::internal)?;
    persist_with_formats_and_notify(app, &pool, &item, None, &formats)
        .await
        .map_err(Error::internal)?;
    if let Some(download) = download {
        let _ = download.keep();
        let state = app.state::<DeviceTransfer>();
        *state
            .last_file_received_at
            .write()
            .expect("received file state poisoned") = Some(now.to_rfc3339());
        notify(app);
    }
    if auto_copy
        && write_item_to_clipboard(
            &app.state::<ImageStore>(),
            app.state::<Arc<WritebackGuard>>().inner().as_ref(),
            &item,
            false,
            &formats,
            current_language(app),
        )
        .is_err()
    {
        return Ok(Ack::ClipboardFailed);
    }
    Ok(Ack::Received)
}

async fn load_item(app: &AppHandle, id: &str) -> Result<ClipboardItem> {
    let pool = app.state::<DatabaseState>().pool().await;
    items::find_item_by_id(&pool, id)
        .await
        .map_err(Error::internal)?
        .ok_or(Error::MissingContent)
}

fn received_files_dir(app: &AppHandle) -> Result<PathBuf> {
    Ok(app
        .path()
        .download_dir()
        .map_err(Error::internal)?
        .join("EcoPasteSuper"))
}

pub fn open_received_files(app: &AppHandle) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;

    let directory = received_files_dir(app)?;
    std::fs::create_dir_all(&directory).map_err(Error::internal)?;
    app.opener()
        .open_path(directory.to_string_lossy(), None::<&str>)
        .map_err(Error::internal)
}

fn prepare_received(
    store: &ImageStore,
    settings: &Clipboard,
    downloads: &Path,
    kind: Kind,
    data: Vec<u8>,
) -> Result<(ClipboardItem, Vec<ItemFormat>, Option<tempfile::TempDir>)> {
    let received = content::parse(kind, data, &settings.capture, downloads)?;
    let mut item = build_item_with_settings(
        store,
        &received.payload,
        &settings.capture,
        &settings.sensitive,
        false,
    )
    .map_err(Error::internal)?
    .ok_or(Error::Rejected)?;
    let formats = match &received.payload {
        ClipboardPayload::Text(text) => collect_rich_formats(
            text,
            &settings.capture,
            false,
            text.rtf.as_ref().map(|rtf| rtf.as_bytes().to_vec()),
        ),
        _ => Vec::new(),
    };
    if !apply_companion_secret_policy(&mut item, &formats, &settings.sensitive) {
        return Err(Error::Rejected);
    }
    Ok((item, formats, received.download))
}

#[cfg(test)]
mod tests;
