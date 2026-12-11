//! Vista previa del programa (sección 10): los frames de la rama de baja resolución del motor,
//! con las etiquetas de programa y «en vivo» encima. Mientras no llegan frames (motor arrancando o
//! caído, vista previa recién pedida) se dibuja un esquema de la escena con el rectángulo de cada
//! fuente de vídeo visible. La UI pide la vista previa solo mientras la ve: al ocultarse o
//! suspenderse la ventana, el motor quita la rama.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{cairo, gdk, glib};
use relm4::prelude::*;
use tomate_core::PreviewImage;
use tomate_core::client::{Command, ProcessState, Rect, Snapshot, SourceKind};

use crate::core_link::CoreLink;

/// Sin frames durante este tiempo, se vuelve al esquema: no se deja una imagen congelada.
const STALE: Duration = Duration::from_millis(1000);

#[derive(Clone, Copy, PartialEq)]
enum Style {
    Screen,
    Browser,
    Video,
    Image,
}

#[derive(Clone)]
struct Item {
    style: Style,
    name: String,
    rect: Rect,
}

#[derive(Default)]
struct State {
    program_name: String,
    items: Vec<Item>,
    canvas: (u32, u32),
    live: bool,
    engine_up: bool,
}

pub struct PreviewInit {
    pub link: Rc<CoreLink>,
    /// Plaza única donde el hilo lector deja el último frame.
    pub slot: Arc<Mutex<Option<PreviewImage>>>,
    /// Aviso de que la plaza ha pasado de vacía a llena.
    pub wake: relm4::Receiver<()>,
}

#[derive(Debug)]
pub enum PreviewMsg {
    Snapshot(Arc<Snapshot>),
    /// Hay un frame en la plaza.
    Frame,
    /// Comprobación periódica de que siguen llegando frames.
    Check,
    /// El widget se ha mapeado o desmapeado, o la ventana se ha suspendido o reanudado.
    Visibility,
}

pub struct Preview {
    link: Rc<CoreLink>,
    slot: Arc<Mutex<Option<PreviewImage>>>,
    state: Rc<RefCell<State>>,
    last_frame: Option<Instant>,
    /// Último valor de `SetPreview` aceptado por el núcleo.
    sent: Option<bool>,
    /// Ya se vigila la suspensión de la ventana.
    watching: bool,
}

#[derive(Debug)]
pub struct PreviewWidgets {
    frame: gtk::AspectFrame,
    schema: gtk::DrawingArea,
    picture: gtk::Picture,
    hud: gtk::DrawingArea,
}

impl Component for Preview {
    type CommandOutput = ();
    type Input = PreviewMsg;
    type Output = ();
    type Init = PreviewInit;
    type Root = gtk::AspectFrame;
    type Widgets = PreviewWidgets;

    fn init_root() -> Self::Root {
        let frame = gtk::AspectFrame::new(0.5, 0.5, 16.0 / 9.0, false);
        frame.set_margin_top(4);
        frame.set_margin_start(4);
        frame.set_margin_end(4);
        frame.set_size_request(-1, 240);
        frame
    }

