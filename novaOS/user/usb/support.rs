// SPDX-License-Identifier: MIT
//! Travail sur un support que l'utilisateur a ouvert : dépôt du journal de
//! démarrage, partition des comptes, partition des fichiers.
//!
//! Seule la clé de démarrage qui porte des comptes reste ouverte. Pour toute
//! autre, un accord vaut un dépôt : à la fin, réussi ou non, l'appareil est
//! retiré et son port attend un nouveau branchement.
use super::{Erreur, Noyau, Service, fil::*};
use xhci::Appareil;
use xhci::usb;
use xhci::stockage::bot::Bot;
use xhci::stockage::comptes;
use xhci::stockage::depot::{self, Annonce, Depot, Source};
use xhci::stockage::fichiers::{self, Zone};
use xhci::stockage::scsi::Support;
use xhci::stockage::uas::Uas;
use xhci::stockage::{Motif, Protocole, Tuyaux, Voie};

/// Une clé qui réorganise sa mémoire peut se taire plusieurs secondes.
const TRANSFERT_MS: u64 = 10_000;
/// Au-delà, le dépôt entier est abandonné : une clé lente à dessein ne garde
/// pas l'accord.
const DEPOT_MS: u64 = 180_000;
/// De même pour reconnaître un support : la clé de démarrage attend peut-être derrière lui.
const RECONNAITRE_MS: u64 = 20_000;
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
                // Un autre appareil, muet, a pu retenir ce pas : la réponse est peut-être là.
                let r = self.s.p.c.pomper();
                self.voir(r)?;
                let r = self.s.p.recolter(a, dci, lecture).unwrap_or(Err(Erreur::Delai("support muet")));
                return self.voir(r);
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

/// Emplacement des comptes que le noyau demande d'écrire.
struct Emplacement(Noyau);
impl Source for Emplacement {
    fn longueur(&self) -> usize {
        comptes::EMPLACEMENT
    }
    fn lire(&mut self, p: usize, b: &mut [u8]) -> Result<(), Motif> {
        for (k, m) in b.chunks_exact_mut(8).enumerate() {
            let v = self.0.essayer(COMPTES_LIRE, (p / 8 + k) as u32, 0).map_err(|_| Motif::Bornes)?;
            m.copy_from_slice(&v.to_le_bytes());
        }
        Ok(())
    }
}

/// Clé de démarrage gardée ouverte pour ses comptes et ses fichiers.
#[derive(Clone, Copy)]
pub struct Garde {
    pub a: Appareil,
    voies: usb::Support,
    /// Partition des fichiers, reconnue à l'ouverture.
    zone: Option<Zone>,
    /// Partition des comptes, de même.
    comptes: Option<comptes::Zone>,
}

/// Travail à faire sur un support ouvert. Les comptes et les fichiers gardent l'étendue
/// trouvée à l'ouverture ; le journal reconnaît la clé à nouveau.
#[derive(Clone, Copy)]
enum Tache {
    /// Remettre les comptes au noyau. Une clé sans comptes reçoit le journal.
    Ouvrir,
    /// Dire seulement si c'est la clé de démarrage.
    Reconnaitre,
    Journal,
    Comptes(usize),
    Fichiers,
}
enum Fin {
    Garder,
    Retirer,
}

