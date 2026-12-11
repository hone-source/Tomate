//! Página Lienzo: resolución y fps de la composición, bloqueados mientras hay destinos
//! transmitiendo (regla 8).

use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use relm4::prelude::*;
use tomate_core::client::{Canvas, Command, Snapshot};

use super::index_of;
use crate::core_link::CoreLink;

const RESOLUTIONS: [(u32, u32); 3] = [(1280, 720), (1920, 1080), (2560, 1440)];
const RESOLUTION_LABELS: [&str; 3] = ["1280×720", "1920×1080", "2560×1440"];
const FPS: [u32; 3] = [24, 30, 60];
const FPS_LABELS: [&str; 3] = ["24", "30", "60"];

#[derive(Debug)]
pub enum CanvasPageMsg {
    Snapshot(Arc<Snapshot>),
    Resolution(u32),
    Fps(u32),
}

pub struct CanvasPage {
    link: Rc<CoreLink>,
    live: bool,
    resolution: u32,
    fps: u32,
}

#[relm4::component(pub)]
impl SimpleComponent for CanvasPage {
    type Init = Rc<CoreLink>;
    type Input = CanvasPageMsg;
    type Output = ();

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_spacing: 6,
            add_css_class: "dialog-content",

            gtk::Label {
                set_label: "Lienzo",
                set_xalign: 0.0,
                add_css_class: "heading",
            },
            gtk::Label {
                set_label: "Resolución y fotogramas por segundo de la composición",
                set_xalign: 0.0,
                add_css_class: "caption",
                add_css_class: "dim-label",
            },
            gtk::Box {
                set_spacing: 6,
                add_css_class: "lock-banner",
                #[watch]
                set_visible: model.live,

                gtk::Image {
                    set_icon_name: Some("changes-prevent-symbolic"),
                },
                gtk::Label {
                    set_label: "Hay destinos transmitiendo: la resolución y los fps no se pueden cambiar en vivo",
                    set_wrap: true,
                    set_xalign: 0.0,
                },
            },
            gtk::Grid {
                set_row_spacing: 4,
                set_column_spacing: 8,

                attach[0, 0, 1, 1] = &gtk::Label {
                    set_label: "Resolución",
                    set_xalign: 1.0,
                    add_css_class: "field-label",
                },
                attach[1, 0, 1, 1] = &gtk::DropDown::from_strings(&RESOLUTION_LABELS) {
                    #[watch]
                    set_sensitive: !model.live,
                    #[watch]
                    #[block_signal(resolution_changed)]
                    set_selected: model.resolution,
                    connect_selected_notify[sender] => move |d| {
                        let _ = sender.input_sender().send(CanvasPageMsg::Resolution(d.selected()));
                    } @resolution_changed,
                },
                attach[0, 1, 1, 1] = &gtk::Label {
                    set_label: "Fotogramas por segundo",
                    set_xalign: 1.0,
                    add_css_class: "field-label",
                },
                attach[1, 1, 1, 1] = &gtk::DropDown::from_strings(&FPS_LABELS) {
                    #[watch]
                    set_sensitive: !model.live,
                    #[watch]
                    #[block_signal(fps_changed)]
                    set_selected: model.fps,
                    connect_selected_notify[sender] => move |d| {
                        let _ = sender.input_sender().send(CanvasPageMsg::Fps(d.selected()));
                    } @fps_changed,
                },
            },
        }
    }

    fn init(
        link: Rc<CoreLink>,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = CanvasPage {
            link: link.clone(),
            live: false,
            resolution: gtk::INVALID_LIST_POSITION,
            fps: gtk::INVALID_LIST_POSITION,
        };
        let widgets = view_output!();
        link.subscribe(sender.input_sender(), CanvasPageMsg::Snapshot);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: CanvasPageMsg, _: ComponentSender<Self>) {
        match msg {
            CanvasPageMsg::Snapshot(s) => self.sync(&s),
            CanvasPageMsg::Resolution(i) => {
                let s = self.link.snapshot();
                if let Some(&(width, height)) = RESOLUTIONS.get(i as usize) {
                    self.set_canvas(Canvas {
                        width,
                        height,
                        ..s.canvas
                    });
                }
            }
            CanvasPageMsg::Fps(i) => {
                let s = self.link.snapshot();
                if let Some(&fps) = FPS.get(i as usize) {
                    self.set_canvas(Canvas { fps, ..s.canvas });
                }
            }
        }
    }
}

impl CanvasPage {
    fn set_canvas(&mut self, canvas: Canvas) {
        if canvas != self.link.snapshot().canvas {
            self.link.send(Command::SetCanvas(canvas));
        }
        // Refleja lo que el núcleo aceptó (o devuelve el control a su valor).
        let s = self.link.snapshot();
        self.sync(&s);
    }

    fn sync(&mut self, s: &Snapshot) {
        self.live = s.is_live();
        self.resolution = index_of(&RESOLUTIONS, &(s.canvas.width, s.canvas.height));
        self.fps = index_of(&FPS, &s.canvas.fps);
    }
}
