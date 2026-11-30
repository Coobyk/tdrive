//! Telegram media-source network adapter.
//!
//! All durable decisions and pure filtering live in `crate::sources`; this
//! module only converts dialogs/messages/forum topics between grammers TL and
//! those network-independent facts, then emits worker events.

use super::*;
use crate::sources as srcs;
use grammers_client::media::Document as MediaDocument;
use grammers_client::tl;

fn unpack_messages(res: tl::enums::messages::Messages) -> Vec<tl::enums::Message> {
    match res {
        tl::enums::messages::Messages::Messages(m) => m.messages,
        tl::enums::messages::Messages::Slice(m) => m.messages,
        tl::enums::messages::Messages::ChannelMessages(m) => m.messages,
        tl::enums::messages::Messages::NotModified(_) => Vec::new(),
    }
}

fn input_id(msg_id: i64) -> tl::enums::InputMessage {
    tl::types::InputMessageId { id: msg_id as i32 }.into()
}

fn input_message_id(msg_id: i64) -> tl::enums::InputMessage {
    input_id(msg_id)
}

fn peer_ref(conn: &srcs::SourceConnection) -> PeerRef {
    let id = match conn.kind {
        srcs::SourcePeerKind::Saved => PeerId::self_user(),
        srcs::SourcePeerKind::User | srcs::SourcePeerKind::Bot => PeerId::user_unchecked(conn.id),
        srcs::SourcePeerKind::Group => PeerId::chat_unchecked(conn.id),
        srcs::SourcePeerKind::Supergroup | srcs::SourcePeerKind::Channel => {
            PeerId::channel_unchecked(conn.id)
        }
    };
    PeerRef {
        id,
        auth: PeerAuth::from_hash(conn.access_hash),
    }
}

fn photo_facts(photo: &tl::types::Photo, ttl: Option<i32>) -> srcs::SourceMediaFacts {
    let mut size = 0i64;
    let (mut width, mut height) = (0, 0);
    for item in &photo.sizes {
        let (s, w, h) = match item {
            tl::enums::PhotoSize::Size(x) => (x.size as i64, x.w, x.h),
            tl::enums::PhotoSize::Progressive(x) => {
                (x.sizes.iter().copied().max().unwrap_or(0) as i64, x.w, x.h)
            }
            tl::enums::PhotoSize::PhotoCachedSize(x) => (x.bytes.len() as i64, x.w, x.h),
            _ => (0, 0, 0),
        };
        if s >= size {
            size = s;
            width = w;
            height = h;
        }
    }
    srcs::SourceMediaFacts {
        document_id: photo.id,
        size,
        mime_type: "image/jpeg".into(),
        width,
        height,
        ttl_seconds: ttl.unwrap_or(0) as i64,
        native_photo: true,
        ..Default::default()
    }
}

fn document_facts(
    doc: &tl::types::Document,
    ttl: Option<i32>,
    video_hint: bool,
    voice_hint: bool,
) -> srcs::SourceMediaFacts {
    let mut facts = srcs::SourceMediaFacts {
        document_id: doc.id,
        size: doc.size,
        mime_type: doc.mime_type.clone(),
        ttl_seconds: ttl.unwrap_or(0) as i64,
        video: video_hint,
        audio: voice_hint,
        ..Default::default()
    };
    for attr in &doc.attributes {
        match attr {
            tl::enums::DocumentAttribute::Filename(x) => facts.name = x.file_name.clone(),
            tl::enums::DocumentAttribute::Video(x) => {
                facts.video = true;
                facts.duration = x.duration.round() as i64;
                facts.width = x.w;
                facts.height = x.h;
            }
            tl::enums::DocumentAttribute::Audio(x) => {
                facts.audio = true;
                facts.duration = x.duration as i64;
                if facts.name.is_empty() {
                    facts.name = match (&x.title, &x.performer) {
                        (Some(title), Some(performer)) if !performer.is_empty() => {
                            format!("{performer} - {title}")
                        }
                        (Some(title), _) => title.clone(),
                        _ => String::new(),
                    };
                }
            }
            tl::enums::DocumentAttribute::ImageSize(x) => {
                facts.width = x.w;
                facts.height = x.h;
            }
            _ => {}
        }
    }
    facts
}

