use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};
use url::{Host, Url};
use uuid::Uuid;

use crate::db::models::ClipboardItem;
use crate::db::sync_scope::{deserialize_categories, SyncCategory};

use super::{Error, Result};

pub(super) const RECEIVE_PATH: &str = "/api/device-transfer/v1";
const DEFAULT_PORT: u16 = 41234;
const MAX_PEERS: usize = 5;
const PAIRING_PREFIX: &str = "EcoPasteSuper Pairing v1\n";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pairing {
    pub(super) name: String,
    pub(super) address: String,
    pub(super) token: String,
}

impl Pairing {
    pub(super) fn encode(&self) -> Result<String> {
        serde_json::to_string(self)
            .map(|body| format!("{PAIRING_PREFIX}{body}"))
            .map_err(Error::internal)
    }

    /// Decode one versioned pairing record using the validation for saved LAN peers.
    pub fn parse(text: &str) -> Result<Self> {
        let trimmed = text.trim();
        if trimmed.len() > 512 {
            return Err(Error::InvalidPairing);
        }
        let normalized = trimmed.replace("\r\n", "\n");
        let body = normalized
            .strip_prefix(PAIRING_PREFIX)
            .ok_or(Error::InvalidPairing)?;
        let mut pairing: Self = serde_json::from_str(body).map_err(|_| Error::InvalidPairing)?;
        pairing.name = normalize_name(&pairing.name)?.to_owned();
        pairing.address = normalize_address(&pairing.address)?;
        if !valid_token(&pairing.token) {
            return Err(Error::InvalidToken);
        }
        Ok(pairing)
    }
}

