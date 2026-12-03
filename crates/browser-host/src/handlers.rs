//! Handlers de CEF de una vista: entregan frames, audio y estado de carga al motor a través del
//! [`Outbox`](crate::link::Outbox), sin bloquearse nunca en el socket.

use std::io::Write;
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use cef::*;
use tomate_protocol::browser::{
    AudioPacket, BrowserToEngine, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, Frame as FrameMsg,
    FrameMode, ViewState,
};

use crate::link::{log, mono_ns, origin, shared};
use crate::views::{self, ViewShared};

/// Formato de audio que se pide a CEF: el del mezclador del motor (`AUDIO_CAPS`).
const AUDIO_RATE: i32 = 48_000;
/// 10 ms por paquete.
const AUDIO_FRAMES: i32 = 480;

wrap_app! {
    pub struct BrowserApp {}
    impl App {
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            if let Some(cl) = command_line {
                // Las alertas reproducen audio y vídeo sin interacción del usuario.
                cl.append_switch_with_value(
                    Some(&CefString::from("autoplay-policy")),
                    Some(&CefString::from("no-user-gesture-required")),
                );
            }
        }
    }
}

fn paint_done(view: &ViewShared) {
    view.last_paint_ns.store(mono_ns(), Ordering::Relaxed);
    view.paints.fetch_add(1, Ordering::Relaxed);
}

fn frame_msg(view: &ViewShared, mode: FrameMode) -> FrameMsg {
    FrameMsg {
        view: view.id.clone(),
        seq: view.seq.fetch_add(1, Ordering::Relaxed),
        capture_ns: mono_ns(),
        mode,
        width: 0,
        height: 0,
        drm_format: DRM_FORMAT_ARGB8888,
        modifier: 0,
        stride: 0,
        offset: 0,
        size: 0,
    }
}

thread_local! {
    /// Buffer de conversión reutilizado entre frames (`on_paint` llega siempre en el hilo UI).
    static STRAIGHT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// BGRA con alfa premultiplicado (CEF) → BGRA con alfa directo.
fn unpremultiply(src: &[u8], dst: &mut Vec<u8>) {
    dst.clear();
    dst.extend_from_slice(src);
    for p in dst.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        if a != 0 && a != 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

/// Formato DRM de la textura de CEF. El enlace de medios lleva un solo plano por frame: una textura
/// con planos auxiliares (compresión DCC o CCS de algunos modificadores) no se puede describir y
/// se rechaza, igual que un formato que no sea BGRA ni RGBA.
fn dmabuf_format(info: &AcceleratedPaintInfo) -> Result<u32, String> {
    if info.plane_count != 1 {
        return Err(format!(
            "DMA-BUF de {} planos (modificador {:#018x}) no soportado",
            info.plane_count, info.modifier
        ));
    }
    match info.format.get_raw() {
        f if f == ColorType::BGRA_8888.get_raw() => Ok(DRM_FORMAT_ARGB8888),
        f if f == ColorType::RGBA_8888.get_raw() => Ok(DRM_FORMAT_ABGR8888),
        f => Err(format!("DMA-BUF con formato de CEF {f} no soportado")),
    }
}

wrap_render_handler! {
    struct ViewRender { view: Arc<ViewShared> }
    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(r) = rect {
                *r = Rect {
                    x: 0,
                    y: 0,
                    width: self.view.width.load(Ordering::Relaxed).max(1) as i32,
                    height: self.view.height.load(Ordering::Relaxed).max(1) as i32,
                };
            }
        }

        // Plan B (modo `Shm`): los píxeles se copian a un memfd propio, sin reutilización, y con
        // alfa directo: `compositor` (la ruta de CPU del motor) no mezcla alfa premultiplicado.
        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: std::os::raw::c_int,
            height: std::os::raw::c_int,
        ) {
            if type_ != PaintElementType::VIEW || buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            paint_done(&self.view);
            let (w, h) = (width as u32, height as u32);
            let len = w as usize * h as usize * 4;
            // SAFETY: CEF garantiza un buffer BGRA de `width`×`height` durante la llamada.
            let px = unsafe { std::slice::from_raw_parts(buffer, len) };
            let Ok(fd) = rustix::fs::memfd_create("tomate-frame", rustix::fs::MemfdFlags::CLOEXEC)
            else {
                return;
            };
            let mut file = std::fs::File::from(fd);
            let written = STRAIGHT.with_borrow_mut(|buf| {
                unpremultiply(px, buf);
                file.write_all(buf)
            });
            if written.is_err() {
                return;
            }
            let mut msg = frame_msg(&self.view, FrameMode::Shm);
            msg.width = w;
            msg.height = h;
            msg.stride = w * 4;
            msg.size = len as u64;
            shared().outbox.frame(msg, file.into());
        }

        // Modo `DmaBuf`: el descriptor de CEF solo vale durante la llamada y CEF recicla sus 4
        // buffers en menos de un frame (spike 2): se envía un duplicado de inmediato y el motor
        // copia el contenido al recibirlo.
        fn on_accelerated_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            info: Option<&AcceleratedPaintInfo>,
        ) {
            if type_ != PaintElementType::VIEW {
                return;
            }
            let Some(info) = info else { return };
            paint_done(&self.view);
            let drm_format = match dmabuf_format(info) {
                Ok(f) => f,
                Err(reason) => {
                    // Mejor una fuente fallida con su motivo que una imagen corrupta. El motor la
                    // retira y reintenta; con el mismo modo volverá a fallar hasta que haya
                    // soporte (sección 5 de `docs/Arquitectura.md`).
                    self.view.failed.store(true, Ordering::Relaxed);
                    self.view.set_state(ViewState::Failed { reason });
                    return;
                }
            };
            let p = &info.planes[0];
            // SAFETY: el descriptor es de CEF y sigue abierto durante esta llamada.
            let fd = unsafe { BorrowedFd::borrow_raw(p.fd) };
            let Ok(dup) = rustix::io::fcntl_dupfd_cloexec(fd.as_fd(), 3) else {
                return;
            };
            let mut msg = frame_msg(&self.view, FrameMode::DmaBuf);
            msg.drm_format = drm_format;
            msg.width = info.extra.coded_size.width as u32;
            msg.height = info.extra.coded_size.height as u32;
            msg.modifier = info.modifier;
            msg.stride = p.stride;
            msg.offset = p.offset as u32;
            msg.size = p.size;
            shared().outbox.frame(msg, dup);
        }
    }
}

