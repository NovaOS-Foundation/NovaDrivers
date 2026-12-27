// SPDX-License-Identifier: MIT
//! Clés et disques USB : protocoles de transport, commandes SCSI et dépôt des
//! journaux de démarrage.
//!
//! Un support annonce ce qu'il veut : chaque longueur, chaque numéro et chaque
//! adresse qui en vient est vérifié avant de servir. L'écriture n'est offerte
//! que par [`depot::deposer`], dans un emplacement vierge de NOVALOGS, et par
//! [`comptes::ecrire`], dans la partition des comptes, et par [`fichiers::ecrire`],
//! dans celle des fichiers ; aucune fonction publique n'écrit hors de ces partitions.
use crate::Erreur;

pub mod bot;
pub mod comptes;
pub mod depot;
pub mod fichiers;
pub mod novalogs;
pub mod scsi;
pub mod sha256;
pub mod uas;

pub const SECTEUR: usize = 512;
/// Un transfert tient dans la page d'un endpoint.
pub const TRANSFERT: usize = 4096;

/// Endpoint d'un support, par rôle, dans l'ordre de [`crate::usb::Support`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voie {
    Entree,
    Sortie,
    /// UAS seulement.
    Commandes,
    Etats,
}

/// Transferts d'un support admis. Un seul en vol par voie. La liaison borne
/// chaque attente et rend `Deconnecte` après un retrait.
pub trait Tuyaux {
    fn recevoir(&mut self, v: Voie, longueur: usize) -> Result<(), Erreur>;
    fn emettre(&mut self, v: Voie, octets: &[u8]) -> Result<(), Erreur>;
    /// Fin du transfert de cette voie : octets réellement passés.
    fn attendre(&mut self, v: Voie, lecture: &mut [u8]) -> Result<usize, Erreur>;
    /// Lève un arrêt (Stall) des deux côtés.
    fn lever(&mut self, v: Voie) -> Result<(), Erreur>;
    fn pause_ms(&mut self, ms: u32) -> Result<(), Erreur>;
}

pub enum Donnees<'a> {
    Rien,
    Entree(&'a mut [u8]),
    Sortie(&'a [u8]),
}
impl Donnees<'_> {
    pub fn longueur(&self) -> usize {
        match self {
            Self::Rien => 0,
            Self::Entree(b) => b.len(),
            Self::Sortie(b) => b.len(),
        }
    }
}

/// Clé de sense, ASC et ASCQ.
pub type Sense = [u8; 3];

/// Fin d'une commande dont tout l'échange a été cohérent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Issue {
    pub reussie: bool,
    /// Octets passés, comptés par le contrôleur et confirmés par le support.
    pub octets: usize,
    /// Fourni par les protocoles qui le joignent à l'état.
    pub sense: Option<Sense>,
}

/// Protocole qui porte une commande SCSI et ses données.
pub trait Protocole {
    fn executer(&mut self, cdb: &[u8], d: Donnees) -> Result<Issue, Motif>;
    fn pause_ms(&mut self, ms: u32) -> Result<(), Motif>;
}

impl<P: Protocole> Protocole for &mut P {
    fn executer(&mut self, cdb: &[u8], d: Donnees) -> Result<Issue, Motif> {
        (**self).executer(cdb, d)
    }
    fn pause_ms(&mut self, ms: u32) -> Result<(), Motif> {
        (**self).pause_ms(ms)
    }
}

/// Pourquoi un support est abandonné. Le nombre seul passe au noyau, qui a sa
/// propre phrase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Motif {
    Retire = 1,
    /// Délai, erreur de transaction ou arrêt inattendu.
    Transport = 2,
    /// État, numéro ou longueur qui contredit la demande.
    Reponse = 3,
    PasUnDisque = 4,
    JamaisPret = 5,
    /// Secteurs autres que 512 octets.
    Secteurs = 6,
    Capacite = 7,
    /// Table de partitions absente ou incohérente.
    Partitions = 8,
    /// Un autre support que celui du démarrage.
    AutreSupport = 9,
    SansNovalogs = 10,
    Volume = 11,
    Plein = 12,
    Protege = 13,
    LectureRefusee = 14,
    EcritureRefusee = 15,
    Relecture = 16,
    /// Demande interne hors de ce qui est permis.
    Bornes = 17,
    /// Rien à écrire, ou journal du noyau indisponible.
    SansJournal = 18,
    /// Endpoints qui ne sont pas ceux d'un support.
    Interface = 19,
}
impl From<Erreur> for Motif {
    fn from(e: Erreur) -> Self {
        if e == Erreur::Deconnecte { Self::Retire } else { Self::Transport }
    }
}
