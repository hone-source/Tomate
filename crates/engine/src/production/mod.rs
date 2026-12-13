//! Pipeline de producción `P` (sección 5): compositor, dos mezcladores de audio (el del programa y
//! el de la pista VOD) y una rama de codificación por cada codificación distinta en uso. Los
//! destinos con la misma codificación comparten la rama (regla 13). Compositor y encoders van en
//! el mismo pipeline (regla 11).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use tomate_protocol::engine::{
    AudioEncoding, CanvasSpec, Id, LEVEL_INTERVAL_MS, Rev, VideoEncoding, VideoPath,
};

use crate::ctx::{Ctx, Event, bus_error, log};
use crate::probe::PREMULTIPLIED_ALPHA;

mod levels;
pub(crate) mod preview;
mod router;

pub(crate) use self::levels::make_level;
use self::levels::{LevelBus, PROGRAM_LEVEL};
pub(crate) use self::router::Router;

/// Formato del mezclador y de todas las fuentes de audio.
pub(crate) const AUDIO_CAPS: &str =
    "audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved";

/// Mezcla de audio de la que sale una rama de codificación.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AudioMix {
    /// La del programa: lo que se oye en el directo.
    Program,
    /// La de la pista VOD: el programa sin las fuentes que no van a la VOD.
    Vod,
}

pub(crate) struct Production {
    pub pipeline: gst::Pipeline,
    pub comp: gst::Element,
    pub amix: gst::Element,
    /// Mezclador de la pista VOD. Está siempre: así activar la VOD en un destino no reenlaza
    /// ninguna fuente, y una fuente que sale de la VOD solo silencia su pad.
    pub vmix: gst::Element,
    vtee: gst::Element,
    atee: gst::Element,
    vodtee: gst::Element,
    pub path: VideoPath,
    pub canvas: CanvasSpec,
    /// `vacompositor` sin el parche de `patches/gst-plugins-bad/`: pasa al driver la zona de una
    /// fuente que se sale del lienzo sin recortarla, y el driver de AMD cuelga la GPU (medido el
    /// 12 de diciembre de 2026). Las fuentes se ajustan entonces al lienzo (ver `Link`).
    pub clamp_to_canvas: bool,
    /// Base time de `P`: el eje de running time común a todos los pipelines del motor.
    pub base_time: gst::ClockTime,
    /// Distingue los errores de un `P` ya destruido de los del actual.
    pub generation: u64,
    pub started: Instant,
    video: HashMap<VideoEncoding, Branch>,
    audio: HashMap<(AudioEncoding, AudioMix), Branch>,
    pub router: Arc<Router>,
    /// Fuente a la que pertenece cada grupo de elementos de `P` (por prefijo de nombre).
    pub owners: SourceOwners,
    /// Rama de vista previa y su (ancho, alto, fps).
    preview: Option<((u32, u32, u32), Branch)>,
    /// Niveles de audio pendientes de enviar; su hilo termina al soltarlo.
    _levels: Arc<LevelBus>,
}

/// Nombre del bin de la rama de vista previa: sus errores no tumban `P`.
const PREVIEW_BIN: &str = "preview";

/// Prefijo del nombre de los elementos de una fuente en `P` → (id, revisión) de la fuente.
pub(crate) type SourceOwners = Arc<Mutex<HashMap<String, (Id, Rev)>>>;

/// Los elementos de una fuente en `P` se llaman `<prefijo>` y `<prefijo>-<función>`.
pub(crate) fn source_prefix(name: &str) -> &str {
    name.split('-').next().unwrap_or(name)
}

struct Branch {
    bin: gst::Bin,
    tee_pad: gst::Pad,
}

