// SPDX-License-Identifier: MIT
//! Clé de sécurité : porte à son interface FIDO les demandes du service des comptes, sans
//! bloquer les claviers. Le pilote voit passer des octets, dont aucun n'est un secret en
//! clair : la clé et le service chiffrent entre eux.
use super::{Noyau, cause, fil::*};
use xhci::cle::{Echange, Motif, PAQUET, Suite};
use xhci::politique::Fonction;
use xhci::{Appareil, Avis, Erreur, Pile};

/// Une clé qui travaille le dit dix fois par seconde.
const SILENCE_MS: u64 = 3000;
/// Un toucher attendu compris.
const DUREE_MS: u64 = 60_000;

pub struct Lecteur {
    /// Clé branchée, ses endpoints d'entrée et de sortie.
    cle: Option<(Appareil, u8, u8)>,
    echange: Echange,
    lecture: bool,
    envoi: bool,
    debut: u64,
    entendue: u64,
}

impl Lecteur {
    pub const fn neuf() -> Self {
        Self { cle: None, echange: Echange::neuf(), lecture: false, envoi: false, debut: 0, entendue: 0 }
    }
    /// Arrivée et départ de la clé. Un départ termine l'échange en cours.
    pub fn suivre(&mut self, hw: Noyau, a: &Avis) {
        match a {
            Avis::Arrivee(x, d, Fonction::Cle(i)) => {
                let [a, b] = [i.endpoints()[0], i.endpoints()[1]];
                let (entree, sortie) = if a.entrant() { (a, b) } else { (b, a) };
                self.cle = Some((*x, entree.dci(), sortie.dci()));
                (self.lecture, self.envoi) = (false, false);
                hw.avis(A_CLE, x.slot(), d.port, 0);
            }
            Avis::Depart(x) if self.cle.is_some_and(|(c, ..)| c == *x) => {
                self.finir(hw, Err(Motif::Partie));
                self.cle = None;
            }
            _ => {}
        }
    }
    pub fn commencer(&mut self, hw: Noyau) {
        let n = hw.appel(CLE_LIRE, 0, 0) as usize;
        let alea = hw.appel(HEURE, 0, 0);
        let pose = self.echange.commencer(alea ^ n as u64 ^ 0x4e6f_7661, n, |b| {
            for (rang, mot) in b.chunks_mut(8).enumerate() {
                mot.copy_from_slice(&hw.appel(CLE_LIRE, rang as u32 + 1, 0).to_le_bytes()[..mot.len()]);
            }
            true
        });
        (self.debut, self.entendue) = (alea, alea);
        if !pose || self.cle.is_none() {
            self.rendre(hw, Err(if pose { Motif::Partie } else { Motif::Trame }));
        }
    }
    pub fn annuler(&mut self) {
        self.echange.annuler();
    }
    fn finir(&mut self, hw: Noyau, r: Result<usize, Motif>) {
        if self.echange.en_cours() {
            self.rendre(hw, r);
        }
    }
    fn rendre(&mut self, hw: Noyau, r: Result<usize, Motif>) {
        let valeur = match r {
            Ok(n) => {
                for (rang, mot) in self.echange.reponse().chunks(8).enumerate() {
                    let mut m = [0; 8];
                    m[..mot.len()].copy_from_slice(mot);
                    hw.appel(CLE_POSER, rang as u32, u64::from_le_bytes(m));
                }
                n as u64
            }
            Err(m) => (m as u64) << 32,
        };
        self.echange.oublier();
        hw.avis(A_CLE_FAITE, self.cle.map_or(0, |(c, ..)| c.slot()), 0, valeur);
    }

    /// Fait avancer l'échange. Vrai si quelque chose a bougé.
    pub fn pas(&mut self, p: &mut Pile<Noyau>) -> Result<bool, Erreur> {
        let Some((cle, entree, sortie)) = self.cle.filter(|_| self.echange.en_cours()) else { return Ok(false) };
        let hw = p.c.hw;
        let r = self.echanger(p, cle, entree, sortie);
        let (bouge, issue) = match r {
            Ok(x) => x,
            Err(e) if e.fatale() => return Err(e),
            Err(e) => {
                hw.avis(A_INCIDENT, cle.slot(), 0, cause(&e));
                // Endpoints remis au repos ; s'ils ne le peuvent pas, la clé est à rebrancher.
                let remise = p.relancer(cle, entree, true).and_then(|()| p.relancer(cle, sortie, true));
                (self.lecture, self.envoi) = (false, false);
                if let Err(e) = remise && e.fatale() {
                    return Err(e);
                }
                (true, Some(Err(Motif::Partie)))
            }
        };
        let maintenant = hw.appel(HEURE, 0, 0);
        if bouge {
            self.entendue = maintenant;
        }
        let tard = maintenant - self.entendue > SILENCE_MS || maintenant - self.debut > DUREE_MS;
        if let Some(r) = issue.or(tard.then_some(Err(Motif::Delai))) {
            self.rendre(hw, r);
        }
        Ok(bouge)
    }
    fn echanger(&mut self, p: &mut Pile<Noyau>, cle: Appareil, entree: u8, sortie: u8) -> Result<(bool, Option<Result<usize, Motif>>), Erreur> {
        let mut bouge = false;
        if self.lecture {
            let mut b = [0; PAQUET];
            if let Some(r) = p.recolter(cle, entree, &mut b) {
                self.lecture = false;
                bouge = true;
                if r? != PAQUET {
                    return Ok((true, Some(Err(Motif::Trame))));
                }
                match self.echange.recevoir(&b) {
                    Suite::EnCours => {}
                    Suite::Finie(n) => return Ok((true, Some(Ok(n)))),
                    Suite::Echec(m) => return Ok((true, Some(Err(m)))),
                }
            }
        }
        // Toujours une lecture prête avant d'écrire : la réponse a où arriver.
        if !self.lecture {
            p.recevoir(cle, entree, PAQUET)?;
            self.lecture = true;
        }
        if self.envoi && let Some(r) = p.recolter(cle, sortie, &mut []) {
            self.envoi = false;
            r?;
        }
        if !self.envoi && let Some(b) = self.echange.a_emettre() {
            p.emettre(cle, sortie, &b)?;
            self.envoi = true;
            bouge = true;
        }
        Ok((bouge, None))
    }
}
