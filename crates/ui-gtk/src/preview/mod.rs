//! Vista previa del programa (sección 10): los frames de la rama de baja resolución del motor,
//! con las etiquetas de programa y «en vivo» encima. Mientras no llegan frames (motor arrancando o
//! caído, vista previa recién pedida) se dibuja un esquema de la escena con el rectángulo de cada
//! fuente de vídeo visible. La UI pide la vista previa solo mientras la ve: al ocultarse o
//! suspenderse la ventana, el motor quita la rama.
//!
//! También se edita aquí: un clic selecciona la fuente de encima (la misma selección que la lista
//! de fuentes) y arrastrarla por dentro la mueve. Los tiradores de sus esquinas la redimensionan con
//! su proporción, con la esquina opuesta fija; si una esquina queda fuera de la vista previa, su
//! tirador se pega al borde para que siempre se vea. Al moverla o redimensionarla se pega a los
//! bordes del lienzo y de las demás fuentes cuando pasa a menos de `SNAP` píxeles de pantalla, con
//! una guía fina mientras está pegada; con Ctrl pulsado va libre. Durante el gesto el rect se
//! dibuja al momento y se envía al núcleo como mucho a la frecuencia de la vista previa, para que
//! la imagen del motor lo siga sin saturar el núcleo.

mod draw;
mod geometry;
mod state;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, glib};
use relm4::prelude::*;
use tomate_core::PreviewImage;
use tomate_core::client::{Command, Id, ProcessState, Snapshot};

use crate::core_link::CoreLink;

use self::draw::{draw_hud, draw_schema};
use self::geometry::{Corner, Edges, Snap, moved, scaled};
use self::state::{Drag, Mode, State, items_for};

/// Sin frames durante este tiempo, se vuelve al esquema: no se deja una imagen congelada.
const STALE: Duration = Duration::from_millis(1000);
/// Durante un gesto, como mucho un `SetItemRect` cada este tiempo: los 30 fps de la vista previa
/// (sección 10).
const SEND_EVERY: Duration = Duration::from_millis(33);
/// Distancia en píxeles de pantalla (del widget) a la que una fuente se pega a un borde del lienzo
/// o de otra fuente. Pequeña, para que el ajuste ayude sin estorbar.
const SNAP: f64 = 6.0;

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
    /// Selección hecha en la lista de fuentes; no se devuelve como salida.
    Select(Option<Id>),
    /// Pulsación del botón principal, en píxeles del widget.
    DragBegin(f64, f64),
    /// El gesto se ha desplazado esto desde la pulsación; con `true`, sin ajuste (Ctrl pulsado).
    DragUpdate(f64, f64, bool),
    /// Fin del gesto, con su desplazamiento final y si va sin ajuste.
    DragEnd(f64, f64, bool),
    /// El puntero se mueve sobre la vista previa (para el cursor).
    Pointer(f64, f64),
    PointerLeave,
}

#[derive(Debug)]
pub enum PreviewOut {
    /// El usuario ha seleccionado una fuente (o ninguna) en la vista previa.
    Selected(Option<Id>),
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
    /// Cursor puesto sobre la vista previa.
    cursor: Option<&'static str>,
}

#[derive(Debug)]
pub struct PreviewWidgets {
    frame: gtk::AspectFrame,
    overlay: gtk::Overlay,
    schema: gtk::DrawingArea,
    picture: gtk::Picture,
    hud: gtk::DrawingArea,
}

impl Component for Preview {
    type CommandOutput = ();
    type Input = PreviewMsg;
    type Output = PreviewOut;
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
        // `picture` y `hud` no reciben eventos: llegan al overlay, que mide lo mismo que el lienzo
        // escalado.
        add_controllers(&overlay, &sender);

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
            cursor: None,
        };
        let widgets = PreviewWidgets {
            frame: root,
            overlay,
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
                // Otra escena en programa, o la fuente ya no se ve: el gesto se abandona.
                let program = &s.program;
                let gone = st.drag.as_ref().is_some_and(|d| {
                    st.scene != *program || !st.items.iter().any(|i| i.source == d.source)
                });
                if gone {
                    st.drag = None;
                }
                st.scene = s.program.clone();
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
            PreviewMsg::Select(id) => {
                self.state.borrow_mut().selected = id;
                w.hud.queue_draw();
            }
            PreviewMsg::DragBegin(x, y) => self.drag_begin(w, x, y, &sender),
            PreviewMsg::DragUpdate(dx, dy, free) => self.drag_update(w, dx, dy, free),
            PreviewMsg::DragEnd(dx, dy, free) => {
                self.drag_update(w, dx, dy, free);
                self.drag_end(w);
            }
            PreviewMsg::Pointer(x, y) => {
                let st = self.state.borrow();
                // Durante el gesto se queda el cursor con que empezó.
                if st.drag.is_none() {
                    let (ww, wh) = size(&w.overlay);
                    let cursor = st
                        .handle_at(ww, wh, x, y)
                        .map(Corner::cursor)
                        .or_else(|| st.item_at(ww, wh, x, y).map(|_| "move"));
                    drop(st);
                    self.set_cursor(&w.overlay, cursor);
                }
            }
            PreviewMsg::PointerLeave => {
                if self.state.borrow().drag.is_none() {
                    self.set_cursor(&w.overlay, None);
                }
            }
        }
    }
}

