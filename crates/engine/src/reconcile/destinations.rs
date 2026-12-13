//! Reconciliación de los destinos: lanza o para el supervisor de cada uno según el spec y las
//! stream keys recibidas, y mantiene en `P` solo las ramas de codificación en uso (regla 13).

use std::collections::HashSet;
use std::time::Duration;

use tomate_protocol::engine::{DestinationState, EngineSpec, Id, ObjectRef, ObjectState};

use super::Engine;
use crate::destinations::{self, DEFAULT_MAX_BACKOFF, DestParams};
use crate::production::AudioMix;

impl Engine {
    pub(super) fn reconcile_destinations(&mut self, spec: &EngineSpec) {
        let gone: Vec<Id> = self
            .dests
            .keys()
            .filter(|id| !spec.destinations.iter().any(|d| &d.id == *id))
            .cloned()
            .collect();
        for id in gone {
            self.dests.remove(&id).unwrap().stop();
        }

        for d in &spec.destinations {
            let object = ObjectRef::Destination(d.id.clone());
            let profile = spec.profiles.iter().find(|p| p.id == d.profile);
            let want = match profile {
                _ if !d.enabled => Err(ObjectState::Inactive),
                None => Err(ObjectState::Waiting {
                    reason: format!("perfil desconocido «{}»", d.profile),
                }),
                Some(_) if d.uses_key && !self.keys.contains_key(&d.id) => {
                    Err(ObjectState::Waiting {
                        reason: "falta la stream key".into(),
                    })
                }
                Some(p) => Ok((p.video.clone(), p.audio.clone())),
            };
            if let Some(h) = self.dests.get(&d.id) {
                let same = want
                    .as_ref()
                    .is_ok_and(|(v, a)| *v == h.venc && *a == h.aenc && h.rev == d.rev);
                if !same {
                    self.dests.remove(&d.id).unwrap().stop();
                }
            }
            match want {
                Err(state) => self.report(object, d.rev, state),
                Ok(_) if self.dests.contains_key(&d.id) => {}
                Ok((venc, aenc)) => {
                    let prod = self.prod.as_mut().unwrap();
                    if let Err(reason) = prod
                        .ensure_video(&venc)
                        .and_then(|_| prod.ensure_audio(&aenc, AudioMix::Program))
                        .and_then(|_| match d.vod_track {
                            true => prod.ensure_audio(&aenc, AudioMix::Vod),
                            false => Ok(()),
                        })
                    {
                        self.report(object, d.rev, ObjectState::Failed { reason });
                        continue;
                    }
                    let params = DestParams {
                        id: d.id.clone(),
                        rev: d.rev,
                        url: d.url.clone(),
                        key: if d.uses_key {
                            self.keys.get(&d.id).cloned()
                        } else {
                            None
                        },
                        venc,
                        aenc,
                        vod: d.vod_track,
                        max_backoff: d
                            .reconnect_max_s
                            .map_or(DEFAULT_MAX_BACKOFF, |s| Duration::from_secs(s.into())),
                    };
                    let handle = destinations::spawn(
                        self.ctx.clone(),
                        prod.router.clone(),
                        prod.base_time,
                        params,
                    );
                    self.dests.insert(d.id.clone(), handle);
                    // El hilo del destino reporta su estado; esto solo sirve para que un
                    // `Inactive` posterior no se tome por repetido.
                    self.reported.insert(
                        object,
                        (
                            d.rev,
                            ObjectState::Destination(DestinationState::Connecting { attempt: 0 }),
                        ),
                    );
                }
            }
        }

        let used_v: HashSet<_> = self.dests.values().map(|h| h.venc.clone()).collect();
        let mut used_a: HashSet<_> = self
            .dests
            .values()
            .map(|h| (h.aenc.clone(), AudioMix::Program))
            .collect();
        used_a.extend(
            self.dests
                .values()
                .filter(|h| h.vod)
                .map(|h| (h.aenc.clone(), AudioMix::Vod)),
        );
        if let Some(prod) = self.prod.as_mut() {
            prod.retain_branches(&used_v, &used_a);
        }
        for p in &spec.profiles {
            self.report(ObjectRef::Profile(p.id.clone()), p.rev, ObjectState::Ok);
        }
    }
}
