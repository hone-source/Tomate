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

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{cairo, gdk, glib};
use relm4::prelude::*;
use tomate_core::PreviewImage;
use tomate_core::client::{Command, Id, ProcessState, Rect, Snapshot, SourceKind};

use crate::core_link::CoreLink;

/// Sin frames durante este tiempo, se vuelve al esquema: no se deja una imagen congelada.
const STALE: Duration = Duration::from_millis(1000);
/// Durante un gesto, como mucho un `SetItemRect` cada este tiempo: los 30 fps de la vista previa
/// (sección 10).
const SEND_EVERY: Duration = Duration::from_millis(33);
/// Distancia a una esquina, en píxeles del widget, a la que se agarra su tirador.
const GRAB: f64 = 10.0;
/// Lado de un tirador, en píxeles del widget.
const HANDLE: f64 = 8.0;
/// Al reducir una fuente, su lado menor no baja de esto, en píxeles del lienzo.
const MIN_SIDE: f64 = 16.0;
/// El núcleo no acepta un rect de más de 10 veces el lienzo.
const MAX_SIDE: f64 = 10.0;
/// Al mover una fuente, al menos esto de ella (o su lado entero, si es menor) queda dentro del
/// lienzo, en píxeles del lienzo: así se puede volver a agarrar.
const KEEP: f64 = 32.0;
/// Distancia en píxeles de pantalla (del widget) a la que una fuente se pega a un borde del lienzo
/// o de otra fuente. Pequeña, para que el ajuste ayude sin estorbar.
const SNAP: f64 = 6.0;
/// `--accent` del tema (`style.css`).
const ACCENT: (f64, f64, f64) = (0.231, 0.510, 0.769);

#[derive(Clone, Copy, PartialEq)]
enum Style {
    Screen,
    Browser,
    Video,
    Image,
}

#[derive(Clone)]
struct Item {
    source: Id,
    style: Style,
    name: String,
    rect: Rect,
}

#[derive(Clone, Copy, PartialEq)]
enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    const ALL: [Corner; 4] = [
        Corner::TopLeft,
        Corner::TopRight,
        Corner::BottomLeft,
        Corner::BottomRight,
    ];

    fn left(self) -> bool {
        matches!(self, Corner::TopLeft | Corner::BottomLeft)
    }

    fn top(self) -> bool {
        matches!(self, Corner::TopLeft | Corner::TopRight)
    }

    fn opposite(self) -> Corner {
        match self {
            Corner::TopLeft => Corner::BottomRight,
            Corner::TopRight => Corner::BottomLeft,
            Corner::BottomLeft => Corner::TopRight,
            Corner::BottomRight => Corner::TopLeft,
        }
    }

    /// Punto de esta esquina de `r`, en las unidades de `r`.
    fn of(self, r: Rect) -> (f64, f64) {
        (
            if self.left() { r.x } else { r.x + r.w },
            if self.top() { r.y } else { r.y + r.h },
        )
    }

    fn cursor(self) -> &'static str {
        if self.left() == self.top() {
            "nwse-resize"
        } else {
            "nesw-resize"
        }
    }
}

#[derive(Clone, Copy)]
enum Mode {
    /// Redimensiona desde esa esquina, con la opuesta fija.
    Resize(Corner),
    /// Mueve la fuente sin cambiar su tamaño.
    Move,
}

/// Bordes relativos al lienzo: verticales (`xs`) y horizontales (`ys`).
#[derive(Default)]
struct Edges {
    xs: Vec<f64>,
    ys: Vec<f64>,
}

/// Ajuste de un gesto: los bordes a los que se pega y a qué distancia, relativa al lienzo en cada
/// eje.
#[derive(Clone, Copy)]
struct Snap<'a> {
    edges: &'a Edges,
    tol: (f64, f64),
}

/// Gesto en curso sobre una fuente.
struct Drag {
    source: Id,
    mode: Mode,
    /// Rect al empezar el gesto.
    start: Rect,
    /// Bordes del lienzo y de las demás fuentes al empezar el gesto, para el ajuste.
    edges: Edges,
    /// Bordes a los que está pegada ahora, para dibujar sus guías.
    guides: Edges,
    /// Rect que se dibuja ahora.
    current: Rect,
    /// Último rect enviado al núcleo y cuándo.
    sent: Rect,
    sent_at: Option<Instant>,
}

