//! Visor del chat con WebKitGTK: el chat emergente de Twitch en una sesión web persistente propia
//! (regla 16), con la que el usuario escribe en el chat. Las cookies se guardan en
//! `$XDG_DATA_HOME/tomate/chat-web` (excepción de la regla 9) y la caché, en `$XDG_CACHE_HOME`; no
//! se comparten con nada más. Es el único módulo que usa `webkit6`.
//!
//! Para conectar la cuenta (regla 17), la página donde el usuario autoriza a Jito
//! (twitch.tv/activate) se abre en una ventana propia con esta misma sesión: si no la tiene, inicia
//! sesión ahí, y con un solo inicio de sesión quedan conectados la cuenta y el chat. Los enlaces
//! del chat se abren en el navegador del sistema. Que haya sesión se sabe por la cookie
//! `auth-token` de Twitch: solo se mira si existe, nunca su valor.

use std::cell::{Cell, RefCell};
use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use webkit6::prelude::*;
use webkit6::{
    CookieAcceptPolicy, CookiePersistentStorage, LoadEvent, NavigationPolicyDecision,
    NavigationType, NetworkSession, PolicyDecision, PolicyDecisionType,
    WebProcessTerminationReason, WebView, WebsiteDataTypes,
};

use super::{Viewer, ViewerEvent};

/// Fondo de la vista mientras carga, el del chat oscuro de Twitch (evita un destello blanco).
const LOADING_BACKGROUND: gdk::RGBA = gdk::RGBA::new(0.094, 0.094, 0.106, 1.0);
const TWITCH: &str = "https://www.twitch.tv";
/// Cookie de la sesión de Twitch.
const SESSION_COOKIE: &str = "auth-token";

pub(super) struct WebKitViewer {
    inner: Rc<Inner>,
    widget: gtk::Widget,
}

struct Inner {
    web: WebView,
    session: NetworkSession,
    events: Box<dyn Fn(ViewerEvent)>,
    /// Ventana de la página de activación abierta, con su vista.
    activation: RefCell<Option<(gtk::Window, WebView)>>,
    /// Página de activación que se muestra (con el código ya puesto).
    activation_uri: RefCell<String>,
    /// Último estado de la sesión que se avisó al panel.
    signed_in: Cell<Option<bool>>,
}

impl WebKitViewer {
    pub(super) fn new(events: impl Fn(ViewerEvent) + 'static) -> WebKitViewer {
        let session = persistent_session();
        let web = WebView::builder().network_session(&session).build();
        web.set_hexpand(true);
        web.set_vexpand(true);
        web.set_background_color(&LOADING_BACKGROUND);
        let inner = Rc::new(Inner {
            web: web.clone(),
            session,
            events: Box::new(events),
            activation: RefCell::new(None),
            activation_uri: RefCell::new(String::new()),
            signed_in: Cell::new(None),
        });
        web.connect_decide_policy({
            let inner = Rc::downgrade(&inner);
            move |web, decision, kind| chat_policy(&inner, web, decision, kind)
        });
        web.connect_web_process_terminated({
            let inner = Rc::downgrade(&inner);
            move |_, reason| {
                if reason != WebProcessTerminationReason::TerminatedByApi
                    && let Some(inner) = inner.upgrade()
                {
                    (inner.events)(ViewerEvent::Failed);
                }
            }
        });
        // La sesión puede empezar o acabar en cualquier página (la de activación, una sesión
        // caducada): cada cambio de cookies vuelve a mirar si existe la de Twitch.
        if let Some(cookies) = inner.session.cookie_manager() {
            let weak = Rc::downgrade(&inner);
            cookies.connect_changed(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.check_session();
                }
            });
        }
        inner.check_session();
        let widget = web.upcast();
        WebKitViewer { inner, widget }
    }
}

impl Viewer for WebKitViewer {
    fn widget(&self) -> &gtk::Widget {
        &self.widget
    }

    fn show(&self, channel: &str) {
        self.inner.web.load_uri(&format!(
            "{TWITCH}/popout/{channel}/chat?popout=&darkpopout"
        ));
    }

    fn clear(&self) {
        self.inner.web.load_uri("about:blank");
    }

    /// Tras una caída, WebKit relanza el proceso web al recargar.
    fn reload(&self) {
        self.inner.web.reload();
    }

    fn open_activation(&self, uri: &str, user_code: &str) {
        self.inner.open_activation(uri, user_code);
    }

    fn close_activation(&self) {
        self.inner.close_activation();
    }