    fn init(
        init: PreviewInit,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let schema = gtk::DrawingArea::builder()
            .hexpand(true)
            .vexpand(true)
            .build();
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Fill)
            .can_shrink(true)
            .can_target(false)
            .visible(false)
            .build();
        let hud = gtk::DrawingArea::builder().can_target(false).build();
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&schema));
        overlay.add_overlay(&picture);
        overlay.add_overlay(&hud);
        root.set_child(Some(&overlay));

        let state = Rc::new(RefCell::new(State::default()));
        schema.set_draw_func({
            let state = state.clone();
            move |_, cr, w, h| {
                let _ = draw_schema(cr, f64::from(w), f64::from(h), &state.borrow());
            }
        });
        hud.set_draw_func({
            let state = state.clone();
            move |_, cr, w, h| {
                let _ = draw_hud(cr, f64::from(w), f64::from(h), &state.borrow());
            }
        });

        relm4::spawn_local(
            init.wake
                .forward(sender.input_sender().clone(), |()| PreviewMsg::Frame),
        );
        glib::timeout_add_local(Duration::from_millis(250), {
            let input = sender.input_sender().clone();
            move || {
                if input.send(PreviewMsg::Check).is_ok() {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            }
        });
        let input = sender.input_sender().clone();
        root.connect_map(move |_| {
            let _ = input.send(PreviewMsg::Visibility);
        });
        let input = sender.input_sender().clone();
        root.connect_unmap(move |_| {
            let _ = input.send(PreviewMsg::Visibility);
        });
        init.link
            .subscribe(sender.input_sender(), PreviewMsg::Snapshot);

        let model = Preview {
            link: init.link,
            slot: init.slot,
            state,
            last_frame: None,
            sent: None,
            watching: false,
        };
        let widgets = PreviewWidgets {
            frame: root,
            schema,
            picture,
            hud,
        };
        ComponentParts { model, widgets }
    }

    fn update_with_view(
        &mut self,
        w: &mut PreviewWidgets,
        msg: PreviewMsg,
        sender: ComponentSender<Self>,
        _: &Self::Root,
    ) {
        match msg {
            PreviewMsg::Snapshot(s) => {
                let mut st = self.state.borrow_mut();
                st.program_name = s
                    .program_scene()
                    .map(|sc| sc.name.clone())
                    .unwrap_or_default();
                st.items = items_for(&s);
                st.canvas = (s.canvas.width, s.canvas.height);
                st.live = s.live_since.is_some();
                st.engine_up = s.engine == ProcessState::Running;
                let engine_up = st.engine_up;
                drop(st);
                if !engine_up {
                    self.hide(&w.picture);
                }
                w.frame
                    .set_ratio(s.canvas.width as f32 / s.canvas.height as f32);
                w.schema.queue_draw();
                w.hud.queue_draw();
            }
            PreviewMsg::Frame => {
                let img = self.slot.lock().unwrap().take();
                if let Some(img) = img
                    && self.state.borrow().engine_up
                {
                    w.picture.set_paintable(Some(&texture(img)));
                    w.picture.set_visible(true);
                    self.last_frame = Some(Instant::now());
                }
            }
            PreviewMsg::Check => {
                if self.last_frame.is_none_or(|t| t.elapsed() > STALE) {
                    self.hide(&w.picture);
                }
            }
            PreviewMsg::Visibility => self.track_visibility(&w.frame, &sender),
        }
    }
}

impl Preview {
    fn hide(&mut self, picture: &gtk::Picture) {
        if picture.is_visible() {
            picture.set_visible(false);
            picture.set_paintable(None::<&gdk::Paintable>);
        }
        self.last_frame = None;
    }

    /// Pide la vista previa mientras el widget está mapeado y la ventana no está suspendida
    /// (minimizada u oculta por el compositor).
    fn track_visibility(&mut self, widget: &gtk::AspectFrame, sender: &ComponentSender<Self>) {
        let window = widget.root().and_downcast::<gtk::Window>();
        if !self.watching
            && let Some(win) = &window
        {
            self.watching = true;
            let input = sender.input_sender().clone();
            win.connect_suspended_notify(move |_| {
                let _ = input.send(PreviewMsg::Visibility);
            });
        }
        let suspended = window.is_some_and(|win| win.is_suspended());
        let want = widget.is_mapped() && !suspended;
        if self.sent != Some(want) && self.link.send(Command::SetPreview(want)) {
            self.sent = Some(want);
        }
    }
}

/// Textura de un frame BGRx. Los bytes pasan a GTK sin otra copia.
fn texture(img: PreviewImage) -> gdk::MemoryTexture {
    let bytes = glib::Bytes::from_owned(img.data);
    gdk::MemoryTexture::new(
        img.width as i32,
        img.height as i32,
        gdk::MemoryFormat::B8g8r8x8,
        &bytes,
        img.stride as usize,
    )
}

fn items_for(s: &Snapshot) -> Vec<Item> {
    let Some(scene) = s.program_scene() else {
        return Vec::new();
    };
    scene
        .items
        .iter()
        .filter(|i| i.visible)
        .filter_map(|i| {
            let src = s.source(&i.source)?;
            let style = match src.kind {
                SourceKind::Screen | SourceKind::Window => Style::Screen,
                SourceKind::Browser { .. } => Style::Browser,
                SourceKind::MediaFile { .. } => Style::Video,
                SourceKind::Image { .. } => Style::Image,
                SourceKind::Microphone | SourceKind::AppAudio(_) => return None,
            };
            Some(Item {
                style,
                name: src.name.clone(),
                rect: i.rect?,
            })
        })
        .collect()
}

/// Esquema de la escena, debajo de la imagen del motor.
fn draw_schema(cr: &cairo::Context, w: f64, h: f64, st: &State) -> Result<(), cairo::Error> {
    cr.set_source_rgb(0.06, 0.06, 0.07);
    cr.paint()?;
    draw_items(cr, w, h, &st.items)?;
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(11.0);
    let note = format!(
        "Esquema de la escena (sin imagen del motor) · lienzo {}×{}",
        st.canvas.0, st.canvas.1
    );
    let ext = cr.text_extents(&note)?;
    tag(cr, w - ext.width() - 22.0, h - 30.0, &note, (0.0, 0.0, 0.0))?;
    Ok(())
}

