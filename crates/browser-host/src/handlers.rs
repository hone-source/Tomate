//! Handlers de CEF de una vista: adaptan sus callbacks y entregan al motor los frames
//! ([`frames`]), el audio ([`audio`]) y el estado de carga por el
//! [`Outbox`](crate::outbox::Outbox), sin bloquearse nunca en el socket.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use cef::*;
use tomate_protocol::browser::{BrowserToEngine, ViewState};

use crate::clock::mono_ns;
use crate::log::{log, origin};
use crate::outbox::outbox;
use crate::views::{self, ViewShared};
use crate::{audio, frames};

fn paint_done(view: &ViewShared) {
    view.last_paint_ns.store(mono_ns(), Ordering::Relaxed);
    view.paints.fetch_add(1, Ordering::Relaxed);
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

        // Modo `Shm` (plan B, la ruta de CPU del motor).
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
            // Sin enlace, el frame se descartaría al dejarlo en el `Outbox`.
            if !outbox().linked() {
                return;
            }
            let (w, h) = (width as u32, height as u32);
            // SAFETY: CEF garantiza un buffer BGRA de `width`×`height` durante la llamada.
            let px = unsafe { std::slice::from_raw_parts(buffer, w as usize * h as usize * 4) };
            if let Some((msg, fd)) = frames::shm(&self.view, px, w, h) {
                outbox().frame(msg, fd);
            }
        }

        // Modo `DmaBuf`.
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
            match frames::dmabuf(&self.view, info) {
                Ok(Some((msg, fd))) => outbox().frame(msg, fd),
                Ok(None) => {}
                Err(reason) => {
                    // Mejor una fuente fallida con su motivo que una imagen corrupta. El motor la
                    // retira y reintenta; con el mismo modo volverá a fallar hasta que haya
                    // soporte (sección 5 de `docs/Arquitectura.md`).
                    self.view.failed.store(true, Ordering::Relaxed);
                    self.view.set_state(ViewState::Failed { reason });
                }
            }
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
                p.sample_rate = audio::RATE as i32;
                p.channel_layout = ChannelLayout::LAYOUT_STEREO;
                p.frames_per_buffer = audio::FRAMES_PER_BUFFER as i32;
            }
            1
        }

        fn on_audio_stream_started(
            &self,
            _browser: Option<&mut Browser>,
            params: Option<&AudioParameters>,
            channels: std::os::raw::c_int,
        ) {
            let rate = params.map_or(audio::RATE as i32, |p| p.sample_rate);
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
            // SAFETY: CEF entrega un plano de `frames` muestras por cada canal que anunció en
            // `on_audio_stream_started`.
            if let Some(p) = unsafe { audio::packet(&self.view, data, frames, pts, capture_ns) } {
                outbox().message(BrowserToEngine::Audio(p));
            }
        }

        fn on_audio_stream_stopped(&self, _browser: Option<&mut Browser>) {
            outbox().message(BrowserToEngine::AudioStopped {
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