fn facts_from_raw(raw: &tl::enums::Message) -> Option<srcs::SourceMessageFacts> {
    let tl::enums::Message::Message(m) = raw else {
        return None;
    };
    let topic_id = match &m.reply_to {
        Some(tl::enums::MessageReplyHeader::Header(h)) if h.forum_topic => {
            h.reply_to_top_id.or(h.reply_to_msg_id).unwrap_or(0) as i64
        }
        _ => 0,
    };
    let media = match m.media.as_ref()? {
        tl::enums::MessageMedia::Photo(x) => match x.photo.as_ref()? {
            tl::enums::Photo::Photo(photo) => photo_facts(photo, x.ttl_seconds),
            tl::enums::Photo::Empty(_) => return None,
        },
        tl::enums::MessageMedia::Document(x) => match x.document.as_ref()? {
            tl::enums::Document::Document(doc) => {
                document_facts(doc, x.ttl_seconds, x.video, x.voice)
            }
            tl::enums::Document::Empty(_) => return None,
        },
        tl::enums::MessageMedia::PaidMedia(_) => srcs::SourceMediaFacts {
            document_id: 1,
            size: 1,
            paid: true,
            ..Default::default()
        },
        _ => return None,
    };
    Some(srcs::SourceMessageFacts {
        msg_id: m.id as i64,
        topic_id,
        date: m.date as i64,
        caption: m.message.clone(),
        grouped_id: m.grouped_id,
        noforwards: m.noforwards,
        restricted: m.restriction_reason.as_ref().is_some_and(|r| !r.is_empty()),
        ttl_period: m.ttl_period.unwrap_or(0) as i64,
        media: Some(media),
    })
}

fn item_for(
    conn: &srcs::SourceConnection,
    raw: &tl::enums::Message,
) -> Option<srcs::SourceMediaItem> {
    let facts = facts_from_raw(raw)?;
    srcs::media_item(
        conn.kind,
        conn.id,
        &conn.username,
        conn.protected,
        conn.forum,
        &facts,
    )
}

fn raw_media_filter(filter: srcs::MediaKindFilter) -> tl::enums::MessagesFilter {
    // Telegram exposes only one filter per search. Audio is split across voice
    // and music, and documents must include mixed document subtypes, so Empty
    // plus client-side canonical filtering is the correct general behavior.
    match filter {
        srcs::MediaKindFilter::Image => tl::enums::MessagesFilter::InputMessagesFilterPhotos,
        srcs::MediaKindFilter::Video => tl::enums::MessagesFilter::InputMessagesFilterVideo,
        _ => tl::enums::MessagesFilter::InputMessagesFilterEmpty,
    }
}

async fn fetch_history(
    client: &Client,
    conn: &srcs::SourceConnection,
    topic_id: i64,
    query: &str,
    offset_id: i64,
    filter: srcs::MediaKindFilter,
) -> Result<Vec<tl::enums::Message>> {
    let input_peer: tl::enums::InputPeer = peer_ref(conn).into();
    let offset = offset_id as i32;
    let res = if !query.is_empty() {
        client
            .invoke(&tl::functions::messages::Search {
                peer: input_peer,
                q: query.to_string(),
                from_id: None,
                saved_peer_id: None,
                saved_reaction: None,
                top_msg_id: (topic_id > 0).then_some(topic_id as i32),
                filter: raw_media_filter(filter),
                min_date: 0,
                max_date: 0,
                offset_id: offset,
                add_offset: 0,
                limit: srcs::MAX_PAGE_LIMIT as i32,
                max_id: 0,
                min_id: 0,
                hash: 0,
            })
            .await?
    } else if topic_id > 0 {
        client
            .invoke(&tl::functions::messages::GetReplies {
                peer: input_peer,
                msg_id: topic_id as i32,
                offset_id: offset,
                offset_date: 0,
                add_offset: 0,
                limit: srcs::MAX_PAGE_LIMIT as i32,
                max_id: 0,
                min_id: 0,
                hash: 0,
            })
            .await?
    } else {
        client
            .invoke(&tl::functions::messages::GetHistory {
                peer: input_peer,
                offset_id: offset,
                offset_date: 0,
                add_offset: 0,
                limit: srcs::MAX_PAGE_LIMIT as i32,
                max_id: 0,
                min_id: 0,
                hash: 0,
            })
            .await?
    };
    Ok(unpack_messages(res))
}

