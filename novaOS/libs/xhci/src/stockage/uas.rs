// SPDX-License-Identifier: MIT
//! USB Attached SCSI (UASP, T10/2095-D), une commande à la fois.
//!
//! En USB 2, le support annonce sur la voie des états quand il attend les
//! données. En USB 3, un flux porte la commande entière : données et état sont
//! demandés d'avance. Comme en BOT, une réponse douteuse met fin à l'usage du
//! support.
use super::{Donnees, Issue, Motif, Protocole, Sense, TRANSFERT, Tuyaux, Voie};

const COMMANDE: u8 = 1;
const ETAT: u8 = 3;
const PRET_LIRE: u8 = 6;
const PRET_ECRIRE: u8 = 7;
/// En-tête d'un état et données de sense au plus.
const ETAT_MAX: usize = 16 + 252;

pub struct Uas<T: Tuyaux> {
    pub tuyaux: T,
    flux: bool,
    etiquette: u16,
    perdu: bool,
}

impl<T: Tuyaux> Uas<T> {
    /// `flux` : les voies sauf celle des commandes utilisent le flux 1.
    pub fn neuf(tuyaux: T, flux: bool) -> Self {
        Self { tuyaux, flux, etiquette: 0, perdu: false }
    }

    fn demander(&mut self, d: &Donnees) -> Result<(), Motif> {
        match d {
            Donnees::Rien => Ok(()),
            Donnees::Entree(b) => Ok(self.tuyaux.recevoir(Voie::Entree, b.len())?),
            Donnees::Sortie(b) => Ok(self.tuyaux.emettre(Voie::Sortie, b)?),
        }
    }
    fn finir(&mut self, d: &mut Donnees) -> Result<usize, Motif> {
        Ok(match d {
            Donnees::Rien => 0,
            Donnees::Entree(b) => self.tuyaux.attendre(Voie::Entree, b)?,
            Donnees::Sortie(_) => self.tuyaux.attendre(Voie::Sortie, &mut [])?,
        })
    }

    fn echanger(&mut self, cdb: &[u8], mut d: Donnees) -> Result<Issue, Motif> {
        if !matches!(cdb.len(), 6 | 10) || d.longueur() > TRANSFERT {
            return Err(Motif::Bornes);
        }
        // L'étiquette est le numéro du flux ; sans flux, elle change à chaque
        // commande et démasque une réponse en retard.
        self.etiquette = if self.flux { 1 } else { self.etiquette % 0xfffe + 1 };
        let etiquette = self.etiquette.to_be_bytes();
        let mut c = [0u8; 32];
        c[0] = COMMANDE;
        c[2..4].copy_from_slice(&etiquette);
        c[16..16 + cdb.len()].copy_from_slice(cdb);
        let vide = matches!(d, Donnees::Rien);
        self.tuyaux.recevoir(Voie::Etats, ETAT_MAX)?;
        if self.flux {
            self.demander(&d)?;
        }
        self.tuyaux.emettre(Voie::Commandes, &c)?;
        if self.tuyaux.attendre(Voie::Commandes, &mut [])? != c.len() {
            return Err(Motif::Reponse);
        }
        // Données déjà passées, si le support les a demandées.
        let mut passes = None;
        loop {
            let mut b = [0u8; ETAT_MAX];
            let n = self.tuyaux.attendre(Voie::Etats, &mut b)?;
            if n < 4 || b[2..4] != etiquette {
                return Err(Motif::Reponse);
            }
            let voulu = match d {
                Donnees::Rien => None,
                Donnees::Entree(_) => Some(PRET_LIRE),
                Donnees::Sortie(_) => Some(PRET_ECRIRE),
            };
            match b[0] {
                x if Some(x) == voulu && !self.flux && passes.is_none() => {
                    self.tuyaux.recevoir(Voie::Etats, ETAT_MAX)?;
                    self.demander(&d)?;
                    passes = Some(self.finir(&mut d)?);
                }
                ETAT if n >= 16 => {
                    let reussie = b[6] == 0;
                    if reussie && self.flux && !vide {
                        passes = Some(self.finir(&mut d)?);
                    }
                    // Un transfert demandé d'avance reste en vol après un
                    // échec : le support ne resservira pas.
                    self.perdu |= !reussie && self.flux && !vide;
                    let sense = (!reussie).then(|| lire_sense(&b[16..n]));
                    return Ok(Issue { reussie, octets: passes.unwrap_or(0), sense });
                }
                _ => return Err(Motif::Reponse),
            }
        }
    }
}

/// Formats fixe et à descripteurs (SPC-4 §4.5). Inconnu : aucune clé valide.
fn lire_sense(b: &[u8]) -> Sense {
    match b.first().map(|o| o & 0x7f) {
        Some(0x70 | 0x71) if b.len() >= 14 => [b[2] & 0xf, b[12], b[13]],
        Some(0x72 | 0x73) if b.len() >= 4 => [b[1] & 0xf, b[2], b[3]],
        _ => [0xff; 3],
    }
}

impl<T: Tuyaux> Protocole for Uas<T> {
    fn executer(&mut self, cdb: &[u8], d: Donnees) -> Result<Issue, Motif> {
        if self.perdu {
            return Err(Motif::Transport);
        }
        let r = self.echanger(cdb, d);
        self.perdu |= r.is_err();
        r
    }
    fn pause_ms(&mut self, ms: u32) -> Result<(), Motif> {
        Ok(self.tuyaux.pause_ms(ms)?)
    }
}
