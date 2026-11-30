//! Telegram media-source domain model and network-independent logic.
//!
//! Source browsing deliberately lives outside the TDX1 namespace projection:
//! connections, local groups, pagination decisions, copy eligibility and public
//! link parsing are plain data transformations here, while `tg::sources` only
//! adapts grammers network types into these facts.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Telegram clients expose at most about two thousand dialogs usefully; the
/// scan is bounded so a large account cannot turn the picker into an endless
/// flood-wait generator.
pub const MAX_DIALOG_CANDIDATES: usize = 2000;
pub const MAX_PAGE_LIMIT: usize = 100;
pub const MAX_SEARCH_CHARS: usize = 120;
pub const MAX_TOPIC_SEARCH_CHARS: usize = 120;

#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum SourceError {
    #[error("Telegram source is not connected")]
    NotConnected,
    #[error("Telegram source is no longer available to this account")]
    Unavailable,
    #[error("invalid Telegram media page request")]
    InvalidPage,
    #[error("enter a public channel @username or t.me link")]
    InvalidPublicLink,
    #[error("this link is not a public channel you can access")]
    PublicChannelUnavailable,
    #[error("enter a group name of up to 80 characters")]
    InvalidGroupName,
    #[error("a source group already has that name")]
    GroupNameInUse,
    #[error("this source group no longer exists")]
    GroupMissing,
    #[error("Telegram does not allow this attachment to be saved")]
    CopyNotAllowed,
    #[error("this attachment changed; refresh the source and choose it again")]
    CopyChanged,
    #[error("this group no longer has topics enabled")]
    NotForum,
    #[error("this topic is no longer available")]
    TopicUnavailable,
}

/// The concrete chat shape a source points at. Saved Messages gets its own
/// kind because it is addressed as `InputPeerSelf`, not by the self user id.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SourcePeerKind {
    User,
    Bot,
    Saved,
    Group,
    Supergroup,
    Channel,
}

impl SourcePeerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Bot => "bot",
            Self::Saved => "saved",
            Self::Group => "group",
            Self::Supergroup => "supergroup",
            Self::Channel => "channel",
        }
    }

    /// Small group chats and Saved Messages need no access hash in input peers.
    pub fn hash_required(self) -> bool {
        !matches!(self, Self::Group | Self::Saved)
    }

    pub fn is_channel_like(self) -> bool {
        matches!(self, Self::Supergroup | Self::Channel)
    }
}

/// Dialog picker entry. `access_hash` remains local backend data; it is needed
/// to connect later without another full dialog walk.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceCandidate {
    pub kind: SourcePeerKind,
    pub id: i64,
    pub access_hash: i64,
    pub title: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub forum: bool,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub generation: Option<String>,
}

/// Persisted account-scoped connection. The generation is a capability-like
/// local epoch: disconnect/reconnect invalidates outstanding pages and copies.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceConnection {
    pub kind: SourcePeerKind,
    pub id: i64,
    pub access_hash: i64,
    pub title: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub forum: bool,
    #[serde(default)]
    pub protected: bool,
    pub generation: String,
    #[serde(default)]
    pub public_resolved: bool,
    #[serde(default)]
    pub connected_at: i64,
}