wrap_audio_handler! {
    struct ViewAudio { view: Arc<ViewShared> }
    impl AudioHandler {
        fn audio_parameters(
            &self,
            _browser: Option<&mut Browser>,
            params: Option<&mut AudioParameters>,
        ) -> std::os::raw::c_int {
            if let Some(p) = params {
                p.sample_rate = AUDIO_RATE;
                p.channel_layout = ChannelLayout::LAYOUT_STEREO;
                p.frames_per_buffer = AUDIO_FRAMES;
            }
            1
        }

        fn on_audio_stream_started(
            &self,
            _browser: Option<&mut Browser>,
            params: Option<&AudioParameters>,
            channels: std::os::raw::c_int,
        ) {
            let rate = params.map_or(AUDIO_RATE, |p| p.sample_rate);
            self.view.audio_rate.store(rate as u32, Ordering::Relaxed);
            self.view.audio_channels.store(channels.max(1) as u32, Ordering::Relaxed);
            log(format!("vista «{}»: audio {rate} Hz, {channels} canales", self.view.id));
        }

        fn on_audio_stream_packet(
            &self,
            _browser: Option<&mut Browser>,
            data: *mut *const f32,
            frames: std::os::raw::c_int,
            pts: i64,
        ) {
            let capture_ns = mono_ns();
            if data.is_null() || frames <= 0 {
                return;
            }
            let channels = self.view.audio_channels.load(Ordering::Relaxed) as usize;
            let frames = frames as usize;
            // CEF entrega un plano por canal; el motor espera muestras entrelazadas.
            let mut samples = Vec::with_capacity(frames * channels * 4);
            for f in 0..frames {
                for c in 0..channels {
                    // SAFETY: CEF entrega `channels` punteros a `frames` muestras cada uno.
                    let s = unsafe {
                        let plane = *data.add(c);
                        if plane.is_null() { 0.0 } else { *plane.add(f) }
                    };
                    samples.extend_from_slice(&s.to_le_bytes());
                }
            }
            shared().outbox.message(BrowserToEngine::Audio(AudioPacket {
                view: self.view.id.clone(),
                capture_ns,
                cef_pts_ms: pts,
                rate: self.view.audio_rate.load(Ordering::Relaxed),
                channels: channels as u32,
                samples,
            }));
        }

        fn on_audio_stream_stopped(&self, _browser: Option<&mut Browser>) {
            shared().outbox.message(BrowserToEngine::AudioStopped {
                view: self.view.id.clone(),
            });
        }

        fn on_audio_stream_error(&self, _browser: Option<&mut Browser>, message: Option<&CefString>) {
            log(format!(
                "vista «{}»: error de audio: {}",
                self.view.id,
                message.map(|m| m.to_string()).unwrap_or_default()
            ));
        }
    }
}

