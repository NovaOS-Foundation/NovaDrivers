// SPDX-License-Identifier: MIT
//! Cœur xHCI de NovaOS (v0.26.0, lot 1).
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
pub mod contexte;
pub mod controleur;
pub mod memoire;
pub mod registres;
pub mod trb;
pub mod usb;

pub use controleur::{Controleur, Peripherique};
pub use memoire::{Dma, Materiel};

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
    /// Mémoire DMA refusée par le fournisseur.
    Memoire,
}