impl SourceConnection {
    pub fn key(&self) -> SourceKey {
        SourceKey {
            kind: self.kind,
            id: self.id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceKey {
    pub kind: SourcePeerKind,
    pub id: i64,
}

impl SourceKey {
    pub fn valid(self) -> bool {
        self.id > 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceGroup {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceGroupAssignment {
    pub peer_kind: SourcePeerKind,
    pub peer_id: i64,
    pub generation: String,
    pub group_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceOrganization {
    #[serde(default)]
    pub groups: Vec<SourceGroup>,
    #[serde(default)]
    pub assignments: Vec<SourceGroupAssignment>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct SourceMembership {
    peer_kind: SourcePeerKind,
    peer_id: i64,
    group_id: String,
}

/// JSON-persisted source state for one account slot. Membership is keyed by
/// peer, while the public organization view joins in the live generation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourcesStore {
    #[serde(default = "sources_version")]
    pub version: u32,
    #[serde(default)]
    pub connections: Vec<SourceConnection>,
    #[serde(default)]
    pub groups: Vec<SourceGroup>,
    #[serde(default)]
    memberships: Vec<SourceMembership>,
}

fn sources_version() -> u32 {
    1
}

impl Default for SourcesStore {
    fn default() -> Self {
        Self {
            version: sources_version(),
            connections: Vec::new(),
            groups: Vec::new(),
            memberships: Vec::new(),
        }
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn new_generation() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

pub fn sort_connections(sources: &mut [SourceConnection]) {
    sources.sort_by(|a, b| {
        a.title
            .to_lowercase()
            .cmp(&b.title.to_lowercase())
            .then(a.kind.cmp(&b.kind))
            .then(a.id.cmp(&b.id))
    });
}

impl SourcesStore {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::config::atomic_json_write(path, self)
    }

    pub fn connection(&self, kind: SourcePeerKind, id: i64) -> Option<&SourceConnection> {
        self.connections
            .iter()
            .find(|c| c.kind == kind && c.id == id)
    }

    pub fn connection_mut(
        &mut self,
        kind: SourcePeerKind,
        id: i64,
    ) -> Option<&mut SourceConnection> {
        self.connections
            .iter_mut()
            .find(|c| c.kind == kind && c.id == id)
    }

    /// Insert or refresh a connection. Reconnecting an already-connected peer
    /// is idempotent and keeps its existing generation.
    pub fn connect(
        &mut self,
        mut candidate: SourceCandidate,
        public_resolved: bool,
    ) -> SourceConnection {
        if let Some(existing) = self.connection_mut(candidate.kind, candidate.id) {
            existing.title = candidate.title;
            existing.username = candidate.username;
            existing.forum = candidate.forum;
            existing.protected = candidate.protected;
            if candidate.access_hash != 0 {
                existing.access_hash = candidate.access_hash;
            }
            return existing.clone();
        }
        let generation = new_generation();
        let conn = SourceConnection {
            kind: candidate.kind,
            id: candidate.id,
            access_hash: candidate.access_hash,
            title: std::mem::take(&mut candidate.title),
            username: std::mem::take(&mut candidate.username),
            forum: candidate.forum,
            protected: candidate.protected,
            generation,
            public_resolved,
            connected_at: unix_now(),
        };
        self.connections.push(conn.clone());
        sort_connections(&mut self.connections);
        conn
    }

    /// Remove a connection only when the generation still matches. Stale
    /// generations are not treated as successful disconnects.
    pub fn disconnect(
        &mut self,
        kind: SourcePeerKind,
        id: i64,
        generation: &str,
    ) -> std::result::Result<bool, SourceError> {
        let Some(pos) = self
            .connections
            .iter()
            .position(|c| c.kind == kind && c.id == id && c.generation == generation)
        else {
            return Err(SourceError::NotConnected);
        };
        self.connections.remove(pos);
        self.memberships
            .retain(|m| !(m.peer_kind == kind && m.peer_id == id));
        Ok(true)
    }

    pub fn connected_map(&self) -> HashMap<SourceKey, SourceConnection> {
        self.connections
            .iter()
            .cloned()
            .map(|c| (c.key(), c))
            .collect()
    }

    pub fn organization(&self) -> SourceOrganization {
        let mut groups = self.groups.clone();
        groups.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.id.cmp(&b.id))
        });
        let mut assignments = Vec::new();
        for m in &self.memberships {
            if let Some(conn) = self.connection(m.peer_kind, m.peer_id) {
                if self.groups.iter().any(|g| g.id == m.group_id) {
                    assignments.push(SourceGroupAssignment {
                        peer_kind: m.peer_kind,
                        peer_id: m.peer_id,
                        generation: conn.generation.clone(),
                        group_id: m.group_id.clone(),
                    });
                }
            }
        }
        assignments.sort_by(|a, b| {
            a.peer_kind
                .cmp(&b.peer_kind)
                .then(a.peer_id.cmp(&b.peer_id))
                .then(a.group_id.cmp(&b.group_id))
        });
        SourceOrganization {
            groups,
            assignments,
        }
    }

    pub fn save_group(
        &mut self,
        group_id: Option<&str>,
        name: &str,
    ) -> std::result::Result<SourceOrganization, SourceError> {
        let name = validate_group_name(name)?;
        let key = name.to_lowercase();
        let id = group_id.unwrap_or("");
        if self
            .groups
            .iter()
            .any(|g| g.name.to_lowercase() == key && g.id != id)
        {
            return Err(SourceError::GroupNameInUse);
        }
        if id.is_empty() {
            self.groups.push(SourceGroup {
                id: new_generation(),
                name,
            });
        } else {
            let Some(group) = self.groups.iter_mut().find(|g| g.id == id) else {
                return Err(SourceError::GroupMissing);
            };
            group.name = name;
        }
        Ok(self.organization())
    }

    pub fn delete_group(
        &mut self,
        group_id: &str,
    ) -> std::result::Result<SourceOrganization, SourceError> {
        let before = self.groups.len();
        self.groups.retain(|g| g.id != group_id);
        if self.groups.len() == before {
            return Err(SourceError::GroupMissing);
        }
        self.memberships.retain(|m| m.group_id != group_id);
        Ok(self.organization())
    }

    pub fn move_to_group(
        &mut self,
        kind: SourcePeerKind,
        id: i64,
        generation: &str,
        group_id: Option<&str>,
    ) -> std::result::Result<SourceOrganization, SourceError> {
        let Some(conn) = self.connection(kind, id) else {
            return Err(SourceError::NotConnected);
        };
        if conn.generation != generation {
            return Err(SourceError::NotConnected);
        }
        self.memberships
            .retain(|m| !(m.peer_kind == kind && m.peer_id == id));
        if let Some(group_id) = group_id.filter(|id| !id.is_empty()) {
            if !self.groups.iter().any(|g| g.id == group_id) {
                return Err(SourceError::GroupMissing);
            }
            self.memberships.push(SourceMembership {
                peer_kind: kind,
                peer_id: id,
                group_id: group_id.to_string(),
            });
        }
        Ok(self.organization())
    }
}

pub fn validate_group_name(name: &str) -> std::result::Result<String, SourceError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 80 || trimmed.chars().any(char::is_control) {
        return Err(SourceError::InvalidGroupName);
    }
    Ok(trimmed.to_string())
}

/// A candidate must be positive, unrestricted, have the access hash its peer
/// kind needs, and — for broadcast channels — not be a TDrive drive.
pub fn candidate_is_browsable(
    kind: SourcePeerKind,
    id: i64,
    access_hash: i64,
    restricted: bool,
    is_drive: bool,
) -> bool {
    id > 0
        && !restricted
        && !(kind.hash_required() && access_hash == 0)
        && !(kind == SourcePeerKind::Channel && is_drive)
}

fn positive_decimal(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 10
        && !value.starts_with('0')
        && value.chars().all(|c| c.is_ascii_digit())
}

/// Parse `@username`, `username`, `t.me/username` and `t.me/username/<msg>`;
/// returns the bare username. Invite links and foreign hosts are rejected.
pub fn parse_public_channel(input: &str) -> std::result::Result<String, SourceError> {
    let mut input = input.trim();
    if let Some(rest) = input.strip_prefix('@') {
        input = rest;
    } else if input.contains(['/', ':', '.']) {
        let rest = if let Some(rest) = input.strip_prefix("https://") {
            rest
        } else if input.contains("://") {
            return Err(SourceError::InvalidPublicLink);
        } else {
            input
        };
        if rest.contains('@') || rest.contains('?') || rest.contains('#') {
            return Err(SourceError::InvalidPublicLink);
        }
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        if !matches!(host, "t.me" | "www.t.me") {
            return Err(SourceError::InvalidPublicLink);
        }
        let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
        if parts.len() > 2
            || parts[0].is_empty()
            || (parts.len() == 2 && !positive_decimal(parts[1]))
        {
            return Err(SourceError::InvalidPublicLink);
        }
        input = parts[0];
    }
    if input.len() < 5
        || input.len() > 32
        || !input
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        || !input.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(SourceError::InvalidPublicLink);
    }
    Ok(input.to_string())
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceMediaKind {
    Image,
    Video,
    Audio,
    Document,
}

impl SourceMediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Document => "document",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKindFilter {
    All,
    Image,
    Video,
    Audio,
    Document,
}

pub fn parse_media_kind_filter(kind: &str) -> Option<MediaKindFilter> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "" | "all" => Some(MediaKindFilter::All),
        "image" | "images" | "photo" | "photos" => Some(MediaKindFilter::Image),
        "video" | "videos" => Some(MediaKindFilter::Video),
        "audio" | "audios" | "music" | "voice" => Some(MediaKindFilter::Audio),
        "document" | "documents" | "file" | "files" => Some(MediaKindFilter::Document),
        _ => None,
    }
}

pub fn matches_media_kind(item_kind: SourceMediaKind, filter: MediaKindFilter) -> bool {
    match filter {
        MediaKindFilter::All => true,
        MediaKindFilter::Image => item_kind == SourceMediaKind::Image,
        MediaKindFilter::Video => item_kind == SourceMediaKind::Video,
        MediaKindFilter::Audio => item_kind == SourceMediaKind::Audio,
        MediaKindFilter::Document => item_kind == SourceMediaKind::Document,
    }
}

/// Network-independent facts lifted out of a Telegram message. Tests build
/// these directly; the grammers adapter owns all TL-specific matching.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceMessageFacts {
    pub msg_id: i64,
    pub topic_id: i64,
    pub date: i64,
    pub caption: String,
    pub grouped_id: Option<i64>,
    pub noforwards: bool,
    pub restricted: bool,
    pub ttl_period: i64,
    pub media: Option<SourceMediaFacts>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceMediaFacts {
    /// Photo id or document id — stable identity for copy validation.
    pub document_id: i64,
    pub size: i64,
    pub name: String,
    pub mime_type: String,
    pub duration: i64,
    pub width: i32,
    pub height: i32,
    pub ttl_seconds: i64,
    /// Telegram's compressed photo object, as opposed to a document that
    /// merely contains image bytes. Native photos are not copy-eligible as
    /// documents because a byte-identical original cannot be reconstructed.
    pub native_photo: bool,
    pub video: bool,
    pub audio: bool,
    pub paid: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceMediaItem {
    pub msg_id: i64,
    pub topic_id: i64,
    pub date: i64,
    pub name: String,
    pub size: i64,
    pub duration: i64,
    pub mime_type: String,
    pub kind: SourceMediaKind,
    pub caption: String,
    pub width: i32,
    pub height: i32,
    #[serde(default)]
    pub grouped_id: Option<i64>,
    pub streamable: bool,
    pub protected: bool,
    #[serde(default)]
    pub block_reason: String,
    #[serde(default)]
    pub telegram_url: String,
    #[serde(default)]
    pub copy_identity: String,
    /// Telegram's media-resend fast path preserves exact document bytes only
    /// for ordinary documents. Encrypted download/re-upload remains available
    /// for native photos when `copy_identity` is present.
    #[serde(default)]
    pub fast_copy: bool,
}

pub fn fallback_media_name(facts: &SourceMediaFacts) -> String {
    if !facts.name.trim().is_empty() {
        return facts.name.trim().to_string();
    }
    if facts.native_photo {
        return "photo.jpg".into();
    }
    let subtype = facts.mime_type.split('/').next_back().unwrap_or("");
    let ext = match subtype {
        "jpeg" => "jpg",
        "mpeg" if facts.mime_type.starts_with("audio/") => "mp3",
        "mp4" => "mp4",
        "webm" => "webm",
        "png" => "png",
        "gif" => "gif",
        "pdf" => "pdf",
        _ => "bin",
    };
    let stem = if facts.video {
        "video"
    } else if facts.audio {
        "audio"
    } else if facts.mime_type.starts_with("image/") {
        "image"
    } else {
        "document"
    };
    format!("{stem}.{ext}")
}

pub fn telegram_url(kind: SourcePeerKind, id: i64, username: &str, msg_id: i64) -> String {
    let username = username.trim_start_matches('@');
    if matches!(
        kind,
        SourcePeerKind::User | SourcePeerKind::Bot | SourcePeerKind::Saved
    ) {
        return if username.is_empty() {
            String::new()
        } else {
            format!("https://t.me/{username}")
        };
    }
    if !username.is_empty() {
        format!("https://t.me/{username}/{msg_id}")
    } else {
        format!("https://t.me/c/{id}/{msg_id}")
    }
}

pub fn copy_identity(
    kind: SourcePeerKind,
    peer_id: i64,
    msg_id: i64,
    document_id: i64,
    size: i64,
) -> String {
    let input = format!(
        "{}/{}/{}/{}/{}",
        kind.as_str(),
        peer_id,
        msg_id,
        document_id,
        size
    );
    hex::encode(sha2::Sha256::digest(input.as_bytes()))
}

/// Whether the source bytes may leave Telegram at all. This is narrower than
/// `copy_allowed`: native compressed photos cannot be re-sent as byte-identical
/// documents, but they can still be downloaded byte-for-byte for an encrypted
/// re-upload. Protected, restricted, paid, and self-destructing media remain
/// unavailable to both paths.
pub fn download_copy_allowed(
    source_protected: bool,
    facts: &SourceMessageFacts,
) -> std::result::Result<(), SourceError> {
    let Some(media) = &facts.media else {
        return Err(SourceError::CopyNotAllowed);
    };
    if facts.msg_id <= 0
        || media.document_id <= 0
        || media.size <= 0
        || media.paid
        || source_protected
        || facts.noforwards
        || facts.restricted
        || media.ttl_seconds > 0
        || facts.ttl_period > 0
    {
        return Err(SourceError::CopyNotAllowed);
    }
    Ok(())
}

/// Whether a document can become a byte-identical file in the user's drive
/// through Telegram's media-resend fast path.
pub fn copy_allowed(
    source_protected: bool,
    facts: &SourceMessageFacts,
) -> std::result::Result<(), SourceError> {
    let Some(media) = &facts.media else {
        return Err(SourceError::CopyNotAllowed);
    };
    if facts.msg_id <= 0
        || media.document_id <= 0
        || media.size <= 0
        || media.native_photo
        || media.paid
        || source_protected
        || facts.noforwards
        || facts.restricted
        || media.ttl_seconds > 0
        || facts.ttl_period > 0
        || facts.caption.starts_with("TDX1|")
    {
        return Err(SourceError::CopyNotAllowed);
    }
    Ok(())
}

/// Convert message facts into a UI-ready item. Unsupported non-file media
/// (polls, locations, contacts) returns None and never enters browsing.
pub fn media_item(
    source_kind: SourcePeerKind,
    source_id: i64,
    source_username: &str,
    source_protected: bool,
    source_forum: bool,
    facts: &SourceMessageFacts,
) -> Option<SourceMediaItem> {
    let media = facts.media.as_ref()?;
    if facts.msg_id <= 0 || media.document_id <= 0 || media.size <= 0 {
        return None;
    }
    let kind = if media.video {
        SourceMediaKind::Video
    } else if media.audio {
        SourceMediaKind::Audio
    } else if media.native_photo || media.mime_type.starts_with("image/") {
        SourceMediaKind::Image
    } else {
        SourceMediaKind::Document
    };
    let mut topic_id = facts.topic_id;
    if source_forum && topic_id == 0 {
        topic_id = 1;
    }
    let mut item = SourceMediaItem {
        msg_id: facts.msg_id,
        topic_id,
        date: facts.date,
        name: fallback_media_name(media),
        size: media.size,
        duration: media.duration,
        mime_type: media.mime_type.clone(),
        kind,
        caption: facts.caption.clone(),
        width: media.width,
        height: media.height,
        grouped_id: facts.grouped_id,
        streamable: true,
        protected: source_protected || facts.noforwards,
        block_reason: String::new(),
        telegram_url: telegram_url(source_kind, source_id, source_username, facts.msg_id),
        copy_identity: String::new(),
        fast_copy: copy_allowed(source_protected, facts).is_ok(),
    };
    if facts.restricted {
        item.block_reason = "restricted".into();
        item.streamable = false;
    } else if media.paid {
        item.block_reason = "paid".into();
        item.streamable = false;
    } else if media.ttl_seconds > 0 || facts.ttl_period > 0 {
        item.block_reason = "expires".into();
        item.streamable = false;
    }
    if download_copy_allowed(source_protected, facts).is_ok() {
        item.copy_identity = copy_identity(
            source_kind,
            source_id,
            facts.msg_id,
            media.document_id,
            media.size,
        );
    }
    Some(item)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceMediaPage {
    pub peer_kind: SourcePeerKind,
    pub peer_id: i64,
    pub generation: String,
    pub items: Vec<SourceMediaItem>,
    pub forum: bool,
    pub topic_id: i64,
    #[serde(default)]
    pub topics: Vec<SourceForumTopic>,
    pub next_offset_id: i64,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceForumTopic {
    pub id: i64,
    pub title: String,
    pub icon_color: i32,
    #[serde(default)]
    pub icon_emoji_id: String,
    pub closed: bool,
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceTopicCursor {
    pub offset_date: i64,
    pub offset_id: i64,
    pub offset_topic: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceTopicPage {
    pub peer_kind: SourcePeerKind,
    pub peer_id: i64,
    pub generation: String,
    pub forum: bool,
    pub topics: Vec<SourceForumTopic>,
    pub next_offset_date: i64,
    pub next_offset_id: i64,
    pub next_offset_topic: i64,
    pub has_more: bool,
}

pub fn validate_page_request(
    offset_id: i64,
    limit: usize,
    search: &str,
    media_kind: &str,
) -> std::result::Result<(MediaKindFilter, String), SourceError> {
    if offset_id < 0
        || offset_id > i32::MAX as i64
        || limit == 0
        || limit > MAX_PAGE_LIMIT
        || search.chars().count() > MAX_SEARCH_CHARS
    {
        return Err(SourceError::InvalidPage);
    }
    let Some(filter) = parse_media_kind_filter(media_kind) else {
        return Err(SourceError::InvalidPage);
    };
    Ok((filter, search.trim().to_string()))
}

#[derive(Debug, Clone)]
pub struct PageBatchEntry {
    pub msg_id: i64,
    pub item: Option<SourceMediaItem>,
}

/// Newest-first offset-id paging state. Telegram pages are filtered after
/// server-side narrowing, so up to four raw batches may fill one UI page.
#[derive(Debug, Clone)]
pub struct MediaPageAccumulator {
    cursor: i64,
    limit: usize,
    filter: MediaKindFilter,
    items: Vec<SourceMediaItem>,
    seen: HashSet<i64>,
    pub next_offset_id: i64,
    pub has_more: bool,
    batches: usize,
}

impl MediaPageAccumulator {
    pub fn new(offset_id: i64, limit: usize, filter: MediaKindFilter) -> Self {
        Self {
            cursor: offset_id,
            limit,
            filter,
            items: Vec::new(),
            seen: HashSet::new(),
            next_offset_id: 0,
            has_more: false,
            batches: 0,
        }
    }
    pub fn cursor(&self) -> i64 {
        self.cursor
    }
    pub fn items(&self) -> &[SourceMediaItem] {
        &self.items
    }

    pub fn ingest(&mut self, batch: &[PageBatchEntry], topic_id: i64) {
        self.batches += 1;
        self.has_more = !batch.is_empty();
        for entry in batch {
            if entry.msg_id <= 0 || (self.cursor > 0 && entry.msg_id >= self.cursor) {
                continue;
            }
            if self.next_offset_id == 0 || entry.msg_id < self.next_offset_id {
                self.next_offset_id = entry.msg_id;
            }
            if !self.seen.insert(entry.msg_id) {
                continue;
            }
            if let Some(item) = &entry.item {
                if (topic_id == 0 || item.topic_id == topic_id)
                    && matches_media_kind(item.kind, self.filter)
                    && self.items.len() < self.limit
                {
                    self.items.push(item.clone());
                }
            }
        }
    }

    pub fn should_continue(&self) -> bool {
        self.items.len() < self.limit
            && self.batches < 4
            && self.has_more
            && self.next_offset_id > 0
            && self.next_offset_id != self.cursor
    }

    pub fn advance(&mut self) {
        if self.next_offset_id > 0 {
            self.cursor = self.next_offset_id;
        }
    }

    pub fn finish(mut self) -> (Vec<SourceMediaItem>, i64, bool) {
        if self.items.len() >= self.limit {
            self.has_more = true;
        }
        if self.next_offset_id <= 0 || self.next_offset_id == self.cursor {
            self.has_more = false;
        }
        (self.items, self.next_offset_id, self.has_more)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(kind: SourcePeerKind, id: i64) -> SourceCandidate {
        SourceCandidate {
            kind,
            id,
            access_hash: 7,
            title: format!("source {id}"),
            username: String::new(),
            forum: false,
            protected: false,
            connected: false,
            generation: None,
        }
    }

    fn facts(msg_id: i64) -> SourceMessageFacts {
        SourceMessageFacts {
            msg_id,
            topic_id: 0,
            date: 1000 + msg_id,
            caption: "caption".into(),
            grouped_id: Some(44),
            noforwards: false,
            restricted: false,
            ttl_period: 0,
            media: Some(SourceMediaFacts {
                document_id: 500 + msg_id,
                size: 2048,
                name: format!("doc-{msg_id}.pdf"),
                mime_type: "application/pdf".into(),
                duration: 0,
                width: 0,
                height: 0,
                ttl_seconds: 0,
                native_photo: false,
                video: false,
                audio: false,
                paid: false,
            }),
        }
    }

    fn item(msg_id: i64) -> SourceMediaItem {
        media_item(
            SourcePeerKind::Channel,
            55,
            "publicname",
            false,
            false,
            &facts(msg_id),
        )
        .unwrap()
    }

    #[test]
    fn public_links_parse_and_reject_invalid_input() {
        assert_eq!(parse_public_channel("@publicname").unwrap(), "publicname");
        assert_eq!(parse_public_channel("publicname").unwrap(), "publicname");
        assert_eq!(
            parse_public_channel("t.me/publicname/123").unwrap(),
            "publicname"
        );
        assert_eq!(
            parse_public_channel("https://www.t.me/publicname").unwrap(),
            "publicname"
        );
        for bad in [
            "",
            "@abc",
            "t.me/+invitehash",
            "https://evil.example/publicname",
            "https://t.me/publicname/0",
            "public name",
        ] {
            assert_eq!(
                parse_public_channel(bad),
                Err(SourceError::InvalidPublicLink),
                "{bad}"
            );
        }
    }

    #[test]
    fn candidate_rules_exclude_drives_restricted_and_missing_hashes() {
        assert!(candidate_is_browsable(
            SourcePeerKind::Channel,
            3,
            9,
            false,
            false
        ));
        assert!(!candidate_is_browsable(
            SourcePeerKind::Channel,
            3,
            9,
            false,
            true
        ));
        assert!(!candidate_is_browsable(
            SourcePeerKind::Channel,
            3,
            0,
            false,
            false
        ));
        assert!(!candidate_is_browsable(
            SourcePeerKind::User,
            3,
            9,
            true,
            false
        ));
        assert!(candidate_is_browsable(
            SourcePeerKind::Group,
            3,
            0,
            false,
            false
        ));
        assert!(candidate_is_browsable(
            SourcePeerKind::Saved,
            3,
            0,
            false,
            false
        ));
    }

    #[test]
    fn store_connect_disconnect_and_persist_roundtrip() {
        let dir =
            std::env::temp_dir().join(format!("tdrive-sources-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sources.json");
        let mut store = SourcesStore::default();
        let conn = store.connect(candidate(SourcePeerKind::Channel, 10), false);
        assert_eq!(conn.kind, SourcePeerKind::Channel);
        assert_eq!(
            store
                .connect(candidate(SourcePeerKind::Channel, 10), false)
                .generation,
            conn.generation
        );
        store.save(&path).unwrap();
        let mut loaded = SourcesStore::load(&path);
        assert_eq!(loaded.connections.len(), 1);
        assert_eq!(
            loaded
                .connection(SourcePeerKind::Channel, 10)
                .unwrap()
                .generation,
            conn.generation
        );
        assert!(
            loaded
                .disconnect(SourcePeerKind::Channel, 10, "stale")
                .is_err()
        );
        assert!(
            loaded
                .disconnect(SourcePeerKind::Channel, 10, &conn.generation)
                .unwrap()
        );
        assert!(loaded.connection(SourcePeerKind::Channel, 10).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn groups_validate_and_move_sources() {
        let mut store = SourcesStore::default();
        let conn = store.connect(candidate(SourcePeerKind::Supergroup, 20), false);
        let org = store.save_group(None, "  Videos  ").unwrap();
        let group = org.groups[0].clone();
        assert_eq!(group.name, "Videos");
        assert_eq!(
            store.save_group(None, "videos"),
            Err(SourceError::GroupNameInUse)
        );
        assert_eq!(
            store.save_group(None, ""),
            Err(SourceError::InvalidGroupName)
        );
        let org = store
            .move_to_group(conn.kind, conn.id, &conn.generation, Some(&group.id))
            .unwrap();
        assert_eq!(org.assignments.len(), 1);
        assert_eq!(org.assignments[0].generation, conn.generation);
        let org = store
            .move_to_group(conn.kind, conn.id, &conn.generation, None)
            .unwrap();
        assert!(org.assignments.is_empty());
        assert_eq!(
            store.delete_group("missing"),
            Err(SourceError::GroupMissing)
        );
    }

    #[test]
    fn media_items_carry_metadata_and_copy_identity() {
        let got = item(9);
        assert_eq!(got.kind, SourceMediaKind::Document);
        assert_eq!(got.name, "doc-9.pdf");
        assert_eq!(got.size, 2048);
        assert_eq!(got.grouped_id, Some(44));
        assert!(got.streamable);
        assert_eq!(got.copy_identity.len(), 64);
        assert_eq!(got.telegram_url, "https://t.me/publicname/9");
    }

    #[test]
    fn copy_rules_reject_protected_expiring_native_photo_and_tdx() {
        let mut f = facts(1);
        assert!(copy_allowed(false, &f).is_ok());
        assert_eq!(copy_allowed(true, &f), Err(SourceError::CopyNotAllowed));
        f.noforwards = true;
        assert_eq!(copy_allowed(false, &f), Err(SourceError::CopyNotAllowed));
        f.noforwards = false;
        f.media.as_mut().unwrap().ttl_seconds = 5;
        assert_eq!(copy_allowed(false, &f), Err(SourceError::CopyNotAllowed));
        f.media.as_mut().unwrap().ttl_seconds = 0;
        f.media.as_mut().unwrap().native_photo = true;
        assert_eq!(copy_allowed(false, &f), Err(SourceError::CopyNotAllowed));
        f.media.as_mut().unwrap().native_photo = false;
        f.caption = "TDX1|fcommit".into();
        assert_eq!(copy_allowed(false, &f), Err(SourceError::CopyNotAllowed));
    }

    #[test]
    fn encrypted_download_copy_allows_native_photos_but_not_protected_media() {
        let mut f = facts(1);
        f.media.as_mut().unwrap().native_photo = true;
        assert!(download_copy_allowed(false, &f).is_ok());
        assert_eq!(
            download_copy_allowed(true, &f),
            Err(SourceError::CopyNotAllowed)
        );
        let got = media_item(SourcePeerKind::Channel, 55, "publicname", false, false, &f)
            .expect("native photo is browsable");
        assert_eq!(got.copy_identity.len(), 64);
    }

    #[test]
    fn media_kind_filter_accepts_plural_ui_names() {
        assert_eq!(
            parse_media_kind_filter("images"),
            Some(MediaKindFilter::Image)
        );
        assert_eq!(
            parse_media_kind_filter("videos"),
            Some(MediaKindFilter::Video)
        );
        assert_eq!(
            parse_media_kind_filter("audio"),
            Some(MediaKindFilter::Audio)
        );
        assert_eq!(
            parse_media_kind_filter("documents"),
            Some(MediaKindFilter::Document)
        );
        assert_eq!(parse_media_kind_filter("bad"), None);
        assert!(validate_page_request(0, 50, "", "all").is_ok());
        assert!(validate_page_request(-1, 50, "", "all").is_err());
        assert!(validate_page_request(0, 0, "", "all").is_err());
    }

    #[test]
    fn pagination_skips_non_media_dedups_and_advances() {
        let mut acc = MediaPageAccumulator::new(0, 2, MediaKindFilter::All);
        let batch = vec![
            PageBatchEntry {
                msg_id: 30,
                item: None,
            },
            PageBatchEntry {
                msg_id: 29,
                item: Some(item(29)),
            },
            PageBatchEntry {
                msg_id: 29,
                item: Some(item(29)),
            },
            PageBatchEntry {
                msg_id: 28,
                item: Some(item(28)),
            },
        ];
        acc.ingest(&batch, 0);
        assert_eq!(acc.items().len(), 2);
        assert_eq!(acc.next_offset_id, 28);
        assert!(!acc.should_continue());
        let (items, next, more) = acc.finish();
        assert_eq!(items.len(), 2);
        assert_eq!(next, 28);
        assert!(more);
    }

    #[test]
    fn pagination_empty_batch_is_exhausted() {
        let mut acc = MediaPageAccumulator::new(0, 2, MediaKindFilter::All);
        acc.ingest(&[], 0);
        let (items, next, more) = acc.finish();
        assert!(items.is_empty());
        assert_eq!(next, 0);
        assert!(!more);
    }
}