#[derive(Default)]
struct State {
    program_name: String,
    /// Escena en programa: la que se edita.
    scene: Id,
    items: Vec<Item>,
    canvas: (u32, u32),
    live: bool,
    engine_up: bool,
    selected: Option<Id>,
    drag: Option<Drag>,
}

impl State {
    /// Rect con que se dibuja un elemento: el del gesto si es el que se edita.
    fn rect(&self, it: &Item) -> Rect {
        match &self.drag {
            Some(d) if d.source == it.source => d.current,
            _ => it.rect,
        }
    }

    /// Rect de la fuente seleccionada, si se ve en programa.
    fn selected_rect(&self) -> Option<Rect> {
        let id = self.selected.as_ref()?;
        let it = self.items.iter().find(|i| &i.source == id)?;
        Some(self.rect(it))
    }

    /// Tirador de la fuente seleccionada bajo el punto (en píxeles de un widget de `w`×`h`).
    fn handle_at(&self, w: f64, h: f64, x: f64, y: f64) -> Option<Corner> {
        let r = self.selected_rect()?;
        handles(r, w, h)
            .into_iter()
            .map(|(c, (hx, hy))| (c, (hx - x).hypot(hy - y)))
            .filter(|(_, d)| *d <= GRAB)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(c, _)| c)
    }

    /// Bordes del lienzo y de las demás fuentes visibles de la escena, para el ajuste.
    fn snap_edges(&self, except: &str) -> Edges {
        let mut e = Edges {
            xs: vec![0.0, 1.0],
            ys: vec![0.0, 1.0],
        };
        for it in self.items.iter().filter(|i| i.source != except) {
            let r = self.rect(it);
            e.xs.extend([r.x, r.x + r.w]);
            e.ys.extend([r.y, r.y + r.h]);
        }
        e
    }

    /// Fuente de más arriba bajo el punto.
    fn item_at(&self, w: f64, h: f64, x: f64, y: f64) -> Option<Id> {
        let (px, py) = (x / w, y / h);
        self.items
            .iter()
            .rev()
            .find(|it| {
                let r = self.rect(it);
                (r.x..=r.x + r.w).contains(&px) && (r.y..=r.y + r.h).contains(&py)
            })
            .map(|it| it.source.clone())
    }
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

