// SPDX-License-Identifier: MIT
//! Contextes de périphérique (§6.2), en 32 ou 64 octets selon CSZ.
use crate::memoire::Dma;

/// Type d'endpoint de contrôle (§6.2.3, champ EP Type).
pub const EP_CONTROLE: u32 = 4;

#[derive(Clone, Copy)]
pub struct Geometrie {
    /// Taille d'un contexte : 32 ou 64 octets.
    pub t: usize,
}

impl Geometrie {
    pub fn sortie(&self) -> usize {
        32 * self.t
    }
    pub fn entree(&self) -> usize {
        33 * self.t
    }
    /// Contexte d'entrée : contrôle à 0, slot à 1, endpoint DCI à DCI+1.
    pub fn e_controle(&self) -> usize {
        0
    }
    pub fn e_slot(&self) -> usize {
        self.t
    }
    pub fn e_ep(&self, dci: u8) -> usize {
        self.t * (dci as usize + 1)
    }
    /// Contexte de sortie : slot à 0, endpoint DCI à DCI.
    pub fn s_ep(&self, dci: u8) -> usize {
        self.t * dci as usize
    }
}

/// Remplit un contexte d'entrée pour Address Device : A0 (slot) et A1 (EP0).
/// `tt` : slot et port du hub High Speed qui traduit (§6.2.2), ou zéros.
#[allow(clippy::too_many_arguments)]
pub fn adresser(g: Geometrie, e: &Dma, port: u8, vitesse: u8, route: u32, tt: (u8, u8), mps0: u16, ep0: u64, dcs: bool) {
    e.effacer();
    let c = g.e_controle();
    e.ecrire32(c, 0); // drop
    e.ecrire32(c + 4, 0b11); // add A0 | A1
    let s = g.e_slot();
    e.ecrire32(s, (route & 0xf_ffff) | (vitesse as u32 & 0xf) << 20 | 1 << 27);
    e.ecrire32(s + 4, (port as u32) << 16);
    e.ecrire32(s + 8, tt.0 as u32 | (tt.1 as u32) << 8);
    ecrire_ep0(g, e, mps0, ep0, dcs);
}

fn ecrire_ep0(g: Geometrie, e: &Dma, mps0: u16, ep0: u64, dcs: bool) {
    let p = g.e_ep(1);
    e.ecrire32(p, 0);
    e.ecrire32(p + 4, 3 << 1 | EP_CONTROLE << 3 | (mps0 as u32) << 16); // CErr=3
    e.ecrire64(p + 8, ep0 | dcs as u64);
    e.ecrire32(p + 16, 8); // longueur moyenne des TRB
}

/// Contexte d'entrée pour Evaluate Context : nouvelle taille de paquet EP0.
pub fn evaluer_mps0(g: Geometrie, e: &Dma, mps0: u16) {
    let c = g.e_controle();
    e.ecrire32(c, 0);
    e.ecrire32(c + 4, 0b10); // A1
    let p = g.e_ep(1);
    let d1 = e.lire32(p + 4);
    e.ecrire32(p + 4, (d1 & 0xffff) | (mps0 as u32) << 16);
}

/// État du slot dans le contexte de sortie (§6.2.2) : 0 désactivé,
/// 1 par défaut, 2 adressé, 3 configuré.
pub fn etat_slot(s: &Dma) -> u8 {
    (s.lire32(12) >> 27) as u8
}
/// Adresse USB attribuée par le contrôleur.
pub fn adresse_usb(s: &Dma) -> u8 {
    s.lire32(12) as u8
}
/// État de l'EP0 (§6.2.3) : 1 actif, 2 arrêté (halted), 3 stoppé.
pub fn etat_ep(g: Geometrie, s: &Dma, dci: u8) -> u8 {
    (s.lire32(g.s_ep(dci)) & 7) as u8
}

/// Prépare une commande Configure Endpoint : A0, plus les endpoints
/// `ajouts`. Le slot reprend le contexte de sortie, `entrees` compte les
/// contextes valides (Context Entries).
pub fn reprendre_slot(g: Geometrie, e: &Dma, s: &Dma, ajouts: u32, entrees: u8) {
    e.effacer();
    e.ecrire32(4, 1 | ajouts);
    for k in (0..g.t).step_by(4) {
        e.ecrire32(g.e_slot() + k, s.lire32(k));
    }
    let s0 = e.lire32(g.e_slot());
    e.ecrire32(g.e_slot(), (s0 & 0x07ff_ffff) | (entrees as u32) << 27);
    e.ecrire32(g.e_slot() + 12, 0); // champs de sortie remis à zéro
}
/// Marque le slot comme hub : ports et temps de réflexion du TT, TT unique.
pub fn marquer_hub(g: Geometrie, e: &Dma, ports: u8, ttt: u8) {
    let s = g.e_slot();
    e.ecrire32(s, (e.lire32(s) & !(1 << 25)) | 1 << 26);
    e.ecrire32(s + 4, (e.lire32(s + 4) & 0x00ff_ffff) | (ports as u32) << 24);
    e.ecrire32(s + 8, (e.lire32(s + 8) & !(3 << 16)) | (ttt as u32) << 16);
}
/// Contexte d'un endpoint Bulk ou Interrupt (§6.2.3).
pub fn endpoint(g: Geometrie, e: &Dma, ep: &crate::usb::Endpoint, vitesse: u8, anneau: u64, dcs: bool) {
    use crate::usb::EP_INTERRUPT;
    let int = ep.type_ == EP_INTERRUPT;
    let type_ = ep.type_ as u32 + if ep.entrant() { 4 } else { 0 };
    let charge = ep.mps as u32 * (ep.rafale as u32 + 1);
    let p = g.e_ep(ep.dci());
    e.ecrire32(p, if int { (intervalle(ep.intervalle, vitesse) as u32) << 16 } else { 0 });
    e.ecrire32(p + 4, 3 << 1 | type_ << 3 | (ep.rafale as u32) << 8 | (ep.mps as u32) << 16);
    e.ecrire64(p + 8, anneau | dcs as u64);
    e.ecrire32(p + 16, if int { charge << 16 | charge } else { 3072 });
}
/// Contexte d'un endpoint Bulk à flux (§6.2.3) : tableau primaire de quatre
/// entrées, flux 1 à 3, sans tableau secondaire.
pub fn endpoint_a_flux(g: Geometrie, e: &Dma, ep: &crate::usb::Endpoint, vitesse: u8, tableau: u64) {
    endpoint(g, e, ep, vitesse, tableau, false);
    e.ecrire32(g.e_ep(ep.dci()), 1 << 15 | 1 << 10);
}
/// Exposant de l'intervalle en unités de 125 µs (§6.2.3.6).
pub fn intervalle(b: u8, vitesse: u8) -> u8 {
    use crate::registres::{FULL, LOW};
    let b = b.max(1);
    if matches!(vitesse, FULL | LOW) {
        ((b as u32 * 8).ilog2() as u8).clamp(3, 10)
    } else {
        b.min(16) - 1
    }
}
