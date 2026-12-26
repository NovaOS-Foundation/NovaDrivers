// SPDX-License-Identifier: MIT
//! USB Mass Storage, Bulk-Only Transport 1.0.
//!
//! Commande (CBW), données, état (CSW), l'un après l'autre. Une réponse
//! douteuse met fin à l'usage du support : aucune commande n'est rejouée ici,
//! car on ne sait plus ce qui a été écrit.
use super::{Donnees, Issue, Motif, Protocole, Tuyaux, Voie};
use crate::Erreur;

pub struct Bot<T: Tuyaux> {
    pub tuyaux: T,
    tag: u32,
    perdu: bool,
}

impl<T: Tuyaux> Bot<T> {
    pub fn neuf(tuyaux: T) -> Self {
        Self { tuyaux, tag: 0, perdu: false }
    }

    fn echanger(&mut self, cdb: &[u8], mut d: Donnees) -> Result<Issue, Motif> {
        let voulu = d.longueur();
        if !matches!(cdb.len(), 6 | 10) || voulu > super::TRANSFERT {
            return Err(Motif::Bornes);
        }
        self.tag = self.tag.checked_add(1).ok_or(Motif::Bornes)?;
        let mut cbw = [0u8; 31];
        cbw[..4].copy_from_slice(b"USBC");
        cbw[4..8].copy_from_slice(&self.tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&(voulu as u32).to_le_bytes());
        cbw[12] = if matches!(d, Donnees::Entree(_)) { 0x80 } else { 0 };
        cbw[14] = cdb.len() as u8;
        cbw[15..15 + cdb.len()].copy_from_slice(cdb);
        let t = &mut self.tuyaux;
        t.emettre(Voie::Sortie, &cbw)?;
        if t.attendre(Voie::Sortie, &mut [])? != cbw.len() {
            return Err(Motif::Reponse);
        }
        // Un arrêt en phase de données est une réponse permise (§6.7.2 et
        // §6.7.3) : l'état qui suit dit si la commande a échoué.
        let octets = match &mut d {
            Donnees::Rien => 0,
            Donnees::Entree(b) => {
                t.recevoir(Voie::Entree, b.len())?;
                match t.attendre(Voie::Entree, b) {
                    Err(Erreur::Stall) => {
                        t.lever(Voie::Entree)?;
                        0
                    }
                    r => r?,
                }
            }
            Donnees::Sortie(b) => {
                t.emettre(Voie::Sortie, b)?;
                match t.attendre(Voie::Sortie, &mut []) {
                    Err(Erreur::Stall) => {
                        t.lever(Voie::Sortie)?;
                        0
                    }
                    r => r?,
                }
            }
        };
        let mut csw = [0u8; 13];
        t.recevoir(Voie::Entree, csw.len())?;
        let n = match t.attendre(Voie::Entree, &mut csw) {
            Err(Erreur::Stall) => {
                // Une seule reprise de l'état (§5.3.3.1).
                t.lever(Voie::Entree)?;
                t.recevoir(Voie::Entree, csw.len())?;
                t.attendre(Voie::Entree, &mut csw)?
            }
            r => r?,
        };
        let mot = |o: usize| u32::from_le_bytes([csw[o], csw[o + 1], csw[o + 2], csw[o + 3]]);
        let reste = mot(8) as usize;
        if n != csw.len() || csw[..4] != *b"USBS" || mot(4) != self.tag || csw[12] > 1 || reste > voulu {
            return Err(Motif::Reponse);
        }
        // Le plus petit des deux comptes : un support qui complète ses données
        // de zéros l'avoue ici, et un secteur manquant ne passe pas pour vierge.
        Ok(Issue { reussie: csw[12] == 0, octets: octets.min(voulu - reste), sense: None })
    }
}

impl<T: Tuyaux> Protocole for Bot<T> {
    fn executer(&mut self, cdb: &[u8], d: Donnees) -> Result<Issue, Motif> {
        if self.perdu {
            return Err(Motif::Transport);
        }
        let r = self.echanger(cdb, d);
        self.perdu = r.is_err();
        r
    }
    fn pause_ms(&mut self, ms: u32) -> Result<(), Motif> {
        Ok(self.tuyaux.pause_ms(ms)?)
    }
}
