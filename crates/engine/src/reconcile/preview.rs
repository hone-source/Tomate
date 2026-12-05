//! Reconciliación de la rama de vista previa (sección 10).

use tomate_protocol::engine::{EngineSpec, ObjectRef, ObjectState};

use super::Engine;
use crate::ctx::log;

impl Engine {
    /// La rama de vista previa existe mientras el núcleo la pide y hay canal con la app.
    pub(super) fn reconcile_preview(&mut self, spec: &EngineSpec) {
        let p = &spec.preview;
        let link = self.ctx.preview.lock().unwrap().is_some();
        let want = (p.enabled && p.width > 0 && p.height > 0 && p.fps > 0)
            .then_some((p.width, p.height, p.fps));
        let Some(prod) = self.prod.as_mut() else {
            return;
        };
        let (want, idle) = match want {
            None => (None, ObjectState::Inactive),
            Some(_) if !link => (
                None,
                ObjectState::Waiting {
                    reason: "sin canal con la app".into(),
                },
            ),
            // Falló hace poco: sigue retirada hasta el reintento.
            Some(_) if !self.preview_retry.due(p.rev) => return,
            Some(w) => (Some(w), ObjectState::Ok),
        };
        match prod.set_preview(&self.ctx, want) {
            Ok(()) => {
                if want.is_some() {
                    self.preview_retry.started();
                }
                self.report(ObjectRef::Preview, p.rev, idle);
            }
            Err(reason) => {
                log(format!("vista previa: {reason}"));
                self.preview_retry.fail(p.rev);
                self.report(ObjectRef::Preview, p.rev, ObjectState::Failed { reason });
            }
        }
    }
}
