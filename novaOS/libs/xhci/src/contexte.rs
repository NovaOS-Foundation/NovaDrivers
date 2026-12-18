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
pub fn adresser(g: Geometrie, e: &Dma, port: u8, vitesse: u8, route: u32, mps0: u16, ep0: u64, dcs: bool) {
    e.effacer();
    let c = g.e_controle();
    e.ecrire32(c, 0); // drop
    e.ecrire32(c + 4, 0b11); // add A0 | A1
    let s = g.e_slot();
    e.ecrire32(s, (route & 0xf_ffff) | (vitesse as u32 & 0xf) << 20 | 1 << 27);
    e.ecrire32(s + 4, (port as u32) << 16);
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
