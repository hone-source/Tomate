//! Fuentes (sección 5). Cada fuente entrega sus buffers a uno o dos [`Link`] (vídeo y audio), que
//! los reenvían a un `appsrc` de `P` enlazado a un pad del compositor o del mezclador. Añadir o
//! quitar una fuente crea o destruye ese `appsrc` y su pad; el grafo central no se reconstruye. El
//! vídeo de una fuente oculta suelta su pad hasta que vuelve a verse ([`Link`]).
//!
//! Las fuentes de GStreamer (prueba, pantalla, captura de audio) tienen un pipeline pequeño que
//! entrega por `appsink`. Las fuentes web reciben los frames y el audio del browser-host por el
//! enlace de medios ([`web`]). Un archivo de vídeo tiene un pipeline propio con una rama de vídeo y
//! otra de audio ([`file`]). Una imagen se decodifica fuera de GStreamer y la entrega un hilo
//! propio ([`image`]).

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use tomate_protocol::engine::{EngineToCore, Id, Rev, SourceKind, SourceSpec, VideoPath};

use crate::ctx::{Ctx, Event, bus_error, log};
use crate::production::Production;
use crate::scene::Layout;

use self::app_audio::NODE_PREFIX;
use self::crop::Crop;
use self::file::FileFeed;
use self::image::ImageFeed;
use self::link::Media;
use self::pipeline::build_pipeline;
use self::web::WebFeed;

pub(crate) mod app_audio;
mod crop;
mod file;
mod image;
mod link;
mod pipeline;
pub(crate) mod web;

pub(crate) use self::link::Link;

pub(crate) struct Source {
    pub id: Id,
    pub rev: Rev,
    pub started: Instant,
    feed: Feed,
    links: Vec<Arc<Link>>,
    /// `node.name` de la captura de una fuente de aplicación, registrada en el hilo de PipeWire.
    pub app_node: Option<String>,
}

enum Feed {
    Pipeline {
        pipeline: gst::Pipeline,
        /// Remoto de PipeWire de una fuente de pantalla; debe vivir tanto como la captura.
        _remote: Option<OwnedFd>,
    },
    Web(Arc<WebFeed>),
    File(FileFeed),
    Image(ImageFeed),
}