/// Etiquetas encima de la imagen o del esquema.
fn draw_hud(cr: &cairo::Context, w: f64, h: f64, st: &State) -> Result<(), cairo::Error> {
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(13.0);
    let mut x = 10.0;
    if st.live {
        x = tag(cr, x, 10.0, "● EN VIVO", (0.75, 0.11, 0.16))? + 6.0;
    }
    tag(
        cr,
        x,
        10.0,
        &format!("PROGRAMA · {}", st.program_name),
        (0.0, 0.0, 0.0),
    )?;

    if !st.engine_up {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.6);
        cr.paint()?;
        cr.set_font_size(18.0);
        let text = "Motor sin arrancar o reiniciándose…";
        let ext = cr.text_extents(text)?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.move_to((w - ext.width()) / 2.0, h / 2.0);
        cr.show_text(text)?;
    }
    Ok(())
}

fn draw_items(cr: &cairo::Context, w: f64, h: f64, items: &[Item]) -> Result<(), cairo::Error> {
    for it in items {
        let (x, y, iw, ih) = (it.rect.x * w, it.rect.y * h, it.rect.w * w, it.rect.h * h);
        cr.save()?;
        cr.rectangle(x, y, iw, ih);
        cr.clip();
        match it.style {
            Style::Screen => {
                cr.set_source_rgb(0.16, 0.22, 0.32);
                cr.paint()?;
                // Barra superior y dos ventanas, para que parezca un escritorio.
                cr.set_source_rgb(0.10, 0.14, 0.21);
                cr.rectangle(x, y, iw, ih * 0.04);
                cr.fill()?;
                cr.set_source_rgb(0.24, 0.31, 0.44);
                cr.rectangle(x + iw * 0.06, y + ih * 0.12, iw * 0.55, ih * 0.62);
                cr.fill()?;
                cr.set_source_rgb(0.30, 0.38, 0.52);
                cr.rectangle(x + iw * 0.45, y + ih * 0.30, iw * 0.42, ih * 0.50);
                cr.fill()?;
            }
            Style::Browser => {
                cr.set_source_rgba(0.75, 0.38, 0.80, 0.15);
                cr.paint()?;
                cr.set_source_rgb(0.75, 0.38, 0.80);
                cr.set_line_width(2.0);
                cr.set_dash(&[6.0, 4.0], 0.0);
                cr.rectangle(x + 1.0, y + 1.0, iw - 2.0, ih - 2.0);
                cr.stroke()?;
                cr.set_dash(&[], 0.0);
            }
            Style::Video => {
                cr.set_source_rgb(0.12, 0.12, 0.14);
                cr.paint()?;
                // Triángulo de reproducción en el centro.
                let side = iw.min(ih) * 0.18;
                let (cx, cy) = (x + iw / 2.0, y + ih / 2.0);
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
                cr.move_to(cx - side * 0.4, cy - side / 2.0);
                cr.line_to(cx + side * 0.6, cy);
                cr.line_to(cx - side * 0.4, cy + side / 2.0);
                cr.close_path();
                cr.fill()?;
            }
            Style::Image => {
                cr.set_source_rgb(0.18, 0.24, 0.20);
                cr.paint()?;
                // Un sol y una montaña, como el icono de una imagen.
                let side = iw.min(ih);
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
                cr.arc(
                    x + iw * 0.3,
                    y + ih * 0.3,
                    side * 0.08,
                    0.0,
                    std::f64::consts::TAU,
                );
                cr.fill()?;
                cr.move_to(x + iw * 0.15, y + ih * 0.8);
                cr.line_to(x + iw * 0.5, y + ih * 0.4);
                cr.line_to(x + iw * 0.85, y + ih * 0.8);
                cr.close_path();
                cr.fill()?;
            }
        }
        cr.restore()?;
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.18);
        cr.set_line_width(1.0);
        cr.rectangle(x + 0.5, y + 0.5, iw - 1.0, ih - 1.0);
        cr.stroke()?;
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
        cr.set_font_size(11.0);
        tag(cr, x + 6.0, y + ih - 26.0, &it.name, (0.0, 0.0, 0.0))?;
    }
    Ok(())
}

/// Texto blanco sobre una caja del color dado. Devuelve el borde derecho de la caja.
fn tag(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    text: &str,
    (r, g, b): (f64, f64, f64),
) -> Result<f64, cairo::Error> {
    let ext = cr.text_extents(text)?;
    let (pad, bh) = (6.0, cr.font_extents()?.height() + 4.0);
    cr.set_source_rgba(r, g, b, 0.7);
    cr.rectangle(x, y, ext.x_advance() + 2.0 * pad, bh);
    cr.fill()?;
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.move_to(x + pad, y + bh - cr.font_extents()?.descent() - 2.0);
    cr.show_text(text)?;
    Ok(x + ext.x_advance() + 2.0 * pad)
}