async fn fetch_exact_message(
    client: &Client,
    conn: &srcs::SourceConnection,
    msg_id: i64,
) -> Result<Option<tl::enums::Message>> {
    let id = vec![input_message_id(msg_id)];
    let res = if conn.kind.is_channel_like() {
        let channel: tl::enums::InputChannel = peer_ref(conn).into();
        client
            .invoke(&tl::functions::channels::GetMessages { channel, id })
            .await?
    } else {
        client
            .invoke(&tl::functions::messages::GetMessages { id })
            .await?
    };
    Ok(unpack_messages(res)
        .into_iter()
        .find(|m| matches!(m, tl::enums::Message::Message(mm) if mm.id as i64 == msg_id)))
}

impl Worker {
    fn source_conn(
        &self,
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: &str,
    ) -> Result<srcs::SourceConnection> {
        let conn = self
            .sources
            .connection(kind, id)
            .cloned()
            .ok_or(srcs::SourceError::NotConnected)?;
        if generation != conn.generation {
            return Err(srcs::SourceError::NotConnected.into());
        }
        Ok(conn)
    }

    fn save_sources(&self) -> Result<()> {
        self.sources.save(&config::sources_path()?)
    }

    pub(super) async fn source_candidates(&mut self) -> Result<()> {
        let client = self.client()?.clone();
        let connected = self.sources.connected_map();
        let mut out = Vec::new();
        // Saved Messages is not guaranteed to appear in the dialog list on a
        // fresh account, but it is always a valid source. Synthesize it from
        // the self user instead of depending on dialog ordering/pinning.
        let me = client.get_me().await?;
        let saved_id = me.id().bare_id_unchecked();
        let saved_existing = connected.get(&srcs::SourceKey {
            kind: srcs::SourcePeerKind::Saved,
            id: saved_id,
        });
        let saved = srcs::SourceCandidate {
            kind: srcs::SourcePeerKind::Saved,
            id: saved_id,
            access_hash: 0,
            title: "Saved Messages".into(),
            username: me.username().unwrap_or("").to_string(),
            forum: false,
            protected: false,
            connected: saved_existing.is_some(),
            generation: saved_existing.map(|c| c.generation.clone()),
        };
        self.source_candidates_cache
            .insert((srcs::SourcePeerKind::Saved, saved_id), saved.clone());
        out.push(saved);

        let mut dialogs = client.iter_dialogs();
        while let Some(dialog) = dialogs.next().await? {
            if out.len() >= srcs::MAX_DIALOG_CANDIDATES {
                break;
            }
            let Ok(Some(pref)) = dialog.peer().to_ref().await else {
                continue;
            };
            let (kind, title, username, forum, protected, restricted) = match dialog.peer() {
                Peer::User(user) => {
                    let tl::enums::User::User(raw) = &user.raw else {
                        continue;
                    };
                    if raw.deleted || raw.is_self {
                        continue;
                    }
                    let kind = if raw.is_self {
                        srcs::SourcePeerKind::Saved
                    } else if raw.bot {
                        srcs::SourcePeerKind::Bot
                    } else {
                        srcs::SourcePeerKind::User
                    };
                    (
                        kind,
                        user.full_name(),
                        user.username().unwrap_or("").to_string(),
                        false,
                        false,
                        raw.restricted,
                    )
                }
                Peer::Group(group) => {
                    let (kind, forum, protected, restricted, left) = match &group.raw {
                        tl::enums::Chat::Chat(_) | tl::enums::Chat::Forbidden(_) => {
                            (srcs::SourcePeerKind::Group, false, false, false, false)
                        }
                        tl::enums::Chat::Channel(c) => (
                            srcs::SourcePeerKind::Supergroup,
                            c.forum,
                            c.noforwards,
                            c.restricted,
                            c.left,
                        ),
                        tl::enums::Chat::ChannelForbidden(_) => {
                            (srcs::SourcePeerKind::Supergroup, false, false, true, false)
                        }
                        _ => continue,
                    };
                    if left {
                        continue;
                    }
                    (
                        kind,
                        group.title().unwrap_or("").to_string(),
                        group.username().unwrap_or("").to_string(),
                        forum,
                        protected,
                        restricted,
                    )
                }
                Peer::Channel(channel) => {
                    let raw = &channel.raw;
                    if raw.left {
                        continue;
                    }
                    (
                        srcs::SourcePeerKind::Channel,
                        channel.title().to_string(),
                        channel.username().unwrap_or("").to_string(),
                        raw.forum,
                        raw.noforwards,
                        raw.restricted,
                    )
                }
                Peer::Community(_) => continue,
            };
            let id = if kind == srcs::SourcePeerKind::Saved {
                // Stable account-scoped key; PeerId::self_user is a sentinel,
                // not a Telegram id.
                self.actor_id.max(1)
            } else {
                pref.id.bare_id_unchecked()
            };
            let access_hash = if kind == srcs::SourcePeerKind::Saved {
                0
            } else {
                pref.auth.hash()
            };
            let is_drive = self.is_known_drive(id);
            if !srcs::candidate_is_browsable(kind, id, access_hash, restricted, is_drive) {
                continue;
            }
            let existing = connected.get(&srcs::SourceKey { kind, id });
            let candidate = srcs::SourceCandidate {
                kind,
                id,
                access_hash,
                title,
                username,
                forum,
                protected,
                connected: existing.is_some(),
                generation: existing.map(|c| c.generation.clone()),
            };
            self.source_candidates_cache
                .insert((kind, id), candidate.clone());
            out.push(candidate);
        }
        out.sort_by(|a, b| {
            a.title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then(a.kind.cmp(&b.kind))
                .then(a.id.cmp(&b.id))
        });
        self.emit(Event::SourceCandidates(out));
        Ok(())
    }