    /// Borra todo lo que guardó la sesión (cookies, almacenamiento y caché) y recarga el chat.
    fn sign_out(&self) {
        let Some(data) = self.inner.session.website_data_manager() else {
            return;
        };
        self.inner.close_activation();
        // `clear` pide un cierre `Send`; se llama en el hilo principal, como el resto.
        let inner = glib::thread_guard::ThreadGuard::new(Rc::downgrade(&self.inner));
        data.clear(
            WebsiteDataTypes::ALL,
            glib::TimeSpan::from_seconds(0),
            None::<&gio::Cancellable>,
            move |r| {
                if let Err(e) = r {
                    eprintln!("[tomate] borrar la sesión del chat: {e}");
                }
                if let Some(inner) = inner.get_ref().upgrade() {
                    inner.web.reload();
                    inner.check_session();
                }
            },
        );
    }
}

impl Inner {
    /// Mira si hay sesión de Twitch y avisa al panel si cambió.
    fn check_session(self: &Rc<Self>) {
        let Some(cookies) = self.session.cookie_manager() else {
            return;
        };
        let weak = Rc::downgrade(self);
        cookies.cookies(TWITCH, None::<&gio::Cancellable>, move |r| {
            let signed_in = r.is_ok_and(|list| {
                list.into_iter()
                    .any(|mut c| c.name().as_deref() == Some(SESSION_COOKIE))
            });
            let Some(inner) = weak.upgrade() else {
                return;
            };
            if inner.signed_in.replace(Some(signed_in)) != Some(signed_in) {
                (inner.events)(ViewerEvent::SignedIn(signed_in));
            }
        });
    }

    /// Ventana con la página de activación, en la misma sesión que el chat. Se queda abierta
    /// hasta que el panel la cierra (la conexión terminó) o la cierra el usuario.
    fn open_activation(self: &Rc<Self>, uri: &str, user_code: &str) {
        *self.activation_uri.borrow_mut() = uri.to_string();
        let title = format!("Iniciar sesión con Twitch · código {user_code}");
        if let Some((window, web)) = self.activation.borrow().as_ref() {
            window.set_title(Some(&title));
            web.load_uri(uri);
            window.present();
            return;
        }
        let web = WebView::builder().network_session(&self.session).build();
        web.set_background_color(&LOADING_BACKGROUND);
        web.connect_decide_policy(activation_policy);
        // Si tras iniciar sesión Twitch lleva a su portada, se vuelve a la página del código.
        web.connect_load_changed({
            let inner = Rc::downgrade(self);
            move |web, event| {
                if event == LoadEvent::Committed
                    && web.uri().is_some_and(|u| is_home(&u))
                    && let Some(inner) = inner.upgrade()
                {
                    let uri = inner.activation_uri.borrow().clone();
                    web.load_uri(&uri);
                }
            }
        });
        let window = gtk::Window::builder()
            .title(title)
            .default_width(480)
            .default_height(720)
            .child(&web)
            .build();
        // Por encima de Ajustes si la conexión se pidió desde allí (es modal).
        if let Some(parent) = active_window().or_else(|| self.web.root().and_downcast()) {
            window.set_transient_for(Some(&parent));
        }
        window.connect_close_request({
            let inner = Rc::downgrade(self);
            move |w| {
                if let Some(inner) = inner.upgrade() {
                    let ours = inner
                        .activation
                        .borrow()
                        .as_ref()
                        .is_some_and(|(window, _)| window == w);
                    if ours {
                        inner.activation.replace(None);
                        (inner.events)(ViewerEvent::ActivationClosed);
                    }
                }
                glib::Propagation::Proceed
            }
        });
        web.load_uri(uri);
        window.present();
        *self.activation.borrow_mut() = Some((window, web));
    }

    /// Cierra la ventana de activación sin avisar: la cierra el panel, no el usuario.
    fn close_activation(&self) {
        let taken = self.activation.take();
        if let Some((window, _)) = taken {
            window.close();
        }
    }
}

/// Ventana que tiene el foco ahora, si es de la app.
fn active_window() -> Option<gtk::Window> {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Window>().ok())
        .find(|w| w.is_active())
}

