//! Sesión del portal de captura de pantalla. La abre el núcleo (no el motor): conserva el
//! `restore_token` y entrega al motor el remoto de PipeWire, que sobrevive a un reinicio del
//! motor sin volver a pedir permiso (sección 5). El permiso es persistente hasta que el usuario lo
//! revoque, y el token (de un solo uso: cada sesión devuelve otro) se guarda en la colección, así
//! que al abrir la app la pantalla vuelve sin diálogo.

use std::os::fd::OwnedFd;
use std::str::FromStr;

use ashpd::WindowIdentifier;
use ashpd::WindowIdentifierType;
use ashpd::desktop::PersistMode;
use ashpd::desktop::Session;
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};

/// Captura de pantalla abierta. La sesión del portal vive mientras viva este valor.
pub struct ScreenCapture {
    pub node_id: u32,
    /// Remoto de PipeWire de la sesión.
    pub remote: OwnedFd,
    /// Token para reabrir la misma selección sin diálogo.
    pub restore_token: Option<String>,
    proxy: Screencast,
    session: Session<Screencast>,
}

impl ScreenCapture {
    /// Pide una pantalla al portal. Con `restore_token`, el portal puede reutilizar la selección
    /// anterior sin mostrar el diálogo. `parent` es el identificador de la ventana de la UI
    /// (`wayland:<handle>` o `x11:<xid>`) de la que cuelga el diálogo.
    pub fn open(
        restore_token: Option<&str>,
        parent: Option<&str>,
    ) -> Result<ScreenCapture, String> {
        let parent = parent
            .and_then(|p| WindowIdentifierType::from_str(p).ok())
            .map(WindowIdentifier::from);
        ashpd::zbus::block_on(async {
            let proxy = Screencast::new().await.map_err(err)?;
            let session = proxy
                .create_session(Default::default())
                .await
                .map_err(err)?;
            proxy
                .select_sources(
                    &session,
                    SelectSourcesOptions::default()
                        .set_cursor_mode(CursorMode::EMBEDDED)
                        .set_sources(SourceType::MONITOR)
                        .set_multiple(false)
                        .set_restore_token(restore_token)
                        .set_persist_mode(PersistMode::ExplicitlyRevoked),
                )
                .await
                .map_err(err)?;
            let streams = proxy
                .start(&session, parent.as_ref(), Default::default())
                .await
                .map_err(err)?
                .response()
                .map_err(err)?;
            let node_id = streams
                .streams()
                .first()
                .ok_or("el portal no devolvió ninguna pantalla")?
                .pipe_wire_node_id();
            let restore_token = streams.restore_token().map(str::to_string);
            let remote = proxy
                .open_pipe_wire_remote(&session, Default::default())
                .await
                .map_err(err)?;
            Ok(ScreenCapture {
                node_id,
                remote,
                restore_token,
                proxy,
                session,
            })
        })
    }

    /// Cierra la sesión del portal.
    pub fn close(self) {
        let ScreenCapture { session, proxy, .. } = self;
        let _ = ashpd::zbus::block_on(session.close());
        drop(proxy);
    }
}

fn err(e: impl std::fmt::Display) -> String {
    format!("portal de pantalla: {e}")
}
