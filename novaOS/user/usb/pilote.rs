// SPDX-License-Identifier: MIT
//! Pilote xHCI hors du noyau : la pile USB dans un processus sans privilège.
//!
//! Chaque accès au contrôleur passe par le noyau, qui le refuse s'il n'est pas
//! dans sa liste. Seules les pages accordées sont partagées avec la carte. Un
//! refus du noyau termine le pilote : il n'y a rien à rattraper.
#![no_std]
#![no_main]
#[allow(dead_code)]
#[path = "../../abi/block.rs"]
mod block;
#[allow(dead_code)]
#[path = "fil.rs"]
mod fil;
#[allow(dead_code)]
#[path = "../storage/runtime.rs"]
mod runtime;
#[path = "cle.rs"]
mod cle;
#[path = "support.rs"]
mod support;
#[cfg(pilote_hostile)]
#[path = "hostile.rs"]
mod hostile;

use fil::*;
use runtime as rt;
use xhci::politique::Fonction;
use xhci::stockage::Motif;
use xhci::{Appareil, Avis, Controleur, Dma, Erreur, Materiel, Pile, Politique};

/// Codes de sortie, lus par le noyau.
const S_REFUS_NOYAU: u64 = 10;
const S_CONTROLEUR: u64 = 11;
const S_CONFIG: u64 = 12;

const OCTETS_PAGE: usize = 4096;
/// Repos entre deux passages sans interruption : le bus est revu même si une
/// interruption se perd.
const REPOS_MS: u32 = 50;

#[derive(Clone, Copy)]
struct Noyau {
    cle: u64,
    base: u64,
    pages: usize,
    /// Reste de la dernière page, pour les petites structures.
    libre: usize,
    iova: u64,
}

impl Noyau {
    fn essayer(&self, op: u32, detail: u32, valeur: u64) -> Result<u64, u64> {
        rt::value(rt::call(block::PORTAL, self.cle, (op as u64) << 32 | detail as u64, valeur))
    }
    fn appel(&self, op: u32, detail: u32, valeur: u64) -> u64 {
        match self.essayer(op, detail, valeur) {
            Ok(v) => v,
            // Accès refusé ou carte retirée par le noyau : le pilote s'arrête.
            Err(_) => rt::exit(S_REFUS_NOYAU),
        }
    }
    fn avis(&self, nature: u8, slot: u8, port: u8, valeur: u64) {
        self.appel(AVIS, nature as u32 | (slot as u32) << 8 | (port as u32) << 16, valeur);
    }
    fn page(&mut self) -> Result<(), Erreur> {
        if self.pages == PAGES_MAX {
            return Err(Erreur::Refus("pages épuisées"));
        }
        self.iova = self.appel(PAGE, self.pages as u32, 0);
        self.pages += 1;
        self.libre = OCTETS_PAGE;
        Ok(())
    }
}

impl Materiel for Noyau {
    fn lire32(&mut self, off: u32) -> u32 {
        self.appel(LIRE, off, 0) as u32
    }
    fn ecrire32(&mut self, off: u32, v: u32) {
        self.appel(ECRIRE32, off, v as u64);
    }
    fn ecrire64(&mut self, off: u32, v: u64) {
        self.appel(ECRIRE64, off, v);
    }
    /// Découpe des pages entières : aucune structure n'est à cheval sur deux.
    fn dma(&mut self, octets: usize, align: usize) -> Result<Dma, Erreur> {
        if octets == 0 || octets > OCTETS_PAGE || !align.is_power_of_two() || align > OCTETS_PAGE {
            return Err(Erreur::Refus("tampon DMA hors page"));
        }
        let mut debut = (OCTETS_PAGE - self.libre).next_multiple_of(align);
        if self.pages == 0 || debut + octets > OCTETS_PAGE {
            self.page()?;
            debut = 0;
        }
        self.libre = OCTETS_PAGE - debut - octets;
        let va = self.base + (self.pages as u64 - 1) * OCTETS_PAGE as u64 + debut as u64;
        Ok(Dma { iova: self.iova + debut as u64, ptr: va as *mut u8, octets })
    }
    fn attendre_us(&mut self, us: u32) {
        self.appel(PAUSE, 0, us as u64);
    }
}

/// Cause d'un défaut, en nombres. Un libellé passe par son empreinte FNV-1a,
/// à retrouver dans les sources : aucun texte ne sort du pilote.
fn cause(e: &Erreur) -> u64 {
    let empreinte = |s: &str| s.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193));
    let (genre, detail) = match *e {
        Erreur::Delai(s) => (1, empreinte(s)),
        Erreur::Controleur(v) => (2, v),
        Erreur::Completion(c) => (3, c as u32),
        Erreur::Stall => (4, 0),
        Erreur::Refus(s) => (5, empreinte(s)),
        Erreur::Deconnecte => (6, 0),
        Erreur::Memoire => (7, 0),
    };
    (genre << 32) | detail as u64
}

