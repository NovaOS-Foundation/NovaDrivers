// SPDX-License-Identifier: MIT
//! Dépôt du journal de démarrage sur un support que l'utilisateur a ouvert.
//!
//! Un accord vaut un dépôt : à la fin, réussi ou non, l'appareil est retiré et
//! son port attend un nouveau branchement.
use super::{Erreur, Noyau, Service, fil::*};
use xhci::Appareil;
use xhci::usb;
use xhci::stockage::bot::Bot;
use xhci::stockage::depot::{self, Annonce, Depot, Source};
use xhci::stockage::scsi::Support;
use xhci::stockage::uas::Uas;
use xhci::stockage::{Motif, Protocole, Tuyaux, Voie};

/// Une clé qui réorganise sa mémoire peut se taire plusieurs secondes.
const TRANSFERT_MS: u64 = 10_000;
/// Au-delà, le dépôt entier est abandonné : une clé lente à dessein ne garde
/// pas l'accord.
const DEPOT_MS: u64 = 180_000;
/// Relectures du bus avant de rendre le processeur : une clé répond d'ordinaire
/// bien avant un tic d'ordonnanceur.
const RELANCES: u32 = 40;

struct Lien<'a> {
    s: &'a mut Service,
    a: Appareil,
    voies: usb::Support,
    fin: u64,
    /// Panne du contrôleur, à rendre au pilote une fois le dépôt quitté.
    panne: Option<Erreur>,
}

impl Lien<'_> {
    fn dci(&self, v: Voie) -> u8 {
        self.voies.voies[v as usize].dci()
    }
    fn heure(&self) -> u64 {
        self.s.p.c.hw.appel(HEURE, 0, 0)
    }
    /// Retient une panne du contrôleur.
    fn voir<T>(&mut self, r: Result<T, Erreur>) -> Result<T, Erreur> {
        if let Err(e) = &r && e.fatale() {
            self.panne.get_or_insert(*e);
        }
        r
    }
    fn pas(&mut self, ms: u32) -> Result<(), Erreur> {
        // Toute erreur d'un pas est celle du contrôleur ou de la pile entière.
        self.s.pas(ms).inspect_err(|e| self.panne = Some(*e))
    }
}

impl Tuyaux for Lien<'_> {
    fn recevoir(&mut self, v: Voie, longueur: usize) -> Result<(), Erreur> {
        let (a, dci) = (self.a, self.dci(v));
        let r = self.s.p.recevoir(a, dci, longueur);
        self.voir(r)
    }
    fn emettre(&mut self, v: Voie, octets: &[u8]) -> Result<(), Erreur> {
        let (a, dci) = (self.a, self.dci(v));
        let r = self.s.p.emettre(a, dci, octets);
        self.voir(r)
    }
    fn attendre(&mut self, v: Voie, lecture: &mut [u8]) -> Result<usize, Erreur> {
        let (a, dci) = (self.a, self.dci(v));
        let debut = self.heure();
        let mut tours = 0;
        loop {
            let r = self.s.p.c.pomper();
            self.voir(r)?;
            if let Some(r) = self.s.p.recolter(a, dci, lecture) {
                return self.voir(r);
            }
            tours += 1;
            if tours < RELANCES {
                self.s.p.c.hw.appel(PAUSE, 0, 20);
                continue;
            }
            self.pas(1)?;
            let t = self.heure();
            if t - debut > TRANSFERT_MS || t > self.fin {
                return Err(Erreur::Delai("support muet"));
            }
        }
    }
    fn lever(&mut self, v: Voie) -> Result<(), Erreur> {
        let (a, dci) = (self.a, self.dci(v));
        let r = self.s.p.relancer(a, dci, true);
        self.voir(r)
    }
    fn pause_ms(&mut self, ms: u32) -> Result<(), Erreur> {
        let fin = self.heure() + ms as u64;
        while self.heure() < fin {
            self.pas(ms)?;
            if !self.s.p.present(self.a) {
                return Err(Erreur::Deconnecte);
            }
        }
        Ok(())
    }
}

/// Journal du noyau, lu mot à mot.
struct Journal {
    hw: Noyau,
    n: usize,
}
impl Source for Journal {
    fn longueur(&self) -> usize {
        self.n
    }
    fn lire(&mut self, p: usize, b: &mut [u8]) -> Result<(), Motif> {
        // Toute position demandée est au début d'un secteur.
        for (k, m) in b.chunks_mut(8).enumerate() {
            let v = mot(self.hw, J_TEXTE + p / 8 + k)?.to_le_bytes();
            m.copy_from_slice(&v[..m.len()]);
        }
        Ok(())
    }
}
fn mot(hw: Noyau, k: usize) -> Result<u64, Motif> {
    hw.essayer(JOURNAL, k as u32, 0).map_err(|_| Motif::SansJournal)
}
fn deux(hw: Noyau, k: usize) -> Result<[u8; 16], Motif> {
    let mut o = [0; 16];
    o[..8].copy_from_slice(&mot(hw, k)?.to_le_bytes());
    o[8..].copy_from_slice(&mot(hw, k + 1)?.to_le_bytes());
    Ok(o)
}

fn deposer(hw: Noyau, slot: u8, p: &mut impl Protocole) -> Result<Depot, Motif> {
    let version = mot(hw, J_VERSION)?.to_le_bytes();
    let n = version.iter().position(|&o| o == 0).unwrap_or(version.len());
    let version = core::str::from_utf8(&version[..n]).map_err(|_| Motif::SansJournal)?;
    let a = Annonce { disque: deux(hw, J_DISQUE)?, session: deux(hw, J_SESSION)?, version };
    // Longueur figée : les lignes ajoutées pendant le dépôt n'en sont pas.
    let mut j = Journal { hw, n: (mot(hw, J_LONGUEUR)? as usize).min(depot::JOURNAL_MAX) };
    let mut s = Support::ouvrir(p)?;
    hw.avis(A_SUPPORT, slot, 0, s.blocs());
    depot::deposer(&mut s, &a, &mut j)
}

pub fn journaliser(s: &mut Service, a: Appareil, voies: usb::Support) -> Result<(), Erreur> {
    let hw = s.p.c.hw;
    let fin = hw.appel(HEURE, 0, 0) + DEPOT_MS;
    let flux = voies.voies[Voie::Etats as usize].flux != 0;
    let l = Lien { s, a, voies, fin, panne: None };
    let (r, panne) = if voies.uas {
        let mut p = Uas::neuf(l, flux);
        (deposer(hw, a.slot(), &mut p), p.tuyaux.panne)
    } else {
        let mut p = Bot::neuf(l);
        (deposer(hw, a.slot(), &mut p), p.tuyaux.panne)
    };
    if let Some(e) = panne {
        return Err(e);
    }
    conclure(hw, a.slot(), r);
    if s.p.present(a) {
        let mut parti = Ok(());
        s.p.refuser(a, &mut |x| if parti.is_ok() { parti = super::traiter(hw, x) })?;
        parti?;
    }
    Ok(())
}

pub fn conclure(hw: Noyau, slot: u8, r: Result<Depot, Motif>) {
    hw.avis(A_JOURNAL, slot, 0, match r {
        Ok(d) => d.emplacement as u64 | (d.durable as u64) << 8,
        Err(m) => (m as u64) << 16,
    });
}
