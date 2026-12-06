//! Medidor de nivel de audio al estilo de OBS: una fila por canal de −60 a 0 dBFS con zonas verde,
//! amarilla y roja; el RMS en tono vivo, el pico en tono medio y una marca de pico retenido. Los
//! valores suben al instante y caen a ritmo fijo; sin datos durante medio segundo (fuente inactiva,
//! motor reiniciándose) el medidor queda vacío.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{cairo, glib};
use tomate_core::client::AudioLevel;

/// Suelo del medidor; coincide con el mínimo del fader.
const FLOOR_DB: f32 = -60.0;
/// Fin de la zona verde y de la amarilla.
const GREEN_TO_DB: f32 = -20.0;
const YELLOW_TO_DB: f32 = -9.0;
/// Caída del pico, del RMS y de la marca retenida.
const FALL_DB_PER_S: f32 = 20.0;
/// Tiempo que se retiene la marca de pico antes de caer.
const HOLD: Duration = Duration::from_millis(1500);
/// Sin datos durante este tiempo, el medidor se vacía.
const STALE: Duration = Duration::from_millis(500);
/// Canales que se dibujan sin datos.
const DEFAULT_CHANNELS: usize = 2;
const ROW_HEIGHT: i32 = 3;
const ROW_GAP: i32 = 1;

/// Colores de la paleta de `style.css` (`--success`, `--warning`, `--live` y `--dim`).
const GREEN: (f64, f64, f64) = rgb(0x3d, 0x9a, 0x58);
const YELLOW: (f64, f64, f64) = rgb(0xc9, 0x8b, 0x1e);
const RED: (f64, f64, f64) = rgb(0xc9, 0x38, 0x38);
const GREY: (f64, f64, f64) = rgb(0x8d, 0x92, 0x9b);
/// Opacidad del fondo de cada zona, del pico y del RMS.
const ALPHA_BG: f64 = 0.18;
const ALPHA_PEAK: f64 = 0.55;
const ALPHA_RMS: f64 = 1.0;

const fn rgb(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0)
}

#[derive(Clone, Copy)]
struct Channel {
    peak: f32,
    rms: f32,
    hold: f32,
    hold_at: Instant,
}

#[derive(Default)]
struct State {
    channels: Vec<Channel>,
    dimmed: bool,
    last_data: Option<Instant>,
    last_frame: Option<Instant>,
    ticking: bool,
}

impl State {
    fn at_floor(&self) -> bool {
        self.channels.iter().all(|c| c.hold <= FLOOR_DB)
    }

    /// Hace caer los valores según el tiempo pasado desde el último frame.
    fn advance(&mut self, now: Instant) {
        if self.last_data.is_none_or(|t| now - t > STALE) {
            self.channels.clear();
        }
        let dt = self
            .last_frame
            .map_or(0.0, |t| (now - t).as_secs_f32())
            .min(0.25);
        self.last_frame = Some(now);
        let fall = FALL_DB_PER_S * dt;
        for c in &mut self.channels {
            c.peak = (c.peak - fall).max(FLOOR_DB);
            c.rms = (c.rms - fall).max(FLOOR_DB);
            if now - c.hold_at > HOLD {
                c.hold = (c.hold - fall).max(c.peak);
            }
        }
    }
}

/// Medidor de nivel. Clonarlo da otro mango del mismo widget.
#[derive(Clone)]
pub struct Meter {
    area: gtk::DrawingArea,
    state: Rc<RefCell<State>>,
}

impl Meter {
    pub fn new() -> Meter {
        let area = gtk::DrawingArea::builder()
            .hexpand(true)
            .content_height(
                ROW_HEIGHT * DEFAULT_CHANNELS as i32 + ROW_GAP * (DEFAULT_CHANNELS as i32 - 1),
            )
            .build();
        area.add_css_class("level-meter");
        let state: Rc<RefCell<State>> = Rc::default();
        area.set_draw_func({
            let state = state.clone();
            move |_, cr, w, h| draw(&state.borrow(), cr, w as f64, h as f64)
        });
        Meter { area, state }
    }

    pub fn widget(&self) -> &gtk::DrawingArea {
        &self.area
    }

