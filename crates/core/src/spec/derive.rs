//! Derivación del documento al [`EngineSpec`] del motor. Las revisiones y lo que es estado de
//! ejecución (destinos habilitados, vista previa) los pone [`super::SpecModel`].

use std::collections::HashMap;

use tomate_protocol::engine::{
    self as proto, AudioApp, AudioCodec, AudioEncoding, CanvasSpec, DestinationSpec,
    EncodingProfile, EngineSpec, ProgramSpec, SceneSpec, SourceSpec, VideoCodec, VideoEncoding,
};

use crate::client::{Activity, Canvas, Id, Rect};
use crate::model::{Document, SourceDoc, SourceKindDoc, is_twitch_url};

impl Document {
    /// Spec del motor que corresponde a este documento. `screens` da el node id de PipeWire de
    /// cada pantalla o ventana con la sesión del portal abierta (0 si no la hay: el motor espera).
    pub fn engine_spec(&self, screens: &HashMap<Id, u32>) -> EngineSpec {
        let canvas = self.settings.canvas;
        let sources = self
            .collection
            .sources
            .iter()
            .map(|s| SourceSpec {
                id: proto::Id(s.id.clone()),
                rev: 0,
                kind: match &s.kind {
                    // Para el motor, una ventana es una pantalla más (sección 5).
                    SourceKindDoc::Screen { .. } | SourceKindDoc::Window { .. } => {
                        proto::SourceKind::Screen {
                            node_id: screens.get(&s.id).copied().unwrap_or(0),
                        }
                    }
                    SourceKindDoc::Microphone => proto::SourceKind::AudioCapture { target: None },
                    SourceKindDoc::AppAudio { binary, name } => proto::SourceKind::AppAudio {
                        app: AudioApp {
                            binary: binary.clone(),
                            name: name.clone(),
                        },
                    },
                    SourceKindDoc::Browser { url, width, height } => proto::SourceKind::Browser {
                        url: url.clone(),
                        width: *width,
                        height: *height,
                    },
                    SourceKindDoc::MediaFile { path, looping } => proto::SourceKind::MediaFile {
                        path: path.clone(),
                        looping: *looping,
                    },
                    SourceKindDoc::Image { path } => {
                        proto::SourceKind::Image { path: path.clone() }
                    }
                },
                activity: match s.activity {
                    Activity::Always => proto::Activity::Always,
                    Activity::WhenVisible => proto::Activity::WhenVisible,
                    Activity::Standby => proto::Activity::Standby,
                },
            })
            .collect();
        let scenes = self
            .collection
            .scenes
            .iter()
            .map(|sc| SceneSpec {
                id: proto::Id(sc.id.clone()),
                rev: 0,
                items: sc
                    .items
                    .iter()
                    .enumerate()
                    .filter_map(|(z, i)| {
                        let src = self.source(&i.source)?;
                        let video = src.kind.has_video();
                        Some(proto::SceneItem {
                            source: proto::Id(i.source.clone()),
                            rect: i.rect.filter(|_| video).map(|r| to_pixels(r, canvas)),
                            z: z as u32 + 1,
                            visible: i.visible,
                            volume: linear_volume(src),
                            vod: src.in_vod,
                        })
                    })
                    .collect(),
            })
            .collect();
        let profiles = self
            .profiles
            .profiles
            .iter()
            .map(|p| EncodingProfile {
                id: proto::Id(p.id.clone()),
                rev: 0,
                video: VideoEncoding {
                    codec: VideoCodec::H264,
                    width: p.width,
                    height: p.height,
                    bitrate_kbps: p.bitrate_kbps,
                    keyframe_interval_s: p.keyframe_s,
                },
                audio: AudioEncoding {
                    codec: AudioCodec::Aac,
                    bitrate_kbps: p.audio_kbps,
                },
            })
            .collect();
        let destinations = self
            .profiles
            .destinations
            .iter()
            .map(|d| DestinationSpec {
                id: proto::Id(d.id.clone()),
                rev: 0,
                url: d.url.clone(),
                uses_key: d.key_ref.is_some(),
                profile: proto::Id(d.profile.clone()),
                reconnect_max_s: None,
                // La pista VOD es de Twitch: en otro servidor no se envía.
                vod_track: d.twitch_vod && is_twitch_url(&d.url),
                // Lo decide `SpecModel` (regla 10).
                enabled: false,
            })
            .collect();
        EngineSpec {
            canvas: CanvasSpec {
                rev: 0,
                width: canvas.width,
                height: canvas.height,
                fps: canvas.fps,
            },
            program: ProgramSpec {
                rev: 0,
                scene: Some(proto::Id(self.collection.program.clone())),
            },
            sources,
            scenes,
            profiles,
            destinations,
            // Estado de ejecución: lo pone `SpecModel`.
            preview: Default::default(),
        }
    }
}

/// Volumen lineal del motor: 0 si está silenciada.
fn linear_volume(s: &SourceDoc) -> f64 {
    if s.muted {
        0.0
    } else {
        10f64.powf(s.volume_db / 20.0)
    }
}

fn to_pixels(r: Rect, c: Canvas) -> proto::Rect {
    let (cw, ch) = (f64::from(c.width), f64::from(c.height));
    proto::Rect {
        x: (r.x * cw).round() as i32,
        y: (r.y * ch).round() as i32,
        width: (r.w * cw).round().max(1.0) as u32,
        height: (r.h * ch).round().max(1.0) as u32,
    }
}