/// Demande du noyau sur la partition des fichiers. Rend vrai si la clé confirme.
fn servir_fichiers(hw: Noyau, zone: Option<Zone>, p: &mut impl Protocole) -> Result<bool, Motif> {
    let mot = |k: usize| hw.essayer(FICHIERS_LIRE, k as u32, 0).map_err(|_| Motif::Bornes);
    let z = zone.ok_or(Motif::Partitions)?;
    let tete = mot(0)?;
    let n = (tete >> 32) as usize;
    if n == 0 || n > FICHIERS_LOT {
        return Err(Motif::Bornes);
    }
    let mut s = fichiers::reprendre(p, &z, &deux(hw, J_DISQUE)?)?;
    const MOTS: usize = fichiers::PAGE / 8;
    if tete as u32 == 1 {
        fichiers::lire(&mut s, &z, mot(1)?, n, &mut |k, b| {
            for (j, m) in b.chunks_exact(8).enumerate() {
                let v = u64::from_le_bytes(m.try_into().unwrap());
                hw.essayer(FICHIERS_POSER, (k * MOTS + j) as u32, v).map_err(|_| Motif::Bornes)?;
            }
            Ok(())
        })?;
        return Ok(true);
    }
    fichiers::ecrire(&mut s, &z, n, &mut |k, b| {
        for (j, m) in b.chunks_exact_mut(8).enumerate() {
            m.copy_from_slice(&mot(1 + n + k * MOTS + j)?.to_le_bytes());
        }
        mot(1 + k)
    })
}

fn accomplir(hw: Noyau, slot: u8, t: Tache, g: &mut Garde, p: &mut impl Protocole) -> Fin {
    match t {
        Tache::Ouvrir => {
            let r = (|| {
                let disque = deux(hw, J_DISQUE)?;
                let mut s = Support::ouvrir(&mut *p)?;
                hw.avis(A_SUPPORT, slot, 0, s.blocs());
                // Avant les comptes : leur remise fige ce que cette clé offre.
                g.zone = fichiers::localiser(&mut s, &disque)?;
                hw.avis(A_FICHIERS, slot, 0, g.zone.map_or(0, |z| z.pages()));
                g.comptes = comptes::localiser(&mut s, &disque)?;
                let Some(z) = &g.comptes else { return Ok(false) };
                comptes::lire(&mut s, z, &mut |position, b| {
                    for (k, m) in b.chunks_exact(8).enumerate() {
                        let v = u64::from_le_bytes(m.try_into().unwrap());
                        hw.essayer(COMPTES_POSER, (position / 8 + k) as u32, v).map_err(|_| Motif::Bornes)?;
                    }
                    Ok(())
                })?;
                Ok(true)
            })();
            match r {
                Ok(true) => {
                    hw.avis(A_COMPTES, slot, 0, 0);
                    return Fin::Garder;
                }
                Ok(false) => conclure(hw, slot, deposer(hw, slot, p)),
                Err(m) => conclure(hw, slot, Err(m)),
            }
            Fin::Retirer
        }
        Tache::Reconnaitre => {
            let r = (|| {
                let disque = deux(hw, J_DISQUE)?;
                let mut s = Support::ouvrir(p)?;
                hw.avis(A_SUPPORT, slot, 0, s.blocs());
                comptes::localiser(&mut s, &disque)?.map(|_| ()).ok_or(Motif::Partitions)
            })();
            // Reconnu : annoncé par l'appelant, une fois la garde prise.
            match r {
                Ok(()) => return Fin::Garder,
                Err(m) => conclure(hw, slot, Err(m)),
            }
            Fin::Retirer
        }
        Tache::Journal => {
            conclure(hw, slot, deposer(hw, slot, p));
            Fin::Garder
        }
        Tache::Comptes(n) => {
            let r = (|| {
                let z = g.comptes.ok_or(Motif::Partitions)?;
                let mut s = comptes::reprendre(p, &z, &deux(hw, J_DISQUE)?)?;
                let pages = hw.essayer(COMPTES_LIRE, COMPTES_PAGES, 0).map_err(|_| Motif::Bornes)?;
                comptes::ecrire(&mut s, &z, n, pages, &mut Emplacement(hw))
            })();
            // Sans confirmation, seule une nouvelle ouverture dira ce que la clé contient.
            let (v, fin) = match r {
                Ok(durable) => (1 | (durable as u64) << 8, Fin::Garder),
                Err(m) => ((m as u64) << 16, Fin::Retirer),
            };
            hw.avis(A_COMPTES_ECRITS, slot, 0, v);
            fin
        }
        Tache::Fichiers => {
            let (v, fin) = match servir_fichiers(hw, g.zone, p) {
                Ok(durable) => (1 | (durable as u64) << 8, Fin::Garder),
                Err(m) => ((m as u64) << 16, Fin::Retirer),
            };
            hw.avis(A_FICHIERS_FAITS, slot, 0, v);
            fin
        }
    }
}