    /// Nueva medida. `gain_db` se suma a todos los valores (volumen de la fuente, para mostrarla
    /// tras el fader); `dimmed` la pinta en gris (silenciada u oculta). Sin medida, el medidor
    /// sigue cayendo y se vacía al cabo de medio segundo.
    pub fn set(&self, level: Option<&AudioLevel>, gain_db: f64, dimmed: bool) {
        let mut st = self.state.borrow_mut();
        let redraw = st.dimmed != dimmed;
        st.dimmed = dimmed;
        let Some(level) = level else {
            drop(st);
            if redraw {
                self.area.queue_draw();
            }
            return;
        };
        let now = Instant::now();
        let gain = gain_db as f32;
        let n = level.peak_db.len().min(level.rms_db.len());
        if st.channels.len() != n {
            st.channels = vec![
                Channel {
                    peak: FLOOR_DB,
                    rms: FLOOR_DB,
                    hold: FLOOR_DB,
                    hold_at: now,
                };
                n
            ];
        }
        for (i, c) in st.channels.iter_mut().enumerate() {
            let peak = level.peak_db[i] + gain;
            c.peak = c.peak.max(peak);
            c.rms = level.rms_db[i] + gain;
            if peak >= c.hold {
                c.hold = peak;
                c.hold_at = now;
            }
        }
        st.last_data = Some(now);
        let start = !st.ticking;
        st.ticking = true;
        drop(st);
        if start {
            self.start_ticking();
        }
        self.area.queue_draw();
    }

    /// Anima la caída mientras quede algo por encima del suelo.
    fn start_ticking(&self) {
        let state = self.state.clone();
        state.borrow_mut().last_frame = Some(Instant::now());
        self.area.add_tick_callback(move |area, _| {
            let mut st = state.borrow_mut();
            st.advance(Instant::now());
            area.queue_draw();
            if st.at_floor() {
                st.ticking = false;
                st.last_frame = None;
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
}

/// Posición horizontal de un nivel.
fn x_of(db: f32, w: f64) -> f64 {
    let f = ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0);
    f as f64 * w
}

fn zone_color(db: f32, dimmed: bool) -> (f64, f64, f64) {
    if dimmed {
        GREY
    } else if db < GREEN_TO_DB {
        GREEN
    } else if db < YELLOW_TO_DB {
        YELLOW
    } else {
        RED
    }
}

/// Pinta las zonas entre el suelo y `to_db` con la opacidad dada.
fn fill_zones(cr: &cairo::Context, y: f64, h: f64, w: f64, to_db: f32, alpha: f64, dimmed: bool) {
    let zones = [
        (FLOOR_DB, GREEN_TO_DB),
        (GREEN_TO_DB, YELLOW_TO_DB),
        (YELLOW_TO_DB, 0.0),
    ];
    for (from, to) in zones {
        let end = to.min(to_db);
        if end <= from {
            break;
        }
        let (r, g, b) = zone_color(from, dimmed);
        cr.set_source_rgba(r, g, b, alpha);
        let (x0, x1) = (x_of(from, w), x_of(end, w));
        cr.rectangle(x0, y, x1 - x0, h);
        let _ = cr.fill();
    }
}

fn draw(st: &State, cr: &cairo::Context, w: f64, h: f64) {
    let rows = if st.channels.is_empty() {
        DEFAULT_CHANNELS
    } else {
        st.channels.len()
    };
    let gap = ROW_GAP as f64;
    let row_h = ((h - gap * (rows as f64 - 1.0)) / rows as f64).max(1.0);
    for i in 0..rows {
        let y = i as f64 * (row_h + gap);
        fill_zones(cr, y, row_h, w, 0.0, ALPHA_BG, st.dimmed);
        let Some(c) = st.channels.get(i) else {
            continue;
        };
        fill_zones(cr, y, row_h, w, c.peak, ALPHA_PEAK, st.dimmed);
        fill_zones(cr, y, row_h, w, c.rms, ALPHA_RMS, st.dimmed);
        if c.hold > FLOOR_DB {
            let (r, g, b) = zone_color(c.hold, st.dimmed);
            cr.set_source_rgb(r, g, b);
            let x = (x_of(c.hold, w) - 2.0).max(0.0);
            cr.rectangle(x, y, 2.0, row_h);
            let _ = cr.fill();
        }
    }
}