    pub(super) fn sources_list(&mut self) -> Result<()> {
        self.emit(Event::SourcesList {
            sources: self.sources.connections.clone(),
            organization: self.sources.organization(),
        });
        Ok(())
    }

    pub(super) async fn source_connect(
        &mut self,
        kind: srcs::SourcePeerKind,
        id: i64,
        access_hash: i64,
    ) -> Result<()> {
        let key = (kind, id);
        let mut candidate = self
            .source_candidates_cache
            .get(&key)
            .cloned()
            .ok_or(srcs::SourceError::Unavailable)?;
        if candidate.access_hash == 0 && access_hash != 0 {
            candidate.access_hash = access_hash;
        }
        let conn = self.sources.connect(candidate, false);
        self.save_sources()?;
        self.emit(Event::SourceConnected(conn));
        Ok(())
    }

    pub(super) async fn source_connect_public(&mut self, input: String) -> Result<()> {
        let username = srcs::parse_public_channel(&input)?;
        let Some(peer) = self.client()?.resolve_username(&username).await? else {
            return Err(srcs::SourceError::PublicChannelUnavailable.into());
        };
        let Peer::Channel(channel) = peer else {
            return Err(srcs::SourceError::PublicChannelUnavailable.into());
        };
        let raw = &channel.raw;
        let Some(pref) = channel
            .to_ref()
            .await
            .map_err(|e| anyhow!("resolve channel reference: {e}"))?
        else {
            return Err(srcs::SourceError::PublicChannelUnavailable.into());
        };
        let candidate = srcs::SourceCandidate {
            kind: srcs::SourcePeerKind::Channel,
            id: pref.id.bare_id_unchecked(),
            access_hash: pref.auth.hash(),
            title: channel.title().to_string(),
            username: channel.username().unwrap_or(&username).to_string(),
            forum: raw.forum,
            protected: raw.noforwards,
            connected: false,
            generation: None,
        };
        let conn = self.sources.connect(candidate, true);
        self.save_sources()?;
        self.emit(Event::SourceConnected(conn));
        Ok(())
    }