/// Sesión con cookies en disco, en directorios solo del usuario (las cookies llevan la sesión de
/// Twitch). Si no se pueden crear, WebKit avisa y la sesión dura lo que la app.
fn persistent_session() -> NetworkSession {
    let data = glib::user_data_dir().join("tomate").join("chat-web");
    let cache = glib::user_cache_dir().join("tomate").join("chat-web");
    for dir in [&data, &cache] {
        if let Err(e) = DirBuilder::new().recursive(true).mode(0o700).create(dir) {
            eprintln!("[tomate] crear {}: {e}", dir.display());
        }
    }
    let session = NetworkSession::new(data.to_str(), cache.to_str());
    if let Some(cookies) = session.cookie_manager() {
        cookies.set_accept_policy(CookieAcceptPolicy::NoThirdParty);
        if let Some(file) = data.join("cookies.sqlite").to_str() {
            cookies.set_persistent_storage(file, CookiePersistentStorage::Sqlite);
        }
    }
    session
}

/// En el chat: el login del propio chat pide al panel que conecte la cuenta (un solo inicio de
/// sesión para todo); un clic en un enlace o una ventana nueva se
/// abren en el navegador del sistema (en Flatpak, por el portal OpenURI). Devuelve si se ha
/// decidido aquí.
fn chat_policy(
    inner: &Weak<Inner>,
    web: &WebView,
    decision: &PolicyDecision,
    kind: PolicyDecisionType,
) -> bool {
    let Some((uri, link)) = navigation(decision, kind) else {
        return false;
    };
    if is_login(&uri) {
        decision.ignore();
        if let Some(inner) = inner.upgrade() {
            let open = inner.activation.borrow().as_ref().map(|(w, _)| w.clone());
            match open {
                Some(window) => window.present(),
                None => (inner.events)(ViewerEvent::LoginRequested),
            }
        }
        return true;
    }
    if !link {
        return false;
    }
    decision.ignore();
    open_outside(web, &uri);
    true
}

/// En la ventana de activación se navega por Twitch (login, código, autorización); lo demás se
/// abre fuera.
fn activation_policy(web: &WebView, decision: &PolicyDecision, kind: PolicyDecisionType) -> bool {
    let Some((uri, link)) = navigation(decision, kind) else {
        return false;
    };
    if is_twitch(&uri) {
        if kind == PolicyDecisionType::NewWindowAction {
            decision.ignore();
            web.load_uri(&uri);
            return true;
        }
        return false;
    }
    if !link {
        return false;
    }
    decision.ignore();
    open_outside(web, &uri);
    true
}

/// URI de una navegación y si la pidió el usuario (clic en un enlace o ventana nueva).
fn navigation(decision: &PolicyDecision, kind: PolicyDecisionType) -> Option<(String, bool)> {
    let nav = decision.downcast_ref::<NavigationPolicyDecision>()?;
    let action = nav.navigation_action()?;
    let uri = action.request().and_then(|r| r.uri())?.to_string();
    let link = match kind {
        PolicyDecisionType::NewWindowAction => true,
        PolicyDecisionType::NavigationAction => {
            action.navigation_type() == NavigationType::LinkClicked
        }
        _ => return None,
    };
    Some((uri, link))
}

fn open_outside(web: &WebView, uri: &str) {
    if !(uri.starts_with("https://") || uri.starts_with("http://")) {
        return;
    }
    let parent = web.root().and_downcast::<gtk::Window>();
    gtk::UriLauncher::new(uri).launch(parent.as_ref(), None::<&gio::Cancellable>, |r| {
        if let Err(e) = r {
            eprintln!("[tomate] abrir un enlace del chat: {e}");
        }
    });
}

/// Host y ruta de una URL HTTPS.
fn host_path(uri: &str) -> Option<(String, &str)> {
    let rest = uri.strip_prefix("https://")?;
    let (host, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    Some((host.to_ascii_lowercase(), path))
}

fn is_twitch(uri: &str) -> bool {
    host_path(uri).is_some_and(|(host, _)| host == "twitch.tv" || host.ends_with(".twitch.tv"))
}

/// Portada de Twitch, adonde lleva a veces tras iniciar sesión.
fn is_home(uri: &str) -> bool {
    host_path(uri).is_some_and(|(host, path)| {
        matches!(host.as_str(), "www.twitch.tv" | "twitch.tv")
            && matches!(path.split(['?', '#']).next(), Some("" | "/"))
    })
}

/// Páginas de inicio de sesión o de registro de Twitch.
fn is_login(uri: &str) -> bool {
    let Some((host, path)) = host_path(uri) else {
        return false;
    };
    let page = Path::new(path.split(['?', '#']).next().unwrap_or(""));
    match host.as_str() {
        "www.twitch.tv" | "twitch.tv" | "m.twitch.tv" => {
            page.starts_with("/login") || page.starts_with("/signup")
        }
        "passport.twitch.tv" => true,
        _ => false,
    }
}