fn traiter(hw: Noyau, a: Avis) -> Result<(), Erreur> {
    let classe = |d: &xhci::Peripherique| {
        let c = d.interfaces.liste[0].triplet();
        (c.0 as u64) << 16 | (c.1 as u64) << 8 | c.2 as u64
    };
    match a {
        Avis::Arrivee(x, d, f) => {
            let f = match f {
                Fonction::Hub => 1,
                Fonction::Clavier(_) => 2,
                Fonction::Autre(_) => 3,
                Fonction::Support(s) => 3 + s.uas as u64,
                Fonction::Cle(_) => 5,
            };
            hw.avis(A_ARRIVEE, x.slot(), d.port, f << 24 | classe(&d));
        }
        Avis::Demande(x, d) => {
            hw.avis(A_IDENTITE, x.slot(), d.port, (d.device.vid as u64) << 16 | d.device.pid as u64);
            hw.avis(A_DEMANDE, x.slot(), d.port, x.date());
        }
        Avis::DemandeSupport(x, d) => hw.avis(A_DEMANDE_SUPPORT, x.slot(), d.port, x.date()),
        // Le noyau décide de tout clavier : la pile n'éprouve rien elle-même.
        Avis::EpreuveRequise(..) | Avis::Epreuve(..) => return Err(Erreur::Refus("épreuve hors du noyau")),
        Avis::Refus(q, d, _) => hw.avis(A_REFUS, 0, q.port, classe(&d)),
        Avis::Echec(q, e) => hw.avis(A_ECHEC, 0, q.port, cause(&e)),
        Avis::Incident(x, e) => hw.avis(A_INCIDENT, x.slot(), 0, cause(&e)),
        Avis::Depart(x) => hw.avis(A_DEPART, x.slot(), 0, 0),
        Avis::Rapport(x, r) | Avis::AJuger(x, r) => {
            hw.appel(RAPPORT, x.slot() as u32, u64::from_le_bytes(r));
        }
    }
    Ok(())
}

/// Au plus un départ, une arrivée et un rapport par slot en un pas.
const FILE: usize = 128;

struct Boite {
    v: [Option<Avis>; FILE],
    n: usize,
    perdu: bool,
}
/// Hors de la pile, dont elle prendrait le tiers. Prise une seule fois, par `vivre`.
static mut BOITE: Boite = Boite { v: [None; FILE], n: 0, perdu: false };
impl Boite {
    fn vider(&mut self) {
        self.v[..self.n].fill(None);
        (self.n, self.perdu) = (0, false);
    }
    fn poser(&mut self, a: Avis) {
        if self.n < FILE {
            self.v[self.n] = Some(a);
            self.n += 1;
        } else {
            self.perdu = true;
        }
    }
}

fn obeir(p: &mut Pile<Noyau>, ordre: u64, b: &mut Boite) -> Result<bool, Erreur> {
    let hw = p.c.hw;
    let mut f = |a| b.poser(a);
    match ordre & 0xff {
        0 => return Ok(false),
        O_VERROUILLER => {
            p.verrouiller(&mut f)?;
            hw.avis(A_VERROU, 0, 0, 1);
        }
        O_DEVERROUILLER => {
            p.deverrouiller();
            hw.avis(A_VERROU, 0, 0, 0);
        }
        O_ACCEPTER | O_RECONNAITRE | O_REFUSER | O_EPROUVER => {
            // Parti ou remplacé depuis la question : rien à faire.
            let r = match p.appareil((ordre >> 8) as u8, ordre >> 16) {
                None => Err(Erreur::Deconnecte),
                Some(a) if matches!(ordre & 0xff, O_ACCEPTER | O_RECONNAITRE) => p.admettre(a, &mut f),
                Some(a) if ordre & 0xff == O_REFUSER => p.refuser(a, &mut f),
                Some(a) => p.faire_juger(a, &mut f),
            };
            hw.avis(A_ACCORD, (ordre >> 8) as u8, 0, r.is_ok() as u64);
            if r.is_err() {
                // Sans effet si l'accord visait un clavier.
                support::conclure(hw, (ordre >> 8) as u8, Err(Motif::Interface));
            }
            if let Err(e) = r && e.fatale() {
                return Err(e);
            }
        }
        O_CLE_CHERCHER => p.chercher_cle(ordre >> 8 & 1 != 0),
        O_BILAN => {
            let a = p.c.anomalies;
            let m = |x: u32| x.min(0xffff) as u64;
            hw.avis(A_BILAN, 0, 0, m(a.hors_anneau) | m(a.orphelins) << 16 | m(a.inconnus) << 32 | m(p.c.slots_perdus) << 48);
        }
        O_FINIR => {
            let _ = p.c.arreter();
            rt::exit(0)
        }
        #[cfg(pilote_hostile)]
        O_HOSTILE => hostile::jouer(p, ordre >> 8),
        _ => {}
    }
    Ok(true)
}

/// La clé de démarrage et ses copies branchées en même temps, au plus.
const CONNUS: usize = 4;