impl Source {
    pub fn start(
        ctx: &Arc<Ctx>,
        prod: &Production,
        spec: &SourceSpec,
        layout: Layout,
        remote: Option<OwnedFd>,
    ) -> Result<Source, String> {
        if let SourceKind::Browser { .. } = spec.kind {
            // El pad de vídeo de una fuente web solo existe mientras se ve: una página oculta
            // entrega 1 fps y dejaría un pad casi mudo en el compositor (sección 8).
            let video = Link::new(
                prod,
                spec,
                layout,
                Media::Video {
                    premultiplied: true,
                },
            );
            let audio = Link::new(prod, spec, layout, Media::Audio);
            let feed =
                WebFeed::register(ctx, &spec.id, prod.base_time, video.clone(), audio.clone());
            log(format!("fuente web «{}» lista (rev {})", spec.id, spec.rev));
            return Ok(Source {
                id: spec.id.clone(),
                rev: spec.rev,
                started: Instant::now(),
                feed: Feed::Web(feed),
                links: vec![video, audio],
                app_node: None,
            });
        }

        if let SourceKind::Image { .. } = spec.kind {
            // Como una página web oculta, suelta su pad mientras no se ve y no entrega nada.
            let premultiplied = prod.path == VideoPath::Va;
            let video = Link::new(prod, spec, layout, Media::Video { premultiplied });
            let feed = ImageFeed::start(ctx, spec, prod, video.clone()).inspect_err(|_| {
                video.close();
            })?;
            log(format!("fuente «{}» en marcha (rev {})", spec.id, spec.rev));
            return Ok(Source {
                id: spec.id.clone(),
                rev: spec.rev,
                started: Instant::now(),
                feed: Feed::Image(feed),
                links: vec![video],
                app_node: None,
            });
        }

        if let SourceKind::MediaFile { .. } = spec.kind {
            let video = Link::new(
                prod,
                spec,
                layout,
                Media::Video {
                    premultiplied: false,
                },
            );
            let audio = Link::new(prod, spec, layout, Media::Audio);
            let feed = FileFeed::start(ctx, spec, prod.base_time, video.clone(), audio.clone())
                .inspect_err(|_| {
                    video.close();
                    audio.close();
                })?;
            log(format!("fuente «{}» en marcha (rev {})", spec.id, spec.rev));
            return Ok(Source {
                id: spec.id.clone(),
                rev: spec.rev,
                started: Instant::now(),
                feed: Feed::File(feed),
                links: vec![video, audio],
                app_node: None,
            });
        }

        let video = spec.kind.has_video();
        if let (SourceKind::AppAudio { .. }, Err(e)) = (&spec.kind, &ctx.apps) {
            return Err(format!("sin conexión con PipeWire: {e}"));
        }
        let pipeline = build_pipeline(&spec.kind, prod.canvas.fps, remote.as_ref())?;
        let app_node = match &spec.kind {
            SourceKind::AppAudio { .. } => {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let node = format!(
                    "{NODE_PREFIX}app-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                );
                // Sin `always-process`, `pipewiresrc` no termina de arrancar ni se puede parar
                // hasta que tiene un enlace: una aplicación cerrada colgaría el motor (spike 4).
                let props = gst::Structure::builder("props")
                    .field("node.name", node.as_str())
                    .field("node.always-process", "true")
                    .field("media.name", spec.id.0.as_str())
                    .build();
                pipeline
                    .by_name("src")
                    .unwrap()
                    .set_property("stream-properties", props);
                Some(node)
            }
            _ => None,
        };
        // Mismo reloj y mismo base time que `P`: los timestamps de captura ya están en el running
        // time de `P` y el compositor los compara directamente.
        pipeline.use_clock(Some(&ctx.clock));
        pipeline.set_start_time(gst::ClockTime::NONE);
        pipeline.set_base_time(prod.base_time);

        let (c, id, rev) = (ctx.clone(), spec.id.clone(), spec.rev);
        pipeline.bus().unwrap().set_sync_handler(move |_, msg| {
            if let Some(reason) = bus_error(msg) {
                let _ = c.events.send(Event::SourceFailed {
                    id: id.clone(),
                    rev,
                    reason,
                });
            }
            gst::BusSyncReply::Drop
        });

        let media = if video {
            Media::Video {
                premultiplied: false,
            }
        } else {
            Media::Audio
        };
        let link = Link::new(prod, spec, layout, media);
        let sink = pipeline
            .by_name("sink")
            .and_then(|s| s.downcast::<gst_app::AppSink>().ok())
            .ok_or("fuente sin appsink")?;
        let l = link.clone();
        // Las pantallas (y las ventanas, que para el motor son lo mismo) se recortan a su zona
        // válida y anuncian su tamaño al núcleo. El recorte sigue también con la fuente oculta,
        // aunque `Link::push` descarte el frame: el núcleo espera ese tamaño para encajar una
        // ventana recién elegida, esté o no en programa.
        let mut crop = matches!(spec.kind, SourceKind::Screen { .. }).then(Crop::default);
        let (c, id) = (ctx.clone(), spec.id.clone());
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let (Some(buf), Some(caps)) = (sample.buffer(), sample.caps()) else {
                        return Ok(gst::FlowSuccess::Ok);
                    };
                    match crop.as_mut().and_then(|cr| cr.apply(buf, caps)) {
                        Some(out) => {
                            if let Some((width, height)) = out.adopted {
                                log(format!("fuente «{id}»: imagen de {width}x{height}"));
                                c.send(&EngineToCore::SourceSize {
                                    source: id.clone(),
                                    width,
                                    height,
                                });
                            }
                            l.push(out.buffer, &out.caps);
                        }
                        None => l.push(buf.to_owned(), caps),
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        if let Err(e) = pipeline.set_state(gst::State::Playing) {
            let _ = pipeline.set_state(gst::State::Null);
            link.close();
            return Err(format!("el pipeline de la fuente no arranca: {e:?}"));
        }
        if let (Some(node), SourceKind::AppAudio { app }, Ok(apps)) =
            (&app_node, &spec.kind, &ctx.apps)
        {
            apps.set(&spec.id, node, app);
        }
        log(format!("fuente «{}» en marcha (rev {})", spec.id, spec.rev));
        Ok(Source {
            id: spec.id.clone(),
            rev: spec.rev,
            started: Instant::now(),
            feed: Feed::Pipeline {
                pipeline,
                _remote: remote,
            },
            links: vec![link],
            app_node,
        })
    }

    pub fn set_layout(&self, layout: Layout) {
        for l in &self.links {
            l.set_layout(layout);
        }
    }

    pub fn is_web(&self) -> bool {
        matches!(self.feed, Feed::Web(_))
    }

    /// Para la fuente, desenlaza y libera sus pads de `P` y destruye sus `appsrc`.
    pub fn stop(self, ctx: &Ctx) {
        if let (Some(node), Ok(apps)) = (&self.app_node, &ctx.apps) {
            apps.remove(node);
        }
        match &self.feed {
            // En NULL ya no hay hilo de streaming que pueda enlazar el appsrc a la vez.
            Feed::Pipeline { pipeline, .. } => {
                let _ = pipeline.set_state(gst::State::Null);
            }
            // Fuera del registro, el lector del enlace de medios ya no la encuentra.
            Feed::Web(feed) => feed.unregister(ctx),
            Feed::File(feed) => feed.stop(),
            Feed::Image(feed) => feed.stop(),
        }
        for l in &self.links {
            l.close();
        }
        log(format!("fuente «{}» retirada", self.id));
    }
}
