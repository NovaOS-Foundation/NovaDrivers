// SPDX-License-Identifier: MIT
//! Échange d'une commande avec la carte à puce d'une clé de sécurité, par messages CCID
//! (USB CCID 1.1 §6). La commande et sa réponse, ISO 7816-4, ne sont pas lues ici, à une
//! exception près : un SELECT remet d'abord la carte à zéro. Un code PIN donné avant lui ne
//! vaut donc plus rien, même si celui qui l'a donné n'a pas pu finir.
//!
//! Automate pur, essayé sur l'hôte. Chaque message a son rang : la réponse d'un échange
//! abandonné ne peut pas passer pour celle d'un autre.
use crate::cle::{Motif, Suite};

/// Un paquet Bulk à pleine vitesse, ou plusieurs.
pub const PAQUET_MAX: usize = 512;
/// Commande courte complète : en-tête, longueur, 255 octets, longueur attendue.
pub const COMMANDE_MAX: usize = 261;
/// Réponse courte : 256 octets et l'état.
pub const REPONSE_MAX: usize = 258;
const TETE: usize = 10;
pub const MESSAGE_MAX: usize = TETE + COMMANDE_MAX;

const SELECT: u8 = 0xa4;
const ALLUMER: u8 = 0x62;
const ETEINDRE: u8 = 0x63;
const PORTER: u8 = 0x6f;
const DONNEES: u8 = 0x80;
const ETAT: u8 = 0x81;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Eteindre,
    Allumer,
    Porter,
    Close,
}

pub struct Echange {
    phase: Phase,
    /// Le message de cette phase est parti.
    parti: bool,
    rang: u8,
    commande: [u8; COMMANDE_MAX],
    n: usize,
    message: [u8; TETE + REPONSE_MAX],
    recus: usize,
}

impl Echange {
    pub const fn neuf() -> Self {
        Self { phase: Phase::Close, parti: false, rang: 0, commande: [0; COMMANDE_MAX], n: 0, message: [0; TETE + REPONSE_MAX], recus: 0 }
    }
    /// `remplir` pose la commande. Faux si sa longueur ne convient pas.
    pub fn commencer(&mut self, n: usize, remplir: impl FnOnce(&mut [u8]) -> bool) -> bool {
        self.oublier();
        if !(4..=COMMANDE_MAX).contains(&n) || !remplir(&mut self.commande[..n]) {
            return false;
        }
        (self.n, self.parti) = (n, false);
        self.phase = if self.commande[1] == SELECT { Phase::Eteindre } else { Phase::Porter };
        true
    }
    /// Commande et réponse effacées : elles portent un code PIN ou un secret.
    pub fn oublier(&mut self) {
        self.phase = Phase::Close;
        self.commande.fill(0);
        self.message.fill(0);
        self.recus = 0;
    }
    /// Clé sans carte à puce : répond à sa place qu'elle n'a pas l'application (ISO 7816-4, 6A82).
    pub fn absente(&mut self) -> usize {
        self.oublier();
        self.message[TETE..TETE + 2].copy_from_slice(&[0x6a, 0x82]);
        self.recus = TETE + 2;
        2
    }
    pub fn en_cours(&self) -> bool {
        self.phase != Phase::Close
    }
    pub fn reponse(&self) -> &[u8] {
        &self.message[TETE.min(self.recus)..self.recus]
    }

    /// Prochain message, un seul à la fois. Rend sa longueur, zéro s'il faut attendre.
    pub fn a_emettre(&mut self, m: &mut [u8; MESSAGE_MAX]) -> usize {
        if self.parti || !self.en_cours() {
            return 0;
        }
        let (genre, corps) = match self.phase {
            Phase::Eteindre => (ETEINDRE, 0),
            Phase::Allumer => (ALLUMER, 0),
            _ => (PORTER, self.n),
        };
        self.rang = self.rang.wrapping_add(1);
        (self.parti, self.recus) = (true, 0);
        m[..TETE].fill(0);
        m[0] = genre;
        m[1..5].copy_from_slice(&(corps as u32).to_le_bytes());
        m[6] = self.rang;
        m[TETE..TETE + corps].copy_from_slice(&self.commande[..corps]);
        TETE + corps
    }
    /// Paquet reçu. `fin` : plus court que le plus grand possible, il termine son message.
    pub fn recevoir(&mut self, p: &[u8], fin: bool) -> Suite {
        let s = self.lire(p, fin);
        if matches!(s, Suite::Finie(_) | Suite::Echec(_)) {
            self.phase = Phase::Close;
        }
        s
    }
    fn lire(&mut self, p: &[u8], fin: bool) -> Suite {
        if !self.en_cours() || p.is_empty() && self.recus == 0 {
            return Suite::EnCours;
        }
        let Some(place) = self.message.get_mut(self.recus..self.recus + p.len()) else { return Suite::Echec(Motif::Trame) };
        place.copy_from_slice(p);
        self.recus += p.len();
        let m = &self.message;
        let entier = self.recus >= TETE && {
            let corps = u32::from_le_bytes([m[1], m[2], m[3], m[4]]) as usize;
            if corps > REPONSE_MAX || self.recus > TETE + corps {
                return Suite::Echec(Motif::Trame);
            }
            self.recus == TETE + corps
        };
        if !entier {
            return if fin { Suite::Echec(Motif::Trame) } else { Suite::EnCours };
        }
        // Réponse d'un échange abandonné, ou demande de temps : la suivante arrive.
        if !self.parti || m[6] != self.rang || m[7] >> 6 == 2 {
            self.recus = 0;
            return Suite::EnCours;
        }
        let attendu = if self.phase == Phase::Eteindre { ETAT } else { DONNEES };
        if m[0] != attendu || m[5] != 0 {
            return Suite::Echec(Motif::Trame);
        }
        // Une carte déjà éteinte peut le refuser : l'allumage dira ce qu'il en est.
        if m[7] >> 6 != 0 && self.phase != Phase::Eteindre {
            return Suite::Echec(Motif::Refus);
        }
        self.parti = false;
        self.phase = match self.phase {
            Phase::Eteindre => Phase::Allumer,
            Phase::Allumer => Phase::Porter,
            // Au moins l'état, sans suite dans un autre message.
            _ if self.recus < TETE + 2 || m[9] != 0 => return Suite::Echec(Motif::Trame),
            _ => return Suite::Finie(self.recus - TETE),
        };
        Suite::EnCours
    }
}