/// Rend la garde si le support reste ouvert.
fn mener(s: &mut Service, mut g: Garde, t: Tache) -> Result<Option<Garde>, Erreur> {
    let hw = s.p.c.hw;
    let Garde { a, voies, .. } = g;
    // Retiré dans le pas même qui l'ouvrait : le noyau ne lui doit plus rien, et toute demande
    // pour lui serait un accès interdit.
    if !s.p.present(a) {
        return Ok(None);
    }
    let fin = hw.appel(HEURE, 0, 0) + if matches!(t, Tache::Reconnaitre) { RECONNAITRE_MS } else { DEPOT_MS };
    let flux = voies.voies[Voie::Etats as usize].flux != 0;
    let l = Lien { s, a, voies, fin, panne: None };
    let (r, panne) = if voies.uas {
        let mut p = Uas::neuf(l, flux);
        (accomplir(hw, a.slot(), t, &mut g, &mut p), p.tuyaux.panne)
    } else {
        let mut p = Bot::neuf(l);
        (accomplir(hw, a.slot(), t, &mut g, &mut p), p.tuyaux.panne)
    };
    if let Some(e) = panne {
        return Err(e);
    }
    let present = s.p.present(a);
    if present && matches!(r, Fin::Retirer) {
        let mut parti = Ok(());
        s.p.refuser(a, &mut |x| if parti.is_ok() { parti = super::traiter(hw, x) })?;
        parti?;
    }
    Ok((present && matches!(r, Fin::Garder)).then_some(g))
}

/// Support que l'utilisateur vient d'ouvrir : gardé s'il porte les comptes.
pub fn ouvrir(s: &mut Service, a: Appareil, voies: usb::Support) -> Result<Option<Garde>, Erreur> {
    mener(s, Garde { a, voies, zone: None, comptes: None }, Tache::Ouvrir)
}

/// Clé ou disque branché dès le démarrage avec d'autres : annoncé s'il est la clé de
/// démarrage, et gardé fermé jusqu'à l'ordre du noyau.
pub fn reconnaitre(s: &mut Service, a: Appareil, voies: usb::Support) -> Result<(), Erreur> {
    if mener(s, Garde { a, voies, zone: None, comptes: None }, Tache::Reconnaitre)?.is_none() {
        return Ok(());
    }
    s.connus.iter_mut().filter(|c| c.is_some_and(|(x, _)| !s.p.present(x))).for_each(|c| *c = None);
    match s.connus.iter_mut().find(|c| c.is_none()) {
        Some(c) => {
            *c = Some((a, voies));
            s.p.c.hw.avis(A_RECONNU, a.slot(), 0, 0);
        }
        None => conclure(s.p.c.hw, a.slot(), Err(Motif::Interface)),
    }
    Ok(())
}

/// Ordre du noyau pour la clé gardée. Un ordre pour un autre support ne fait rien.
pub fn obeir(s: &mut Service, g: Garde, ordre: u64) -> Result<Option<Garde>, Erreur> {
    if !s.p.present(g.a) {
        return Ok(None);
    }
    if (ordre >> 8) as u8 != g.a.slot() || ordre >> 16 != g.a.date() {
        return Ok(Some(g));
    }
    let t = match ordre & 0xff {
        O_JOURNAL => Tache::Journal,
        O_FICHIERS => Tache::Fichiers,
        n => Tache::Comptes((n - O_COMPTES) as usize),
    };
    mener(s, g, t)
}

pub fn conclure(hw: Noyau, slot: u8, r: Result<Depot, Motif>) {
    hw.avis(A_JOURNAL, slot, 0, match r {
        Ok(d) => d.emplacement as u64 | (d.durable as u64) << 8,
        Err(m) => (m as u64) << 16,
    });
}