    pub(super) fn source_disconnect(
        &mut self,
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
    ) -> Result<()> {
        let conn = self.source_conn(kind, id, &generation)?;
        self.sources.disconnect(kind, id, &generation)?;
        stream::close_source_sessions(peer_ref(&conn));
        self.save_sources()?;
        self.emit(Event::SourceDisconnected {
            peer_kind: kind,
            peer_id: id,
            generation,
        });
        Ok(())
    }

    pub(super) fn source_group_save(
        &mut self,
        group_id: Option<String>,
        name: String,
    ) -> Result<()> {
        let organization = self.sources.save_group(group_id.as_deref(), &name)?;
        self.save_sources()?;
        self.emit(Event::SourceOrganization(organization));
        Ok(())
    }

    pub(super) fn source_group_delete(&mut self, group_id: String) -> Result<()> {
        let organization = self.sources.delete_group(&group_id)?;
        self.save_sources()?;
        self.emit(Event::SourceOrganization(organization));
        Ok(())
    }

    pub(super) fn source_move_group(
        &mut self,
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        group_id: Option<String>,
    ) -> Result<()> {
        let organization =
            self.sources
                .move_to_group(kind, id, &generation, group_id.as_deref())?;
        self.save_sources()?;
        self.emit(Event::SourceOrganization(organization));
        Ok(())
    }

    pub(super) async fn source_browse(
        &mut self,
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        offset_id: i64,
        limit: usize,
        media_kind: String,
        query: String,
        topic_id: i64,
    ) -> Result<()> {
        let (filter, query) = srcs::validate_page_request(offset_id, limit, &query, &media_kind)?;
        let conn = self.source_conn(kind, id, &generation)?;
        if topic_id != 0 && !conn.forum {
            return Err(srcs::SourceError::NotForum.into());
        }
        let client = self.client()?.clone();
        let mut acc = srcs::MediaPageAccumulator::new(offset_id, limit, filter);
        loop {
            let raw = fetch_history(&client, &conn, topic_id, &query, acc.cursor(), filter).await?;
            let entries: Vec<srcs::PageBatchEntry> = raw
                .iter()
                .map(|m| {
                    let msg_id = match m {
                        tl::enums::Message::Message(mm) => mm.id as i64,
                        tl::enums::Message::Service(mm) => mm.id as i64,
                        tl::enums::Message::Empty(empty) => empty.id as i64,
                    };
                    srcs::PageBatchEntry {
                        msg_id,
                        item: item_for(&conn, m),
                    }
                })
                .collect();
            acc.ingest(&entries, topic_id);
            if !acc.should_continue() {
                break;
            }
            acc.advance();
        }
        let (items, next_offset_id, has_more) = acc.finish();
        self.emit(Event::SourceMediaPage(srcs::SourceMediaPage {
            peer_kind: kind,
            peer_id: id,
            generation,
            items,
            forum: conn.forum,
            topic_id,
            topics: Vec::new(),
            next_offset_id,
            has_more,
        }));
        Ok(())
    }