pub(crate) fn is_pairing_text(text: &str) -> bool {
    text.trim_start().starts_with(PAIRING_PREFIX.trim_end()) && Pairing::parse(text).is_ok()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PushMode {
    #[default]
    Manual,
    Favorites,
    Categories,
    Files,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Preferences {
    pub receive_enabled: bool,
    pub port: u16,
    pub auto_copy: bool,
    pub mode: PushMode,
    #[serde(deserialize_with = "deserialize_categories")]
    pub categories: Vec<SyncCategory>,
    pub target: Option<String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            receive_enabled: false,
            port: DEFAULT_PORT,
            auto_copy: false,
            mode: PushMode::Manual,
            categories: SyncCategory::default_for_device(),
            target: None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Peer {
    pub id: String,
    pub name: String,
    pub address: String,
    pub token: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Config {
    #[serde(skip)]
    pub generation: u64,
    pub preferences: Preferences,
    pub peers: Vec<Peer>,
    pub token: String,
}

/// 端口、复制规则和对端凭据可以迁移，本机监听状态与接收令牌由目标设备管理。
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PortableDeviceConfig {
    port: u16,
    auto_copy: bool,
    mode: PushMode,
    #[serde(deserialize_with = "deserialize_categories")]
    categories: Vec<SyncCategory>,
    target: Option<String>,
    peers: Vec<Peer>,
}

impl From<Config> for PortableDeviceConfig {
    fn from(config: Config) -> Self {
        let preferences = config.preferences;
        Self {
            port: preferences.port,
            auto_copy: preferences.auto_copy,
            mode: preferences.mode,
            categories: preferences.categories,
            target: preferences.target,
            peers: config.peers,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerInput {
    id: Option<String>,
    name: String,
    address: String,
    token: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerView {
    pub id: String,
    pub name: String,
    pub address: String,
}

impl From<&Peer> for PeerView {
    fn from(peer: &Peer) -> Self {
        Self {
            id: peer.id.clone(),
            name: peer.name.clone(),
            address: peer.address.clone(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Capture,
    Favorite,
}

impl Config {
    pub(super) fn validate_preferences(&self, preferences: &Preferences) -> Result<()> {
        if preferences.port < 1024 {
            return Err(Error::InvalidSettings);
        }
        if preferences.mode == PushMode::Manual {
            return Ok(());
        }
        if preferences.mode == PushMode::Categories && preferences.categories.is_empty() {
            return Err(Error::InvalidSettings);
        }
        if preferences
            .target
            .as_deref()
            .is_none_or(|target| !self.peers.iter().any(|peer| peer.id == target))
        {
            return Err(Error::MissingDevice);
        }
        Ok(())
    }

    pub(super) fn save_peer(&mut self, input: PeerInput) -> Result<()> {
        let address = normalize_address(&input.address)?;
        let name = normalize_name(&input.name)?;

        let id = input.id.as_deref();
        if self
            .peers
            .iter()
            .any(|peer| peer.address == address && Some(peer.id.as_str()) != id)
        {
            return Err(Error::InvalidSettings);
        }

        let token = input.token.trim().to_ascii_lowercase();
        if !token.is_empty() && !valid_token(&token) {
            return Err(Error::InvalidToken);
        }
        if let Some(id) = id {
            let peer = self
                .peers
                .iter_mut()
                .find(|peer| peer.id == id)
                .ok_or(Error::MissingDevice)?;
            peer.name = name.into();
            peer.address = address;
            if !token.is_empty() {
                peer.token = token;
            }
        } else {
            if self.peers.len() >= MAX_PEERS {
                return Err(Error::InvalidSettings);
            }
            if token.is_empty() {
                return Err(Error::InvalidToken);
            }
            self.peers.push(Peer {
                id: Uuid::new_v4().simple().to_string(),
                name: name.into(),
                address,
                token,
            });
        }
        Ok(())
    }

    /// 检查所有对端后再替换可迁移字段，保留此设备的接收身份。
    pub(super) fn apply_portable(&mut self, mut imported: PortableDeviceConfig) -> Result<()> {
        if imported.peers.len() > MAX_PEERS {
            return Err(Error::InvalidSettings);
        }
        for index in 0..imported.peers.len() {
            let (previous, remaining) = imported.peers.split_at_mut(index);
            let peer = &mut remaining[0];
            peer.name = normalize_name(&peer.name)?.into();
            peer.address = normalize_address(&peer.address)?;
            if !valid_token(&peer.token) {
                return Err(Error::InvalidToken);
            }
            if Uuid::parse_str(&peer.id).is_err()
                || previous
                    .iter()
                    .any(|other| other.id == peer.id || other.address == peer.address)
            {
                return Err(Error::InvalidSettings);
            }
        }
        self.peers = imported.peers;
        self.preferences.port = imported.port;
        self.preferences.auto_copy = imported.auto_copy;
        self.preferences.mode = imported.mode;
        self.preferences.categories = imported.categories;
        self.preferences.target = imported.target;
        Ok(())
    }

    pub(super) fn remove_peer(&mut self, id: &str) {
        self.peers.retain(|peer| peer.id != id);
        if self.preferences.target.as_deref() == Some(id) {
            self.preferences.target = None;
            self.preferences.mode = PushMode::Manual;
        }
    }
}

fn normalize_name(value: &str) -> Result<&str> {
    let name = value.trim();
    if name.is_empty() || name.len() > 72 || name.chars().any(char::is_control) {
        return Err(Error::InvalidSettings);
    }
    Ok(name)
}

/// 自动发送仅由本机采集或收藏动作触发，并按剪贴板现有的分类判定。
pub(super) fn matches_rule(
    preferences: &Preferences,
    trigger: Trigger,
    item: &ClipboardItem,
) -> bool {
    if item.is_sensitive
        || item
            .source_app_id
            .as_deref()
            .is_some_and(|id| id.starts_with(super::SOURCE_PREFIX))
    {
        return false;
    }
    match (preferences.mode, trigger) {
        (PushMode::Favorites, Trigger::Favorite) => item.is_favorite,
        (PushMode::Categories, Trigger::Capture) => {
            preferences.categories.contains(&SyncCategory::of(item))
        }
        (PushMode::Files, Trigger::Capture) => SyncCategory::of(item) == SyncCategory::Files,
        _ => false,
    }
}

pub(super) fn generate_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub(super) fn valid_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn local_ip(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local() || ip.is_loopback()
}

/// 直传只访问明确配置的局域网 IP，关闭代理和重定向由 HTTP 客户端负责。
fn normalize_address(value: &str) -> Result<String> {
    let mut url = Url::parse(value.trim()).map_err(|_| Error::InvalidAddress)?;
    if url.scheme() != "http"
        || !matches!(url.host(), Some(Host::Ipv4(ip)) if local_ip(ip))
        || !url.port().is_some_and(|port| port >= 1024)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "/" | RECEIVE_PATH)
    {
        return Err(Error::InvalidAddress);
    }
    url.set_path(RECEIVE_PATH);
    Ok(url.into())
}
