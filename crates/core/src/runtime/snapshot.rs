//! Instantánea para la UI: el documento más el estado de ejecución (destinos, procesos, estado
//! de cada objeto según el motor), con una revisión que solo sube cuando algo cambia.

use std::sync::Arc;
use std::time::Instant;

use tomate_protocol::engine::{self as proto, DestinationState, ObjectRef, ObjectState};

use super::Core;
use crate::client::{
    DestState, Destination, ProcessState, Scene, SceneItem, Snapshot, Source, Twitch,
};
use crate::model::{Document, SourceDoc, is_twitch_url};

impl Core {
    /// Actualiza `live_since` y la instantánea; sube la revisión solo si algo cambió.
    pub(super) fn refresh(&mut self) -> Arc<Snapshot> {
        let live = self.model.is_live() || !self.starting.is_empty();
        if !live {
            self.live_since = None;
        } else if self.live_since.is_none() {
            self.live_since = Some(Instant::now());
        }
        let mut s = self.build_snapshot();
        s.rev = self.last.rev;
        if s != *self.last {
            s.rev += 1;
            self.last = Arc::new(s);
        }
        self.last.clone()
    }

    pub(super) fn build_snapshot(&self) -> Snapshot {
        let doc = &self.doc;
        Snapshot {
            rev: 0,
            canvas: doc.settings.canvas,
            program: doc.collection.program.clone(),
            sources: doc
                .collection
                .sources
                .iter()
                .map(|s| self.client_source(s))
                .collect(),
            scenes: doc
                .collection
                .scenes
                .iter()
                .map(|sc| Scene {
                    id: sc.id.clone(),
                    name: sc.name.clone(),
                    items: sc
                        .items
                        .iter()
                        .map(|i| SceneItem {
                            source: i.source.clone(),
                            rect: i.rect,
                            visible: i.visible,
                        })
                        .collect(),
                })
                .collect(),
            profiles: doc.profiles.profiles.clone(),
            destinations: doc
                .profiles
                .destinations
                .iter()
                .map(|d| {
                    let starting = self.starting.contains_key(&d.id);
                    let enabled = starting || self.is_enabled(&d.id);
                    Destination {
                        id: d.id.clone(),
                        name: d.name.clone(),
                        url: d.url.clone(),
                        profile: d.profile.clone(),
                        has_key: d.key_ref.is_some(),
                        twitch: is_twitch_url(&d.url),
                        twitch_vod: d.twitch_vod,
                        enabled,
                        state: if starting {
                            DestState::Starting
                        } else if !enabled {
                            DestState::Stopped
                        } else {
                            self.destination_state(&d.id)
                        },
                    }
                })
                .collect(),
            live_since: self.live_since,
            engine: self.engine_state.clone(),
            browser_host: self.browser_state.clone(),
            capabilities: self.capabilities.clone(),
            audio_apps: self.audio_apps.clone(),
            chat_channel: doc.settings.chat_channel.clone(),
            twitch: Twitch {
                available: self.twitch.available(),
                account: doc.settings.twitch_account.clone(),
                connection: self.twitch_connection.clone(),
            },
        }
    }

    pub(super) fn client_source(&self, s: &SourceDoc) -> Source {
        let capture = s.kind.capture();
        let status = if capture.is_some() && self.screens_pending.contains(&s.id) {
            Some("esperando al portal".to_string())
        } else if let Some(kind) = capture
            && !self.screens.contains_key(&s.id)
        {
            let noun = kind.noun();
            Some(match self.screen_errors.get(&s.id) {
                Some(e) => format!("sin {noun} ({e}); elígela en Propiedades"),
                None => format!("sin {noun}; elígela en Propiedades"),
            })
        } else {
            match self
                .statuses
                .get(&ObjectRef::Source(proto::Id(s.id.clone())))
            {
                Some(ObjectState::Waiting { reason }) => Some(reason.clone()),
                Some(ObjectState::Failed { reason }) => Some(format!("fallida: {reason}")),
                Some(ObjectState::Inactive) => Some("inactiva".into()),
                _ => None,
            }
        };
        Source {
            id: s.id.clone(),
            name: s.name.clone(),
            kind: s.kind.to_client(),
            activity: s.activity,
            volume_db: s.volume_db,
            muted: s.muted,
            in_vod: s.in_vod,
            status,
        }
    }

    pub(super) fn destination_state(&self, id: &str) -> DestState {
        if self.engine_state != ProcessState::Running {
            return DestState::Waiting {
                reason: "el motor no está en marcha".into(),
            };
        }
        match self
            .statuses
            .get(&ObjectRef::Destination(proto::Id(id.to_string())))
        {
            Some(ObjectState::Destination(d)) => match d {
                DestinationState::Connecting { attempt } => {
                    DestState::Connecting { attempt: *attempt }
                }
                DestinationState::Live => DestState::Live,
                DestinationState::Reconnecting {
                    attempt,
                    retry_in_ms,
                    reason,
                } => DestState::Reconnecting {
                    attempt: *attempt,
                    retry_in_ms: *retry_in_ms,
                    reason: reason.clone(),
                },
                DestinationState::Failed { reason } => DestState::Failed {
                    reason: reason.clone(),
                },
            },
            Some(ObjectState::Waiting { reason }) => DestState::Waiting {
                reason: reason.clone(),
            },
            Some(ObjectState::Failed { reason }) => DestState::Failed {
                reason: reason.clone(),
            },
            _ => DestState::Connecting { attempt: 0 },
        }
    }
}

/// Instantánea vacía de partida (revisión 0); la primera de verdad sale de `refresh`.
pub(super) fn empty_snapshot(doc: &Document) -> Snapshot {
    Snapshot {
        rev: 0,
        canvas: doc.settings.canvas,
        program: String::new(),
        sources: Vec::new(),
        scenes: Vec::new(),
        profiles: Vec::new(),
        destinations: Vec::new(),
        live_since: None,
        engine: ProcessState::Starting,
        browser_host: ProcessState::Stopped,
        capabilities: None,
        audio_apps: Vec::new(),
        chat_channel: doc.settings.chat_channel.clone(),
        twitch: Twitch {
            account: doc.settings.twitch_account.clone(),
            ..Twitch::default()
        },
    }
}