impl Preview {
    /// Sobre un tirador de la fuente seleccionada empieza a redimensionarla. Si no, selecciona la
    /// fuente de más arriba bajo el puntero y empieza a moverla, o quita la selección.
    fn drag_begin(&mut self, w: &PreviewWidgets, x: f64, y: f64, sender: &ComponentSender<Self>) {
        let (ww, wh) = size(&w.overlay);
        if ww <= 0.0 || wh <= 0.0 {
            return;
        }
        let mut st = self.state.borrow_mut();
        let (source, mode) = if let Some(corner) = st.handle_at(ww, wh, x, y)
            && let Some(source) = st.selected.clone()
        {
            (source, Mode::Resize(corner))
        } else if let Some(hit) = st.item_at(ww, wh, x, y) {
            (hit, Mode::Move)
        } else {
            if st.selected.take().is_some() {
                drop(st);
                let _ = sender.output(PreviewOut::Selected(None));
                w.hud.queue_draw();
            }
            return;
        };
        let Some(start) = st
            .items
            .iter()
            .find(|i| i.source == source)
            .map(|i| st.rect(i))
        else {
            return;
        };
        let edges = st.snap_edges(&source);
        st.drag = Some(Drag {
            source: source.clone(),
            mode,
            start,
            edges,
            guides: Edges::default(),
            current: start,
            sent: start,
            sent_at: None,
        });
        let changed = st.selected.as_ref() != Some(&source);
        if changed {
            st.selected = Some(source.clone());
        }
        drop(st);
        if changed {
            let _ = sender.output(PreviewOut::Selected(Some(source)));
        }
        w.hud.queue_draw();
    }

    /// Escala o mueve la fuente con el puntero (con ajuste, salvo que vaya `free`) y la envía al
    /// núcleo si toca.
    fn drag_update(&mut self, w: &PreviewWidgets, dx: f64, dy: f64, free: bool) {
        let (ww, wh) = size(&w.overlay);
        if ww <= 0.0 || wh <= 0.0 {
            return;
        }
        let mut st = self.state.borrow_mut();
        let (scene, canvas) = (st.scene.clone(), st.canvas);
        let Some(d) = st.drag.as_mut() else {
            return;
        };
        let (dx, dy) = (dx / ww, dy / wh);
        let snap = (!free).then_some(Snap {
            edges: &d.edges,
            tol: (SNAP / ww, SNAP / wh),
        });
        let (rect, guides) = match d.mode {
            Mode::Resize(corner) => scaled(d.start, corner, canvas, dx, dy, snap),
            Mode::Move => moved(d.start, canvas, dx, dy, snap),
        };
        d.current = rect;
        d.guides = guides;
        let due = d.sent_at.is_none_or(|t| t.elapsed() >= SEND_EVERY);
        let send = (due && d.current != d.sent).then(|| (d.source.clone(), d.current));
        if send.is_some() {
            d.sent = d.current;
            d.sent_at = Some(Instant::now());
        }
        drop(st);
        if let Some((source, rect)) = send {
            self.link.send(Command::SetItemRect {
                scene,
                source,
                rect,
            });
        }
        w.schema.queue_draw();
        w.hud.queue_draw();
    }

    /// Envía el rect final si aún no se envió.
    fn drag_end(&mut self, w: &PreviewWidgets) {
        let mut st = self.state.borrow_mut();
        let Some(d) = st.drag.take() else {
            return;
        };
        // Hasta que llegue la instantánea se dibuja ya con el rect final, sin volver al anterior.
        if let Some(it) = st.items.iter_mut().find(|i| i.source == d.source) {
            it.rect = d.current;
        }
        let scene = st.scene.clone();
        drop(st);
        if d.current != d.sent {
            self.link.send(Command::SetItemRect {
                scene,
                source: d.source,
                rect: d.current,
            });
        }
        w.schema.queue_draw();
        w.hud.queue_draw();
    }

    fn set_cursor(&mut self, overlay: &gtk::Overlay, cursor: Option<&'static str>) {
        if self.cursor != cursor {
            self.cursor = cursor;
            overlay.set_cursor_from_name(cursor);
        }
    }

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

/// Arrastre con el botón principal y movimiento del puntero, como mensajes del componente.
fn add_controllers(overlay: &gtk::Overlay, sender: &ComponentSender<Preview>) {
    let drag = gtk::GestureDrag::new();
    drag.set_button(gdk::BUTTON_PRIMARY);
    let input = sender.input_sender().clone();
    drag.connect_drag_begin(move |_, x, y| {
        let _ = input.send(PreviewMsg::DragBegin(x, y));
    });
    // Con Ctrl pulsado el gesto va sin ajuste; se mira en cada paso, para soltarlo a mitad.
    let free = |g: &gtk::GestureDrag| {
        g.current_event_state()
            .contains(gdk::ModifierType::CONTROL_MASK)
    };
    let input = sender.input_sender().clone();
    drag.connect_drag_update(move |g, dx, dy| {
        let _ = input.send(PreviewMsg::DragUpdate(dx, dy, free(g)));
    });
    // También al cancelarse el gesto: GTK emite `drag-end` tras `cancel`.
    let input = sender.input_sender().clone();
    drag.connect_drag_end(move |g, dx, dy| {
        let _ = input.send(PreviewMsg::DragEnd(dx, dy, free(g)));
    });
    overlay.add_controller(drag);

    let motion = gtk::EventControllerMotion::new();
    let input = sender.input_sender().clone();
    motion.connect_motion(move |_, x, y| {
        let _ = input.send(PreviewMsg::Pointer(x, y));
    });
    let input = sender.input_sender().clone();
    motion.connect_leave(move |_| {
        let _ = input.send(PreviewMsg::PointerLeave);
    });
    overlay.add_controller(motion);
}

fn size(widget: &impl IsA<gtk::Widget>) -> (f64, f64) {
    (f64::from(widget.width()), f64::from(widget.height()))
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