    pub(super) async fn source_topics(
        &mut self,
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        query: String,
        offset_date: i64,
        offset_id: i64,
        offset_topic: i64,
        limit: usize,
    ) -> Result<()> {
        if limit == 0
            || limit > srcs::MAX_PAGE_LIMIT
            || query.chars().count() > srcs::MAX_TOPIC_SEARCH_CHARS
            || offset_id < 0
            || offset_topic < 0
        {
            return Err(srcs::SourceError::InvalidPage.into());
        }
        let conn = self.source_conn(kind, id, &generation)?;
        if !conn.forum {
            return Err(srcs::SourceError::NotForum.into());
        }
        let input_peer: tl::enums::InputPeer = peer_ref(&conn).into();
        let res = self
            .client()?
            .invoke(&tl::functions::messages::GetForumTopics {
                peer: input_peer,
                q: (!query.trim().is_empty()).then(|| query.trim().to_string()),
                offset_date: offset_date as i32,
                offset_id: offset_id as i32,
                offset_topic: offset_topic as i32,
                // Ask for one extra row where the API limit permits it; the
                // total count alone cannot distinguish an exact final page.
                limit: (limit + 1).min(srcs::MAX_PAGE_LIMIT) as i32,
            })
            .await?;
        let tl::enums::messages::ForumTopics::Topics(page) = res;
        let mut entries = Vec::new();
        for topic in page.topics {
            let tl::enums::ForumTopic::Topic(t) = topic else {
                continue;
            };
            entries.push((
                srcs::SourceForumTopic {
                    id: t.id as i64,
                    title: t.title,
                    icon_color: t.icon_color,
                    icon_emoji_id: t.icon_emoji_id.map(|x| x.to_string()).unwrap_or_default(),
                    closed: t.closed,
                    hidden: t.hidden,
                },
                t.date,
                t.top_message,
            ));
        }
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let (last_topic, last_date, last_msg) = entries
            .last()
            .map(|(t, date, msg)| (t.id, *date, *msg))
            .unwrap_or((0, 0, 0));
        let topics = entries.into_iter().map(|(t, _, _)| t).collect();
        self.emit(Event::SourceTopicPage(srcs::SourceTopicPage {
            peer_kind: kind,
            peer_id: id,
            generation,
            forum: true,
            topics,
            next_offset_date: last_date as i64,
            next_offset_id: last_msg as i64,
            next_offset_topic: last_topic as i64,
            has_more,
        }));
        Ok(())
    }

    pub(super) async fn source_stream(
        &mut self,
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        msg_id: i64,
    ) -> Result<()> {
        let conn = self.source_conn(kind, id, &generation)?;
        let raw = fetch_exact_message(self.client()?, &conn, msg_id)
            .await?
            .ok_or(srcs::SourceError::Unavailable)?;
        let item = item_for(&conn, &raw).ok_or(srcs::SourceError::Unavailable)?;
        if !item.streamable {
            anyhow::bail!("Telegram does not allow this media to be streamed");
        }
        stream::ensure_server(self.remote()?).await?;
        let url = stream::open(stream::Session::new_source(
            item.size,
            item.name,
            item.mime_type,
            peer_ref(&conn),
            msg_id,
            conn.id,
            item.date,
        ))?;
        self.emit(Event::SourceStreamUrl { url, msg_id });
        Ok(())
    }