/// Pile en marche et support que l'utilisateur vient d'ouvrir.
struct Service {
    p: Pile<Noyau>,
    vues: u64,
    ouvert: Option<(Appareil, xhci::usb::Support)>,
    /// Le support que le noyau fait ouvrir est seulement à reconnaître.
    reconnaitre: bool,
    /// Supports reconnus comme clé de démarrage, qui attendent d'être ouverts.
    connus: [Option<(Appareil, xhci::usb::Support)>; CONNUS],
    /// Clé des comptes et des fichiers, gardée ouverte, et les ordres qui la visent. Le
    /// noyau attend la fin de chacun avant d'en donner un autre de même nature.
    garde: Option<support::Garde>,
    ordres: [u64; 3],
    cle: cle::Lecteur,
    b: &'static mut Boite,
}

impl Service {
    /// Un pas : ordre du noyau, bus, avis, puis repos si rien n'a bougé. Un
    /// dépôt en cours l'appelle aussi : les claviers restent servis.
    fn pas(&mut self, repos_ms: u32) -> Result<(), Erreur> {
        let hw = self.p.c.hw;
        let (p, b) = (&mut self.p, &mut *self.b);
        b.vider();
        let ordre = hw.appel(ORDRE, 0, 0);
        let mut actif = obeir(p, ordre, b)?;
        // Servi hors de ce pas : un travail en cours sur la clé l'appelle aussi.
        match ordre & 0xff {
            O_JOURNAL => self.ordres[0] = ordre,
            n if n >= O_COMPTES && n < O_COMPTES + 2 => self.ordres[1] = ordre,
            O_FICHIERS => self.ordres[2] = ordre,
            O_ACCEPTER => self.reconnaitre = false,
            O_RECONNAITRE => self.reconnaitre = true,
            O_OUVRIR => {
                self.reconnaitre = false;
                let vise = |c: &&mut Option<(Appareil, _)>| c.is_some_and(|(a, _)| a.slot() == (ordre >> 8) as u8 && a.date() == ordre >> 16);
                self.ouvert = self.connus.iter_mut().find(vise).and_then(|c| c.take()).filter(|(a, _)| p.present(*a));
                if self.ouvert.is_none() {
                    support::conclure(hw, (ordre >> 8) as u8, Err(Motif::Interface));
                }
            }
            O_CLE => self.cle.commencer(hw),
            O_CLE_ANNULER => self.cle.annuler(hw),
            _ => {}
        }
        p.c.acquitter_interruption();
        p.avancer(&mut |a| b.poser(a))?;
        for a in b.v[..b.n].iter().flatten() {
            actif = true;
            if let Avis::Arrivee(x, _, Fonction::Support(i)) = a {
                // Le noyau n'en ouvre qu'un à la fois.
                self.ouvert = Some((*x, *i));
            }
            traiter(hw, *a)?;
            self.cle.suivre(hw, a);
        }
        if b.perdu {
            return Err(Erreur::Refus("avis perdus"));
        }
        actif |= self.cle.pas(p)?;
        // Une interruption arrivée depuis le dernier compte écourte l'attente.
        self.vues = hw.appel(ATTENDRE, if actif { 0 } else { repos_ms }, self.vues);
        Ok(())
    }
}

fn vivre(mut hw: Noyau) -> Result<(), Erreur> {
    hw.base = hw.appel(BASE, 0, 0);
    // Accord extérieur : le noyau répond à chaque demande de clavier.
    let politique = Politique { supports: true, cles: true, ..Politique::ordinaire(true) };
    let mut c = Controleur::initialiser(hw)?;
    c.interruptions()?;
    c.hw.attendre_us(200_000);
    // Sûreté : `run` n'appelle `vivre` qu'une fois, et rien d'autre ne nomme cette file.
    let b = unsafe { &mut *(&raw mut BOITE) };
    let mut s = Service { p: Pile::neuve(c, politique), vues: 0, ouvert: None, reconnaitre: false, connus: [None; CONNUS], garde: None, ordres: [0; 3], cle: cle::Lecteur::neuf(), b };
    hw.avis(A_PRET, 0, s.p.c.cap.max_ports, s.p.c.cap.version as u64);
    loop {
        s.pas(REPOS_MS)?;
        if let Some((a, i)) = s.ouvert.take() {
            if s.reconnaitre {
                support::reconnaitre(&mut s, a, i)?;
            } else if let Some(g) = support::ouvrir(&mut s, a, i)? {
                s.garde = Some(g);
            }
        }
        for k in 0..s.ordres.len() {
            let ordre = core::mem::take(&mut s.ordres[k]);
            if let Some(g) = s.garde.filter(|_| ordre != 0) {
                s.garde = support::obeir(&mut s, g, ordre)?;
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn run() -> ! {
    if rt::config(C_MAGIE) != MAGIE {
        rt::exit(S_CONFIG)
    }
    let hw = Noyau { cle: rt::config(C_CLE), base: 0, pages: 0, libre: 0, iova: 0 };
    if let Err(e) = vivre(hw) {
        hw.avis(A_FAUTE, 0, 0, cause(&e));
    }
    rt::exit(S_CONTROLEUR)
}