impl Production {
    pub fn build(
        ctx: &Arc<Ctx>,
        path: VideoPath,
        canvas: &CanvasSpec,
        generation: u64,
    ) -> Result<Production, String> {
        let (w, h, fps) = (canvas.width, canvas.height, canvas.fps);
        // La fuente base negra mantiene vivo el compositor y la de silencio, el mezclador: no
        // dependen de que alguna fuente real esté viva (sección 5).
        let video = match path {
            // El negro se sube una vez a una superficie VA y `imagefreeze` la repite en cada tick,
            // sin copiarla: un `videotestsrc` en vivo copiaba el negro en cada frame (sección 5).
            // `vacompositor` falla si compone sin ninguna entrada (`vaEndPicture`), e
            // `imagefreeze` declara latencia 0: el frame de `latency` le da tiempo a entregar el
            // primero y deja el plazo del compositor como con el `videotestsrc` en vivo.
            VideoPath::Va => {
                let frame_ns = 1_000_000_000 / u64::from(fps.max(1));
                format!(
                    "vacompositor name=comp latency={frame_ns} ! \
                       video/x-raw(memory:VAMemory),width={w},height={h},framerate={fps}/1 ! \
                       tee name=vt allow-not-linked=true \
                     videotestsrc num-buffers=1 pattern=black ! \
                       video/x-raw,format=NV12,width={w},height={h},framerate={fps}/1 ! \
                       vapostproc ! video/x-raw(memory:VAMemory),format=NV12 ! \
                       imagefreeze is-live=true ! \
                       video/x-raw(memory:VAMemory),format=NV12,framerate={fps}/1 ! comp."
                )
            }
            // Sale en AYUV para que las fuentes con alfa se mezclen antes de convertir.
            VideoPath::Software => format!(
                "compositor name=comp background=black ! \
                   video/x-raw,format=AYUV,width={w},height={h},framerate={fps}/1 ! \
                   tee name=vt allow-not-linked=true \
                 videotestsrc is-live=true pattern=black ! \
                   video/x-raw,format=AYUV,width={w},height={h},framerate={fps}/1 ! comp."
            ),
        };
        // El `level` de la mezcla del programa mide lo que llega a los encoders, tras el volumen de
        // cada fuente. La de la VOD no se mide y lleva su propia base de silencio, como la del
        // programa.
        let interval = LEVEL_INTERVAL_MS * 1_000_000;
        let desc = format!(
            "{video} \
             audiomixer name=amix ! {AUDIO_CAPS} ! \
               level name={PROGRAM_LEVEL} interval={interval} post-messages=true ! \
               tee name=at allow-not-linked=true \
             audiotestsrc is-live=true wave=silence ! {AUDIO_CAPS} ! amix. \
             audiomixer name=vmix ! {AUDIO_CAPS} ! tee name=vodt allow-not-linked=true \
             audiotestsrc is-live=true wave=silence ! {AUDIO_CAPS} ! vmix."
        );
        let pipeline = gst::parse::launch(&desc)
            .map_err(|e| format!("pipeline de producción: {e}"))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "pipeline de producción: no es un pipeline".to_string())?;
        pipeline.use_clock(Some(&ctx.clock));
        let c = ctx.clone();
        let owners: SourceOwners = Arc::default();
        let o = owners.clone();
        let levels = LevelBus::start(ctx.clone(), generation);
        let lv = Arc::downgrade(&levels);
        pipeline.bus().unwrap().set_sync_handler(move |_, msg| {
            if LevelBus::on_message(&lv, msg, &o) {
                return gst::BusSyncReply::Drop;
            }
            if let Some(reason) = bus_error(msg) {
                // La vista previa es lo primero que se sacrifica: su fallo solo la retira a ella.
                if msg.src().is_some_and(in_preview) {
                    let _ = c.events.send(Event::PreviewFailed { generation, reason });
                    return gst::BusSyncReply::Drop;
                }
                // Los elementos de cada fuente dentro de `P` (su appsrc y conversores) fallan por
                // su fuente: el error no debe tumbar la producción entera.
                let owner = msg
                    .src()
                    .and_then(|s| o.lock().unwrap().get(source_prefix(&s.name())).cloned());
                let _ = c.events.send(match owner {
                    Some((id, rev)) => Event::SourceFailed { id, rev, reason },
                    None => Event::ProductionFailed { generation, reason },
                });
            }
            gst::BusSyncReply::Drop
        });
        let el = |n: &str| pipeline.by_name(n).unwrap();
        let (comp, amix, vmix) = (el("comp"), el("amix"), el("vmix"));
        let (vtee, atee, vodtee) = (el("vt"), el("at"), el("vodt"));
        // El fondo va siempre debajo de todo. `videoaggregator` le da `zorder` 1 (el número de
        // pads tras añadirlo), y con un empate el orden depende de la historia de la lista: una
        // fuente en z 1 que se ocultaba (z 0) y volvía quedaba debajo del fondo, en negro.
        let background = comp
            .static_pad("sink_0")
            .ok_or("el compositor no tiene el pad del fondo")?;
        background.set_property("zorder", 0u32);
        // El parche de `vacompositor` añade a la vez la propiedad de alfa y el recorte al lienzo.
        let clamp_to_canvas =
            path == VideoPath::Va && background.find_property(PREMULTIPLIED_ALPHA).is_none();
        if clamp_to_canvas {
            log(
                "vacompositor sin el parche (`tools/gst-va`): las fuentes que se salgan del lienzo \
                 se ajustarán a él, deformadas, para no colgar la GPU",
            );
        }
        if let Err(e) = pipeline.set_state(gst::State::Playing) {
            // Sin pasar a NULL, soltarlo dejaría encoders y superficies VA sin liberar.
            let _ = pipeline.set_state(gst::State::Null);
            return Err(format!("el pipeline de producción no arranca: {e:?}"));
        }
        let base_time = pipeline
            .base_time()
            .ok_or("el pipeline de producción no tiene base time")?;
        log(format!(
            "producción en marcha: {w}x{h}@{fps}, ruta {path:?} (generación {generation})"
        ));
        Ok(Production {
            pipeline,
            comp,
            amix,
            vmix,
            vtee,
            atee,
            vodtee,
            path,
            canvas: canvas.clone(),
            clamp_to_canvas,
            base_time,
            generation,
            started: Instant::now(),
            video: HashMap::new(),
            audio: HashMap::new(),
            router: Arc::new(Router::default()),
            owners,
            preview: None,
            _levels: levels,
        })
    }

    /// Asegura que existe la rama de codificación de vídeo `enc`.
    pub fn ensure_video(&mut self, enc: &VideoEncoding) -> Result<(), String> {
        if self.video.contains_key(enc) {
            return Ok(());
        }
        let gop = (self.canvas.fps * enc.keyframe_interval_s).max(1);
        let (w, h, kbps) = (enc.width, enc.height, enc.bitrate_kbps);
        // Antes del encoder se pueden descartar frames crudos sueltos (sección 8): la cola es
        // pequeña y con pérdida para que un encoder lento no frene al compositor ni a otras ramas.
        let queue = "queue max-size-buffers=5 max-size-bytes=0 max-size-time=0 leaky=downstream";
        let head = match self.path {
            VideoPath::Va => {
                let scale = if (w, h) != (self.canvas.width, self.canvas.height) {
                    format!("vapostproc ! video/x-raw(memory:VAMemory),width={w},height={h} ! ")
                } else {
                    String::new()
                };
                format!(
                    "{queue} ! {scale}vah264enc bitrate={kbps} rate-control=cbr \
                     key-int-max={gop} b-frames=0"
                )
            }
            // `scenecut=0`: GOP fijo. Con el detector de cambio de escena, x264 metía 194
            // keyframes en 300 frames con el patrón SMPTE (su zona de ruido); con él desactivado,
            // 5, igual que `vah264enc`.
            VideoPath::Software => format!(
                "{queue} ! videoconvert ! videoscale ! \
                 video/x-raw,format=I420,width={w},height={h} ! \
                 x264enc bitrate={kbps} speed-preset=veryfast tune=zerolatency \
                 key-int-max={gop} bframes=0 option-string=scenecut=0"
            ),
        };
        let desc = format!(
            "{head} ! h264parse ! video/x-h264,stream-format=avc,alignment=au ! \
             appsink name=sink sync=false async=false"
        );
        let router = self.router.clone();
        let key = enc.clone();
        let branch = self.add_branch(&self.vtee, &desc, None, move |sample| {
            router.on_video(&key, sample)
        })?;
        log(format!("rama de vídeo creada: {w}x{h} {kbps} kbps"));
        self.video.insert(enc.clone(), branch);
        Ok(())
    }

    /// Asegura que existe la rama de codificación de audio `enc` de la mezcla `mix`.
    pub fn ensure_audio(&mut self, enc: &AudioEncoding, mix: AudioMix) -> Result<(), String> {
        let key = (enc.clone(), mix);
        if self.audio.contains_key(&key) {
            return Ok(());
        }
        // El audio nunca se sacrifica: cola normal, sin pérdida.
        let desc = format!(
            "queue ! audioconvert ! avenc_aac bitrate={} ! aacparse ! \
             audio/mpeg,mpegversion=4,stream-format=raw ! appsink name=sink sync=false async=false",
            enc.bitrate_kbps * 1000
        );
        let router = self.router.clone();
        let tee = match mix {
            AudioMix::Program => &self.atee,
            AudioMix::Vod => &self.vodtee,
        };
        let k = key.clone();
        let branch = self.add_branch(tee, &desc, None, move |sample| {
            router.on_audio(&k.0, k.1, sample)
        })?;
        log(format!(
            "rama de audio creada: AAC {} kbps ({mix:?})",
            enc.bitrate_kbps
        ));
        self.audio.insert(key, branch);
        Ok(())
    }

    /// Quita las ramas que no estén en uso.
    pub fn retain_branches(
        &mut self,
        video: &HashSet<VideoEncoding>,
        audio: &HashSet<(AudioEncoding, AudioMix)>,
    ) {
        let drop_v: Vec<_> = self
            .video
            .keys()
            .filter(|k| !video.contains(*k))
            .cloned()
            .collect();
        for k in drop_v {
            let b = self.video.remove(&k).unwrap();
            self.remove_branch(&self.vtee, b);
            self.router.forget_video(&k);
            log(format!(
                "rama de vídeo retirada: {}x{} {} kbps",
                k.width, k.height, k.bitrate_kbps
            ));
        }
        let drop_a: Vec<_> = self
            .audio
            .keys()
            .filter(|k| !audio.contains(*k))
            .cloned()
            .collect();
        for k in drop_a {
            let b = self.audio.remove(&k).unwrap();
            let tee = match k.1 {
                AudioMix::Program => &self.atee,
                AudioMix::Vod => &self.vodtee,
            };
            self.remove_branch(tee, b);
            self.router.forget_audio(&k.0, k.1);
            log(format!(
                "rama de audio retirada: AAC {} kbps ({:?})",
                k.0.bitrate_kbps, k.1
            ));
        }
    }

    /// Pone la rama de vista previa en `want` (ancho, alto, fps), o la quita con `None`. La cola
    /// de entrada pierde todo menos el último frame y el `appsink` descarta en vez de esperar:
    /// la vista previa es lo primero que se sacrifica (sección 8). En la ruta VA, `vapostproc`
    /// escala en la GPU y baja el frame ya pequeño a memoria del sistema.
    pub fn set_preview(
        &mut self,
        ctx: &Arc<Ctx>,
        want: Option<(u32, u32, u32)>,
    ) -> Result<(), String> {
        if self.preview.as_ref().map(|(k, _)| *k) == want {
            return Ok(());
        }
        if let Some((_, b)) = self.preview.take() {
            self.remove_branch(&self.vtee, b);
            log("rama de vista previa retirada");
        }
        let Some((w, h, fps)) = want else {
            return Ok(());
        };
        let queue = "queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream";
        let scale = match self.path {
            VideoPath::Va => "vapostproc",
            VideoPath::Software => "videoscale ! videoconvert",
        };
        let desc = format!(
            "{queue} ! videorate drop-only=true max-rate={fps} ! {scale} ! \
             video/x-raw,format=BGRx,width={w},height={h},pixel-aspect-ratio=1/1 ! \
             appsink name=sink sync=false async=false drop=true max-buffers=1"
        );
        let (c, base_time) = (ctx.clone(), self.base_time);
        let branch = self.add_branch(&self.vtee, &desc, Some(PREVIEW_BIN), move |sample| {
            let link = c.preview.lock().unwrap().clone();
            if let Some(link) = link {
                link.send_frame(sample, base_time);
            }
        })?;
        log(format!("rama de vista previa creada: {w}x{h}@{fps}"));
        self.preview = Some(((w, h, fps), branch));
        Ok(())
    }

    /// Añade una rama tras un `tee` de `P`, ya en marcha. Su `appsink` lleva `async=false`: con
    /// el preroll asíncrono, varias ramas añadidas a la vez a `P` en PLAYING se quedaban en
    /// PAUSED esperando el preroll (medido al relanzar el motor con tres destinos activos).
    fn add_branch(
        &self,
        tee: &gst::Element,
        desc: &str,
        name: Option<&str>,
        on_sample: impl Fn(&gst::Sample) + Send + Sync + 'static,
    ) -> Result<Branch, String> {
        let bin = gst::parse::bin_from_description(desc, true)
            .map_err(|e| format!("rama de codificación: {e}"))?;
        if let Some(name) = name {
            bin.set_property("name", name);
        }
        let sink = bin
            .by_name("sink")
            .and_then(|s| s.downcast::<gst_app::AppSink>().ok())
            .ok_or("rama de codificación sin appsink")?;
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    on_sample(&sample);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        self.pipeline
            .add(&bin)
            .map_err(|e| format!("añadir la rama: {e}"))?;
        let tee_pad = tee
            .request_pad_simple("src_%u")
            .ok_or("el tee no da un pad nuevo")?;
        let sink_pad = bin.static_pad("sink").ok_or("rama sin pad de entrada")?;
        if let Err(e) = tee_pad.link(&sink_pad) {
            tee.release_request_pad(&tee_pad);
            let _ = self.pipeline.remove(&bin);
            return Err(format!("enlazar la rama: {e:?}"));
        }
        bin.sync_state_with_parent()
            .map_err(|e| format!("arrancar la rama: {e}"))?;
        Ok(Branch { bin, tee_pad })
    }

    fn remove_branch(&self, tee: &gst::Element, b: Branch) {
        // Desenlazar cuando el pad del tee esté ocioso, para no cortar un buffer a medias.
        let (tx, rx) = mpsc::channel();
        b.tee_pad.add_probe(gst::PadProbeType::IDLE, move |pad, _| {
            if let Some(peer) = pad.peer() {
                let _ = pad.unlink(&peer);
            }
            let _ = tx.send(());
            gst::PadProbeReturn::Remove
        });
        if rx.recv_timeout(Duration::from_secs(1)).is_err() {
            log("la rama no quedó ociosa en 1 s; se retira igualmente");
        }
        tee.release_request_pad(&b.tee_pad);
        let _ = b.bin.set_state(gst::State::Null);
        let _ = self.pipeline.remove(&b.bin);
    }

    pub fn stop(self) {
        let _ = self.pipeline.set_state(gst::State::Null);
        log(format!(
            "producción detenida (generación {})",
            self.generation
        ));
    }
}

/// El objeto está dentro del bin de la rama de vista previa.
fn in_preview(obj: &gst::Object) -> bool {
    let mut cur = Some(obj.clone());
    while let Some(o) = cur {
        if o.name() == PREVIEW_BIN && o.is::<gst::Bin>() {
            return true;
        }
        cur = o.parent();
    }
    false
}