wrap_load_handler! {
    struct ViewLoad { view: Arc<ViewShared> }
    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: std::os::raw::c_int,
            _can_go_back: std::os::raw::c_int,
            _can_go_forward: std::os::raw::c_int,
        ) {
            if is_loading != 0 {
                self.view.failed.store(false, Ordering::Relaxed);
                self.view.set_state(ViewState::Loading);
            } else if !self.view.failed.load(Ordering::Relaxed) {
                self.view.set_state(ViewState::Loaded);
            }
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            _failed_url: Option<&CefString>,
        ) {
            let main = frame.is_some_and(|f| f.is_main() != 0);
            if !main || error_code == Errorcode::ABORTED {
                return;
            }
            self.view.failed.store(true, Ordering::Relaxed);
            // Sin la URL: puede llevar un token.
            let text = error_text.map(|t| t.to_string()).unwrap_or_default();
            self.view.set_state(ViewState::Failed {
                reason: format!("{text} ({error_code:?})"),
            });
        }
    }
}

wrap_request_handler! {
    struct ViewRequest { view: Arc<ViewShared> }
    impl RequestHandler {
        fn on_render_process_terminated(
            &self,
            _browser: Option<&mut Browser>,
            status: TerminationStatus,
            error_code: std::os::raw::c_int,
            error_string: Option<&CefString>,
        ) {
            let text = error_string.map(|t| t.to_string()).unwrap_or_default();
            self.view.set_state(ViewState::Crashed {
                reason: format!("{status:?}, código {error_code}: {text}"),
            });
        }
    }
}

wrap_display_handler! {
    struct ViewDisplay { view: Arc<ViewShared> }
    impl DisplayHandler {
        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            _level: LogSeverity,
            message: Option<&CefString>,
            _source: Option<&CefString>,
            _line: std::os::raw::c_int,
        ) -> std::os::raw::c_int {
            // Solo con `TOMATE_WEB_CONSOLE=1` (mediciones): la consola de un widget de terceros
            // podría contener datos de su cuenta.
            if std::env::var_os("TOMATE_WEB_CONSOLE").is_some() {
                let msg = message.map(|m| m.to_string()).unwrap_or_default();
                log(format!(
                    "consola «{}» mono_ms={}: {msg}",
                    self.view.id,
                    mono_ns() / 1_000_000
                ));
            }
            0
        }
    }
}

wrap_life_span_handler! {
    struct ViewLife { view: Arc<ViewShared> }
    impl LifeSpanHandler {
        // Una overlay no abre ventanas: sin este handler CEF crearía el popup con este mismo
        // `Client` y su navegador se haría pasar por el de la vista. Cargarlo en la vista tampoco
        // sirve (sustituiría la overlay), así que se cancela.
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: std::os::raw::c_int,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut std::os::raw::c_int>,
        ) -> std::os::raw::c_int {
            let url = target_url.map(|u| u.to_string()).unwrap_or_default();
            log(format!("vista «{}»: popup cancelado ({})", self.view.id, origin(&url)));
            1
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(b) = browser {
                views::created(&self.view, b.clone());
            }
        }

        fn do_close(&self, _browser: Option<&mut Browser>) -> std::os::raw::c_int {
            0
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            views::closed();
        }
    }
}

wrap_client! {
    struct ViewClient {
        render: RenderHandler,
        audio: AudioHandler,
        load: LoadHandler,
        request: RequestHandler,
        display: DisplayHandler,
        life: LifeSpanHandler,
    }
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.render.clone())
        }
        fn audio_handler(&self) -> Option<AudioHandler> {
            Some(self.audio.clone())
        }
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load.clone())
        }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.request.clone())
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display.clone())
        }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life.clone())
        }
    }
}

pub fn client(view: Arc<ViewShared>) -> Client {
    ViewClient::new(
        ViewRender::new(view.clone()),
        ViewAudio::new(view.clone()),
        ViewLoad::new(view.clone()),
        ViewRequest::new(view.clone()),
        ViewDisplay::new(view.clone()),
        ViewLife::new(view),
    )
}
