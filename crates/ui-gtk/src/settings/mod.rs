//! Ajustes: lienzo, perfiles de codificación, destinos, canal del chat y cuenta de Twitch, en
//! páginas con una barra lateral. Cada página es un componente que se sincroniza por su cuenta con
//! la instantánea, y los cambios se aplican al momento. Con un destino transmitiendo, lo que no se
//! puede cambiar en vivo (regla 8) se muestra bloqueado. Conectar la cuenta de Twitch rellena el
//! canal y la stream key (regla 17).

mod canvas;
mod chat;
mod destinations;
mod encoding;
mod twitch;

use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;
use relm4::prelude::*;

use self::canvas::CanvasPage;
use self::chat::ChatPage;
use self::destinations::DestinationsPage;
use self::encoding::EncodingPage;
use self::twitch::TwitchPage;
use crate::core_link::CoreLink;

/// Páginas de Ajustes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPage {
    Canvas,
    Encoding,
    Destinations,
    Chat,
    Twitch,
}

impl SettingsPage {
    /// Nombre de la página en el `gtk::Stack`.
    fn name(self) -> &'static str {
        match self {
            SettingsPage::Canvas => "lienzo",
            SettingsPage::Encoding => "codificacion",
            SettingsPage::Destinations => "destinos",
            SettingsPage::Chat => "chat",
            SettingsPage::Twitch => "twitch",
        }
    }

    /// Título en la barra lateral.
    fn title(self) -> &'static str {
        match self {
            SettingsPage::Canvas => "Lienzo",
            SettingsPage::Encoding => "Codificación",
            SettingsPage::Destinations => "Destinos",
            SettingsPage::Chat => "Chat",
            SettingsPage::Twitch => "Cuenta de Twitch",
        }
    }
}

/// Posición de `value` en `list`, o «ninguna» para un `DropDown`.
fn index_of<T: PartialEq>(list: &[T], value: &T) -> u32 {
    list.iter()
        .position(|v| v == value)
        .map_or(gtk::INVALID_LIST_POSITION, |i| i as u32)
}

pub struct SettingsInit {
    pub link: Rc<CoreLink>,
    pub parent: gtk::Window,
    /// Página que se abre; por defecto, la primera.
    pub page: Option<SettingsPage>,
}

#[derive(Debug)]
pub enum SettingsMsg {
    /// Vuelve a mostrar la ventana, en esa página si se indica.
    Present(Option<SettingsPage>),
    /// Pasa a otra página sin volver a presentar la ventana.
    ShowPage(SettingsPage),
}

#[derive(Debug)]
pub enum SettingsOut {
    Closed,
}

pub struct Settings {
    stack: gtk::Stack,
    // Las páginas viven lo que la ventana.
    canvas: Controller<CanvasPage>,
    encoding: Controller<EncodingPage>,
    destinations: Controller<DestinationsPage>,
    chat: Controller<ChatPage>,
    twitch: Controller<TwitchPage>,
}

#[relm4::component(pub)]
impl Component for Settings {
    type Init = SettingsInit;
    type Input = SettingsMsg;
    type Output = SettingsOut;
    type CommandOutput = ();

    view! {
        gtk::Window {
            set_title: Some("Ajustes"),
            set_modal: true,
            set_transient_for: Some(&parent),
            set_default_size: (760, 560),
            connect_close_request[sender] => move |_| {
                let _ = sender.output(SettingsOut::Closed);
                glib::Propagation::Proceed
            },

            gtk::Box {
                gtk::StackSidebar {
                    set_stack: stack,
                    set_size_request: (160, -1),
                },
                gtk::Separator {
                    set_orientation: gtk::Orientation::Vertical,
                },
                #[local_ref]
                stack -> gtk::Stack {
                    set_hexpand: true,
                    set_vexpand: true,
                },
            },
        }
    }

    fn init(
        init: SettingsInit,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let SettingsInit { link, parent, page } = init;
        let model = Settings {
            stack: gtk::Stack::new(),
            canvas: CanvasPage::builder().launch(link.clone()).detach(),
            encoding: EncodingPage::builder().launch(link.clone()).detach(),
            destinations: DestinationsPage::builder()
                .launch(link.clone())
                .forward(sender.input_sender(), SettingsMsg::ShowPage),
            chat: ChatPage::builder()
                .launch(link.clone())
                .forward(sender.input_sender(), SettingsMsg::ShowPage),
            twitch: TwitchPage::builder().launch(link).detach(),
        };
        model.add_page(SettingsPage::Canvas, model.canvas.widget());
        model.add_page(SettingsPage::Encoding, model.encoding.widget());
        model.add_page(SettingsPage::Destinations, model.destinations.widget());
        model.add_page(SettingsPage::Chat, model.chat.widget());
        model.add_page(SettingsPage::Twitch, model.twitch.widget());
        if let Some(page) = page {
            model.show(page);
        }
        let stack = &model.stack;
        let widgets = view_output!();
        root.present();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: SettingsMsg, _: ComponentSender<Self>, root: &Self::Root) {
        match msg {
            SettingsMsg::Present(page) => {
                if let Some(page) = page {
                    self.show(page);
                }
                root.present();
            }
            SettingsMsg::ShowPage(page) => self.show(page),
        }
    }
}

impl Settings {
    fn add_page(&self, page: SettingsPage, widget: &impl IsA<gtk::Widget>) {
        self.stack
            .add_titled(widget, Some(page.name()), page.title());
    }

    fn show(&self, page: SettingsPage) {
        self.stack.set_visible_child_name(page.name());
    }
}
