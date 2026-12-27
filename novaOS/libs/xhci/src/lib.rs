// SPDX-License-Identifier: MIT
//! Cœur xHCI de NovaOS (v0.26.0, lots 1 et 2).
//!
//! Bibliothèque `no_std` sans allocation ni dépendance. Elle ne touche au
//! matériel que par le trait [`Materiel`] : registres relatifs au BAR0,
//! mémoire DMA désignée par IOVA, attente bornée. Elle ne connaît aucune
//! adresse physique et refuse tout événement qui désigne une adresse qu'elle
//! n'a pas elle-même publiée.
//!
//! Référence : eXtensible Host Controller Interface for USB, révision 1.2
//! (Intel, mai 2019), §4.2 (initialisation), §4.3 (énumération), §4.6
//! (commandes), §4.9 (anneaux), §6 (structures), §7.1 (Legacy Support).
#![no_std]

pub mod anneau;
pub mod carte;
pub mod cle;
pub mod contexte;
pub mod controleur;
pub mod epreuve;
pub mod memoire;
pub mod pile;
pub mod politique;
pub mod registres;
pub mod stockage;
pub mod trb;
pub mod usb;

pub use controleur::{Controleur, Peripherique};
pub use memoire::{Dma, Materiel};
pub use pile::{Appareil, Avis, Pile};
pub use politique::Politique;

/// Erreurs du cœur. Aucune n'est silencieuse : chaque refus est remonté.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Erreur {
    /// Délai dépassé ; le libellé nomme l'attente.
    Delai(&'static str),
    /// USBSTS signale HSE ou HCE (valeur brute).
    Controleur(u32),
    /// Code de complétion xHCI inattendu.
    Completion(u8),
    /// Point d'arrêt (Stall) ; l'endpoint a été réarmé.
    Stall,
    /// Contrôleur, port ou périphérique hors de ce que le cœur accepte.
    Refus(&'static str),
    /// L'appareil a été retiré ; son slot et ses transferts n'existent plus.
    Deconnecte,
    /// Mémoire DMA refusée par le fournisseur.
    Memoire,
}

impl Erreur {
    /// Le contrôleur lui-même ne répond plus : aucun appareil n'est en cause
    /// et rien ne prouve qu'il ait cessé d'accéder à la mémoire.
    pub fn fatale(&self) -> bool {
        matches!(self, Self::Controleur(_) | Self::Delai(DELAI_COMMANDE))
    }
}
/// Libellé du délai d'une commande, seul délai imputable au contrôleur.
pub const DELAI_COMMANDE: &str = "complétion de commande";