    /// Queue the encrypted source-copy pipeline. The first half streams the
    /// source media to transfer-owned staging; the second half is an ordinary
    /// journaled upload job, so chunk receipts, pause/resume, crash recovery,
    /// encryption, multipart publication, and renditions are exactly those of
    /// user-initiated uploads.
    pub(super) async fn source_save_encrypted(
        &mut self,
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        msg_id: i64,
        parent: String,
        identity: String,
    ) -> Result<()> {
        let conn = self.source_conn(kind, id, &generation)?;
        let raw = fetch_exact_message(self.client()?, &conn, msg_id)
            .await?
            .ok_or(srcs::SourceError::CopyChanged)?;
        let facts = facts_from_raw(&raw).ok_or(srcs::SourceError::CopyNotAllowed)?;
        srcs::download_copy_allowed(conn.protected, &facts)?;
        let media = facts.media.clone().unwrap_or_default();
        let actual = srcs::copy_identity(kind, id, msg_id, media.document_id, media.size);
        if actual != identity {
            return Err(srcs::SourceError::CopyChanged.into());
        }
        if self.master_key.lock().unwrap().is_none() {
            anyhow::bail!("unlock the vault before making an encrypted copy");
        }
        if media.size > LARGE_FILE_MAX_BYTES {
            anyhow::bail!("file exceeds the maximum upload size");
        }
        let stored_size = crypto::ciphertext_size(media.size as u64) as i64;
        if stored_size > MAX_PART_BYTES {
            let part_count = (stored_size + MAX_PART_BYTES - 1) / MAX_PART_BYTES;
            if part_count as usize > MAX_PARTS {
                anyhow::bail!("file would exceed the {MAX_PARTS} part limit");
            }
        }

        let name = srcs::fallback_media_name(&media);
        let name = self.unique_remote_name(&parent, &name);
        let key = uuid::Uuid::new_v4().to_string();
        let transfer_id = upload_transfer_id(&key);
        let label = format!("Encrypted copy: {name}");
        self.spawn_cancellable(&transfer_id, &label, move |ctx| async move {
            Self::run_source_save_encrypted_task(
                &ctx,
                conn,
                msg_id,
                parent,
                name,
                key,
                media.size,
            )
            .await
        })
    }