/// `start` escalado con su proporción desde `corner`, con la esquina opuesta fija. Puede salirse
/// del lienzo. La esquina se desplaza 1:1 con el puntero (`dx`, `dy`, relativos al lienzo, desde
/// el inicio del gesto), proyectado sobre la diagonal que va de la esquina fija a la arrastrada:
/// así no salta al empezar aunque el tirador estuviera pegado al borde, lejos de la esquina real.
/// Se calcula en píxeles del lienzo, para que la proyección no dependa de su proporción.
///
/// Con `snap`, si uno de los dos bordes que mueve la esquina pasa cerca de un borde, la escala se
/// ajusta para dejarlo encima; con la proporción fija no siempre caben los dos, así que gana el más
/// cercano en pantalla. Devuelve también las guías de los bordes a los que quedó pegado.
fn scaled(
    start: Rect,
    corner: Corner,
    canvas: (u32, u32),
    dx: f64,
    dy: f64,
    snap: Option<Snap>,
) -> (Rect, Edges) {
    let (cw, ch) = (f64::from(canvas.0), f64::from(canvas.1));
    let (w0, h0) = (start.w * cw, start.h * ch);
    let (ax, ay) = corner.opposite().of(start);
    let (ax, ay) = (ax * cw, ay * ch);
    let (cx, cy) = corner.of(start);
    let (px, py) = ((cx + dx) * cw, (cy + dy) * ch);
    let vx = if corner.left() { -w0 } else { w0 };
    let vy = if corner.top() { -h0 } else { h0 };
    let norm = vx * vx + vy * vy;
    if norm.is_nan() || norm <= 0.0 {
        return (start, Edges::default());
    }
    let mut s = ((px - ax) * vx + (py - ay) * vy) / norm;
    if let Some(sn) = snap {
        // Bordes que mueve la esquina en función de la escala, relativos al lienzo: ancla + v·s.
        let (anx, any) = corner.opposite().of(start);
        let (vnx, vny) = (vx / cw, vy / ch);
        let candidates = |anchor: f64, v: f64, targets: &[f64], tol: f64| {
            let edge = anchor + v * s;
            targets
                .iter()
                .filter(|t| (*t - edge).abs() <= tol)
                // Distancia en unidades de `SNAP`, comparable entre los dos ejes.
                .map(move |t| ((t - anchor) / v, (t - edge).abs() / tol))
                .filter(|(s, _)| *s > 0.0)
                .collect::<Vec<_>>()
        };
        let mut all = candidates(anx, vnx, &sn.edges.xs, sn.tol.0);
        all.extend(candidates(any, vny, &sn.edges.ys, sn.tol.1));
        if let Some((best, _)) = all.into_iter().min_by(|a, b| a.1.total_cmp(&b.1)) {
            s = best;
        }
    }
    // No baja del tamaño mínimo (una fuente que ya era más pequeña no se agranda sola) ni se da
    // la vuelta al cruzar la esquina fija, y no pasa del máximo que acepta el núcleo.
    let min = (MIN_SIDE / w0.min(h0)).min(1.0);
    let max = (MAX_SIDE / start.w.max(start.h)).max(1.0);
    let s = s.clamp(min, max);
    let (w, h) = (w0 * s, h0 * s);
    let x = if corner.left() { ax - w } else { ax };
    let y = if corner.top() { ay - h } else { ay };
    let rect = Rect {
        x: x / cw,
        y: y / ch,
        w: w / cw,
        h: h / ch,
    };
    let guides = match snap {
        Some(sn) => {
            let (ex, ey) = corner.of(rect);
            sn.edges.touching(&[ex], &[ey])
        }
        None => Edges::default(),
    };
    (rect, guides)
}

/// `start` desplazado (`dx`, `dy`, relativos al lienzo) sin cambiar su tamaño. Con `snap`, en
/// cada eje, si uno de sus dos bordes pasa cerca de un borde, se desplaza lo justo para dejarlo
/// encima. Después, al menos `KEEP` píxeles del lienzo de la fuente quedan dentro del lienzo en
/// cada eje; si ya empezó más fuera, puede volver, pero no alejarse más. Devuelve también las guías
/// de los bordes a los que quedó pegada.
fn moved(start: Rect, canvas: (u32, u32), dx: f64, dy: f64, snap: Option<Snap>) -> (Rect, Edges) {
    let (mut x, mut y) = (start.x + dx, start.y + dy);
    if let Some(sn) = snap {
        x += nearest(&[x, x + start.w], &sn.edges.xs, sn.tol.0).unwrap_or(0.0);
        y += nearest(&[y, y + start.h], &sn.edges.ys, sn.tol.1).unwrap_or(0.0);
    }
    let kx = (KEEP / f64::from(canvas.0)).min(start.w);
    let ky = (KEEP / f64::from(canvas.1)).min(start.h);
    let x = x.clamp((kx - start.w).min(start.x), (1.0 - kx).max(start.x));
    let y = y.clamp((ky - start.h).min(start.y), (1.0 - ky).max(start.y));
    let rect = Rect { x, y, ..start };
    let guides = match snap {
        Some(sn) => sn.edges.touching(&[x, x + start.w], &[y, y + start.h]),
        None => Edges::default(),
    };
    (rect, guides)
}

/// De los desplazamientos que llevarían alguno de `points` a alguno de `targets`, el más pequeño
/// que no pase de `tol`.
fn nearest(points: &[f64], targets: &[f64], tol: f64) -> Option<f64> {
    points
        .iter()
        .flat_map(|p| targets.iter().map(move |t| t - p))
        .filter(|d| d.abs() <= tol)
        .min_by(|a, b| a.abs().total_cmp(&b.abs()))
}

