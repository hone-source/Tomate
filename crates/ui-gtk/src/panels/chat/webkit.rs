//! Visor del chat con WebKitGTK: el chat emergente de Twitch en una sesión efímera, así que no se
//! inicia sesión ni se guarda nada entre arranques. Es el único módulo que usa `webkit6` (regla
//! 16). Los enlaces se abren en el navegador del sistema en vez de navegar dentro del panel.

use gtk::prelude::*;
use gtk::{gdk, gio};
use webkit6::prelude::*;
use webkit6::{
    NavigationPolicyDecision, NavigationType, NetworkSession, PolicyDecision, PolicyDecisionType,
    WebProcessTerminationReason, WebView,
};

use super::{Viewer, ViewerEvent};

/// Fondo de la vista mientras carga, el del chat oscuro de Twitch (evita un destello blanco).
const LOADING_BACKGROUND: gdk::RGBA = gdk::RGBA::new(0.094, 0.094, 0.106, 1.0);

pub(super) struct WebKitViewer {
    web: WebView,
    widget: gtk::Widget,
}

impl WebKitViewer {
    /// Vista web con su propia sesión efímera: sin cookies ni caché en disco.
    pub(super) fn new(events: impl Fn(ViewerEvent) + 'static) -> WebKitViewer {
        let session = NetworkSession::new_ephemeral();
        let web = WebView::builder().network_session(&session).build();
        web.set_hexpand(true);
        web.set_vexpand(true);
        web.set_background_color(&LOADING_BACKGROUND);
        web.connect_decide_policy(open_outside);
        web.connect_web_process_terminated(move |_, reason| {
            if reason != WebProcessTerminationReason::TerminatedByApi {
                events(ViewerEvent::Failed);
            }
        });
        let widget = web.clone().upcast();
        WebKitViewer { web, widget }
    }
}

impl Viewer for WebKitViewer {
    fn widget(&self) -> &gtk::Widget {
        &self.widget
    }

    fn show(&self, channel: &str) {
        self.web.load_uri(&format!(
            "https://www.twitch.tv/popout/{channel}/chat?popout=&darkpopout"
        ));
    }

    fn clear(&self) {
        self.web.load_uri("about:blank");
    }

    /// Tras una caída, WebKit relanza el proceso web al recargar.
    fn reload(&self) {
        self.web.reload();
    }
}

/// Un clic en un enlace o una ventana nueva no navegan dentro del panel: se abren en el navegador
/// del sistema (en Flatpak, por el portal OpenURI). Devuelve si se ha decidido aquí.
fn open_outside(web: &WebView, decision: &PolicyDecision, kind: PolicyDecisionType) -> bool {
    let Some(nav) = decision.downcast_ref::<NavigationPolicyDecision>() else {
        return false;
    };
    let Some(action) = nav.navigation_action() else {
        return false;
    };
    let outside = match kind {
        PolicyDecisionType::NewWindowAction => true,
        PolicyDecisionType::NavigationAction => {
            action.navigation_type() == NavigationType::LinkClicked
        }
        _ => false,
    };
    if !outside {
        return false;
    }
    decision.ignore();
    let uri = action.request().and_then(|r| r.uri());
    if let Some(uri) = uri.filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
        let parent = web.root().and_downcast::<gtk::Window>();
        gtk::UriLauncher::new(&uri).launch(parent.as_ref(), None::<&gio::Cancellable>, |r| {
            if let Err(e) = r {
                eprintln!("[tomate] abrir un enlace del chat: {e}");
            }
        });
    }
    true
}