    async fn run_source_save_encrypted_task(
        ctx: &TransferCtx,
        conn: srcs::SourceConnection,
        msg_id: i64,
        parent: String,
        name: String,
        key: String,
        plaintext_size: i64,
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt;

        let transfer_id = upload_transfer_id(&key);
        ctx.update(
            &transfer_id,
            &format!("Downloading encrypted copy: {name}"),
            0,
            plaintext_size,
            TransferState::Active,
        );

        let client = ctx.remote.client.clone();
        let source_peer = peer_ref(&conn);
        let messages = client
            .get_messages_by_id(source_peer, &[msg_id as i32])
            .await?;
        let media = messages
            .into_iter()
            .flatten()
            .next()
            .and_then(|m| m.media())
            .ok_or(srcs::SourceError::Unavailable)?;
        let telegram_size = media_size(&media) as i64;
        if telegram_size != plaintext_size {
            return Err(srcs::SourceError::CopyChanged.into());
        }

        let staging_dir = config::staging_dir().unwrap_or_else(|_| std::env::temp_dir());
        std::fs::create_dir_all(&staging_dir)?;
        let staging_final = staging_dir.join(format!("tdrive-source-{key}.plain"));
        let staging_part = staging_dir.join(format!("tdrive-source-{key}.download"));
        let _ = std::fs::remove_file(&staging_part);
        let download_result = async {
            let mut out = tokio::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&staging_part)
                .await?;
            let mut written = 0i64;
            let mut download = client.iter_download(&media).chunk_size(crate::remote::BODY_CHUNK);
            while let Some(chunk) = download.next().await? {
                if ctx.token.is_cancelled() {
                    anyhow::bail!("encrypted source copy cancelled");
                }
                out.write_all(&chunk).await?;
                written += chunk.len() as i64;
                ctx.update(
                    &transfer_id,
                    &format!("Downloading encrypted copy: {name}"),
                    written,
                    plaintext_size,
                    TransferState::Active,
                );
            }
            out.sync_data().await?;
            drop(out);
            if written != plaintext_size {
                anyhow::bail!(
                    "source media length changed while downloading ({written} != {plaintext_size})"
                );
            }
            tokio::fs::rename(&staging_part, &staging_final).await?;
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if download_result.is_err() {
            let _ = std::fs::remove_file(&staging_part);
        }
        download_result?;

        let stored_size = crypto::ciphertext_size(plaintext_size as u64) as i64;
        let multipart = stored_size > MAX_PART_BYTES;
        let parts = if multipart {
            let part_count = (stored_size + MAX_PART_BYTES - 1) / MAX_PART_BYTES;
            (0..part_count as usize)
                .map(|i| {
                    let start = i as i64 * MAX_PART_BYTES;
                    PartReceipt {
                        index: i as i32,
                        msg_id: None,
                        size: (stored_size - start).min(MAX_PART_BYTES),
                        session: None,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let (source_size, source_mtime_secs, source_mtime_nanos) =
            crate::journal::source_identity(&staging_final);
        let job = UploadJob {
            upload_uuid: key.clone(),
            channel_id: ctx.peer.id.bare_id_unchecked(),
            local_path: staging_final.clone(),
            source_path: staging_final.clone(),
            name: name.clone(),
            parent: parent.clone(),
            stored_size,
            plaintext_size,
            source_size,
            source_mtime_secs,
            source_mtime_nanos,
            encrypted: true,
            enc_salt_b64: String::new(),
            enc_header_b64: String::new(),
            paused: false,
            batch_id: String::new(),
            transient_source: true,
            parts,
            single_session: None,
            manifest_msg_id: None,
            started_at: ops::unix_now(),
        };
        ctx.journal(Command::UploadJobStarted { job: job.clone() });
        let result = if job.is_multipart() {
            Self::run_upload_task(ctx, job).await
        } else {
            Self::run_single_upload_task(ctx, job).await
        };
        if result.is_ok() {
            let file_id = ctx
                .remote
                .namespace()
                .files
                .values()
                .find(|f| f.parent == parent && f.name == name)
                .map(|f| f.id.clone())
                .unwrap_or_default();
            ctx.emit(Event::SourceSaveDone {
                file_id,
                path: format!("{}/{}", parent.trim_end_matches('/'), name),
            });
        }
        result
    }

    pub(super) async fn source_save(
        &mut self,
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        msg_id: i64,
        parent: String,
        identity: String,
    ) -> Result<()> {
        let conn = self.source_conn(kind, id, &generation)?;
        let raw = fetch_exact_message(self.client()?, &conn, msg_id)
            .await?
            .ok_or(srcs::SourceError::CopyChanged)?;
        let facts = facts_from_raw(&raw).ok_or(srcs::SourceError::CopyNotAllowed)?;
        srcs::copy_allowed(conn.protected, &facts)?;
        let media = facts.media.clone().unwrap_or_default();
        let actual = srcs::copy_identity(kind, id, msg_id, media.document_id, media.size);
        if actual != identity {
            return Err(srcs::SourceError::CopyChanged.into());
        }
        let tl::enums::Message::Message(raw_msg) = &raw else {
            return Err(srcs::SourceError::CopyChanged.into());
        };
        let Some(tl::enums::MessageMedia::Document(media_doc)) = raw_msg.media.clone() else {
            return Err(srcs::SourceError::CopyNotAllowed.into());
        };
        let document = MediaDocument::from_raw_media(media_doc);
        if !matches!(
            document.raw.document,
            Some(tl::enums::Document::Document(_))
        ) {
            return Err(srcs::SourceError::CopyNotAllowed.into());
        }
        let drive_peer = self.channel()?;
        let sent_msg_id = self
            .remote()?
            .send_media_op(drive_peer, document.to_raw_input_media().into(), "")
            .await?;
        if sent_msg_id <= 0 {
            anyhow::bail!("copy send outcome unknown");
        }
        let name = srcs::fallback_media_name(&media);
        let name = self.unique_remote_name(&parent, &name);
        let op = ops::file_commit(
            &parent,
            name.clone(),
            media.size,
            false,
            media.size,
            sent_msg_id,
        );
        self.send_and_project(&op).await?;
        let file_id = self
            .namespace
            .files
            .values()
            .find(|f| f.parent == parent && f.name == name)
            .map(|f| f.id.clone())
            .unwrap_or_default();
        self.emit(Event::SourceSaveDone {
            file_id,
            path: format!("{}/{}", parent.trim_end_matches('/'), name),
        });
        Ok(())
    }
}