impl Edges {
    /// Los bordes sobre los que está alguno de los puntos dados (verticales con `xs`, horizontales
    /// con `ys`), sin contar el error de redondeo del ajuste.
    fn touching(&self, xs: &[f64], ys: &[f64]) -> Edges {
        let on = |targets: &[f64], points: &[f64]| {
            let mut v: Vec<f64> = targets
                .iter()
                .copied()
                .filter(|t| points.iter().any(|p| (t - p).abs() < 1e-9))
                .collect();
            v.sort_by(f64::total_cmp);
            v.dedup();
            v
        };
        Edges {
            xs: on(&self.xs, xs),
            ys: on(&self.ys, ys),
        }
    }
}

/// Donde se dibuja y se agarra el tirador de cada esquina de `r` (relativo al lienzo) en un widget
/// de `w`×`h`: sobre la esquina o, si queda fuera de la vista previa, pegado a su borde, entero a la
/// vista.
fn handles(r: Rect, w: f64, h: f64) -> [(Corner, (f64, f64)); 4] {
    let pin = |v: f64, len: f64| v.clamp(HANDLE / 2.0, (len - HANDLE / 2.0).max(HANDLE / 2.0));
    Corner::ALL.map(|c| {
        let (x, y) = c.of(r);
        (c, (pin(x * w, w), pin(y * h, h)))
    })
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
                source: i.source.clone(),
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
    draw_items(cr, w, h, st)?;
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
    draw_guides(cr, w, h, st)?;
    draw_selection(cr, w, h, st)?;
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

/// Guías de los bordes a los que está pegada la fuente durante el gesto, a lo largo de toda la
/// vista previa.
fn draw_guides(cr: &cairo::Context, w: f64, h: f64, st: &State) -> Result<(), cairo::Error> {
    let Some(d) = &st.drag else {
        return Ok(());
    };
    if d.guides.xs.is_empty() && d.guides.ys.is_empty() {
        return Ok(());
    }
    let (ar, ag, ab) = ACCENT;
    cr.set_source_rgba(ar, ag, ab, 0.6);
    cr.set_line_width(1.0);
    // En el centro de un píxel, y dentro de la vista previa aunque sea un borde del lienzo.
    let line = |v: f64, len: f64| (v * len).round().clamp(0.0, len - 1.0) + 0.5;
    for x in &d.guides.xs {
        let x = line(*x, w);
        cr.move_to(x, 0.0);
        cr.line_to(x, h);
    }
    for y in &d.guides.ys {
        let y = line(*y, h);
        cr.move_to(0.0, y);
        cr.line_to(w, y);
    }
    cr.stroke()
}

/// Borde y tiradores de la fuente seleccionada, encima de la imagen del motor.
fn draw_selection(cr: &cairo::Context, w: f64, h: f64, st: &State) -> Result<(), cairo::Error> {
    let Some(r) = st.selected_rect() else {
        return Ok(());
    };
    let (ar, ag, ab) = ACCENT;
    cr.set_source_rgb(ar, ag, ab);
    cr.set_line_width(2.0);
    // El borde se recorta a la vista previa, para que se vea aunque la fuente se salga.
    let (x0, y0) = ((r.x * w).max(1.0), (r.y * h).max(1.0));
    let (x1, y1) = (
        ((r.x + r.w) * w).min(w - 1.0),
        ((r.y + r.h) * h).min(h - 1.0),
    );
    if x1 > x0 && y1 > y0 {
        cr.rectangle(x0, y0, x1 - x0, y1 - y0);
        cr.stroke()?;
    }
    cr.set_line_width(1.0);
    for (_, (hx, hy)) in handles(r, w, h) {
        cr.rectangle(hx - HANDLE / 2.0, hy - HANDLE / 2.0, HANDLE, HANDLE);
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.fill_preserve()?;
        cr.set_source_rgb(ar, ag, ab);
        cr.stroke()?;
    }
    Ok(())
}

fn draw_items(cr: &cairo::Context, w: f64, h: f64, st: &State) -> Result<(), cairo::Error> {
    for it in &st.items {
        let rect = st.rect(it);
        let (x, y, iw, ih) = (rect.x * w, rect.y * h, rect.w * w, rect.h * h);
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
