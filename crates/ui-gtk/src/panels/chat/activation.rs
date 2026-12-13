//! Ventana donde el usuario autoriza a Jito en Twitch (regla 17). Encima de la página lleva una
//! barra con el código, qué hacer y la alternativa del navegador, para que el usuario no tenga que
//! buscarlos en Ajustes (que queda debajo). Solo es GTK: la página, con la sesión del chat, la pone
//! el visor ([`super::webkit`]).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use crate::widgets;

const HINT: &str = "Inicia sesión si te lo pide y autoriza a Jito. Esta ventana se cierra sola \
                    unos segundos después.";
const HINT_BROWSER: &str = "Autoriza a Jito en tu navegador con este código. Esta ventana se \
                            cierra sola; si la cierras, se cancela.";

#[derive(Clone)]
pub(super) struct ActivationWindow {
    window: gtk::Window,
    code: gtk::Label,
    hint: gtk::Label,
    /// Página de activación, para abrirla en el navegador.
    uri: Rc<RefCell<String>>,
    /// La cierra [`close`](Self::close), no el usuario.
    closing: Rc<Cell<bool>>,
}

impl ActivationWindow {
    /// Ventana con `page` debajo de la barra, por encima de `parent`. `closed` se llama cuando el
    /// usuario la cierra, no cuando la cierra [`close`](Self::close).
    pub(super) fn new(
        page: &impl IsA<gtk::Widget>,
        parent: Option<&gtk::Window>,
        closed: impl Fn() + 'static,
    ) -> ActivationWindow {
        let code_title = gtk::Label::builder().label("Código").xalign(0.0).build();
        code_title.add_css_class("caption");
        code_title.add_css_class("dim-label");
        let code = gtk::Label::builder().xalign(0.0).selectable(true).build();
        code.add_css_class("device-code");
        let code_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .build();
        code_box.append(&code_title);
        code_box.append(&code);

        let browser = gtk::Button::builder()
            .label("Abrir en el navegador")
            .tooltip_text(
                "Si no puedes entrar aquí: se conecta la cuenta, pero el chat no tendrá tu sesión \
                 y no se mostrará",
            )
            .valign(gtk::Align::Center)
            .build();
        browser.add_css_class("flat");
        let top = gtk::Box::builder().spacing(12).build();
        top.append(&code_box);
        top.append(&browser);

        let hint = gtk::Label::builder()
            .label(HINT)
            .xalign(0.0)
            .wrap(true)
            .build();
        let bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .build();
        bar.add_css_class("activation-bar");
        bar.append(&top);
        bar.append(&hint);

        page.set_vexpand(true);
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        content.append(&bar);
        content.append(page);

        let window = gtk::Window::builder()
            .title("Iniciar sesión con Twitch")
            .default_width(480)
            .default_height(780)
            .child(&content)
            .build();
        window.set_transient_for(parent);
        // El foco, en la página: es donde el usuario escribe.
        GtkWindowExt::set_focus(&window, Some(page));

        let this = ActivationWindow {
            window,
            code,
            hint,
            uri: Rc::default(),
            closing: Rc::default(),
        };
        browser.connect_clicked({
            let this = this.clone();
            move |_| {
                widgets::open_uri(&this.window, &this.uri.borrow());
                this.hint.set_label(HINT_BROWSER);
            }
        });
        this.window.connect_close_request({
            let closing = this.closing.clone();
            move |_| {
                if !closing.get() {
                    closed();
                }
                glib::Propagation::Proceed
            }
        });
        this
    }

    /// Muestra la página `uri` con su código y presenta la ventana.
    pub(super) fn show(&self, uri: &str, user_code: &str) {
        *self.uri.borrow_mut() = uri.to_string();
        self.code.set_label(user_code);
        self.hint.set_label(HINT);
        self.window.present();
    }

    pub(super) fn present(&self) {
        self.window.present();
    }

    /// Cierra la ventana sin avisar: la conexión terminó o se canceló.
    pub(super) fn close(&self) {
        self.closing.set(true);
        self.window.close();
    }
}
