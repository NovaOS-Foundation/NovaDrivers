// SPDX-License-Identifier: MIT
//! Lot 2 : la pile complète sous les ordres du pilote d'essai, reçus sur COM1.
//!
//! `a` accepte les claviers en attente, `v` verrouille, `d` déverrouille,
//! `s` écrit un bilan, `q` termine. Chaque support de masse est lu en boucle
//! par BOT, en lecture seule, pour que les retraits tombent en plein transfert.
use crate::{ecran, ordre, tsc, Uefi};
use xhci::pile::Accord;
use xhci::politique::Fonction;
use xhci::usb::nom_classe;
use xhci::{Appareil, Avis, Controleur, Erreur, Materiel, Pile, Politique};

/// Le stockage n'est admis que par ce banc, pour exercer les transferts Bulk.
const POLITIQUE: Politique = Politique { clavier_interne: false, admis: &[(8, 6, 0x50)], supports: false, cles: false };
const BLOC: usize = 4096;
const MAX_SUPPORTS: usize = 4;
const DUREE_MAX_S: u64 = 600;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Commande,
    Donnees,
    Statut,
}
/// Lecture BOT en boucle d'un support (Bulk-Only Transport 1.0, §5).
#[derive(Clone, Copy)]
struct Support {
    app: Appareil,
    entree: u8,
    sortie: u8,
    phase: Phase,
    etiquette: u32,
    lba: u32,
    blocs: u32,
    refus: u32,
}
impl Support {
    fn cbw(&self) -> [u8; 31] {
        let mut c = [0u8; 31];
        c[..4].copy_from_slice(b"USBC");
        c[4..8].copy_from_slice(&self.etiquette.to_le_bytes());
        c[8..12].copy_from_slice(&(BLOC as u32).to_le_bytes());
        c[12] = 0x80; // vers l'hôte
        c[14] = 10;
        c[15] = 0x28; // READ(10)
        c[17..21].copy_from_slice(&self.lba.to_be_bytes());
        c[23] = (BLOC / 512) as u8;
        c
    }
    fn avancer(&mut self, p: &mut Pile<Uefi>) -> Result<(), Erreur> {
        let mut b = [0u8; BLOC];
        let dci = if self.phase == Phase::Commande { self.sortie } else { self.entree };
        let Some(r) = p.recolter(self.app, dci, &mut b) else { return Ok(()) };
        match (self.phase, r) {
            (Phase::Commande, r) => {
                r?;
                self.phase = Phase::Donnees;
                p.recevoir(self.app, self.entree, BLOC)
            }
            (Phase::Donnees, r) => {
                match r {
                    Ok(_) => {}
                    // Commande refusée par le support : la phase de données est
                    // arrêtée, le statut suit après réarmement (§6.7.2).
                    Err(Erreur::Stall) => p.relancer(self.app, self.entree, true)?,
                    Err(e) => return Err(e),
                }
                self.phase = Phase::Statut;
                p.recevoir(self.app, self.entree, 13)
            }
            (Phase::Statut, r) => {
                let n = r?;
                let residu = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
                if n != 13 || b[..4] != *b"USBS" || b[4..8] != self.etiquette.to_le_bytes() || b[12] > 1 {
                    return Err(Erreur::Refus("CSW incohérent"));
                }
                if b[12] == 0 && residu == 0 {
                    self.blocs += 1;
                    self.lba = (self.lba + (BLOC / 512) as u32) % 16384;
                } else {
                    self.refus += 1;
                }
                self.lancer(p)
            }
        }
    }
    fn lancer(&mut self, p: &mut Pile<Uefi>) -> Result<(), Erreur> {
        self.etiquette += 1;
        self.phase = Phase::Commande;
        p.emettre(self.app, self.sortie, &self.cbw())
    }
}

fn dire_avis(a: &Avis) {
    match a {
        Avis::Arrivee(x, d, f) => {
            let c = d.interfaces.liste[0].triplet();
            let quoi = match f {
                Fonction::Hub => "hub",
                Fonction::Clavier(_) => "clavier",
                Fonction::Support(_) => "support",
                Fonction::Cle(_) => "cle-de-securite",
                Fonction::Autre(_) => "autre",
            };
            dire!(ecran::VERT, "NVXHCI2 arrivee slot={} port={} vitesse={} fonction={} classe={:02x}/{:02x}/{:02x} type=\"{}\"",
                x.slot(), d.port, d.vitesse, quoi, c.0, c.1, c.2, nom_classe(c.0));
        }
        Avis::DemandeSupport(x, d) => dire!(ecran::JAUNE, "NVXHCI2 demande_support slot={} port={}", x.slot(), d.port),
        Avis::Demande(x, d) => dire!(ecran::JAUNE, "NVXHCI2 demande slot={} port={}", x.slot(), d.port),
        Avis::EpreuveRequise(x, d) => dire!(ecran::JAUNE, "NVXHCI2 epreuve_requise slot={} port={}", x.slot(), d.port),
        Avis::Epreuve(x, e) => dire!(ecran::JAUNE, "NVXHCI2 epreuve slot={} etape={:?}", x.slot(), e),
        Avis::Refus(p, d, m) => {
            let c = d.interfaces.liste[0].triplet();
            dire!(ecran::JAUNE, "NVXHCI2 refus port={} route={:#x} classe={:02x}/{:02x}/{:02x} raison=\"{}\"", p.port, p.route, c.0, c.1, c.2, m)
        }
        Avis::Echec(p, e) => dire!(ecran::ROUGE, "NVXHCI2 echec port={} route={:#x} erreur={:?}", p.port, p.route, e),
        Avis::Depart(x) => dire!(ecran::BLANC, "NVXHCI2 depart slot={}", x.slot()),
        Avis::Incident(x, e) => dire!(ecran::JAUNE, "NVXHCI2 lecture manquee slot={} erreur={:?}", x.slot(), e),
        // Le banc éprouve lui-même ses claviers : rien n'est à juger dehors.
        Avis::AJuger(x, _) => dire!(ecran::ROUGE, "NVXHCI2 jugement inattendu slot={}", x.slot()),
        Avis::Rapport(x, r) => dire!(ecran::BLANC, "NVXHCI2 rapport slot={} touches={:02x}{:02x}{:02x} modif={:02x}", x.slot(), r[2], r[3], r[4], r[0]),
    }
}

pub fn vivre(hw: Uefi) {
    let par_us = hw.tsc_par_us;
    let mut c = match Controleur::initialiser(hw) {
        Ok(c) => c,
        Err(e) => {
            dire!(ecran::ROUGE, "NVXHCI2 verdict=ECHEC etape=init erreur={:?}", e);
            return;
        }
    };
    c.hw.attendre_us(200_000);
    let mut p = Pile::neuve(c, POLITIQUE);
    let mut supports: [Option<Support>; MAX_SUPPORTS] = [None; MAX_SUPPORTS];
    dire!(ecran::BLANC, "NVXHCI2 pret");
    let fin = tsc() + DUREE_MAX_S * 1_000_000 * par_us;
    let (mut octets, mut erreurs) = (0u64, 0u32);
    let mut panne = None;
    let mut termine = false;
    while !termine && panne.is_none() && tsc() < fin {
        // Les avis d'un pas : au plus un départ et une arrivée par slot, plus
        // les demandes ; au-delà, le banc le dit et échoue.
        let mut file: [Option<Avis>; 96] = [None; 96];
        let mut n = 0;
        let mut perdu = false;
        let mut note = |a: Avis| {
            if n < file.len() {
                file[n] = Some(a);
                n += 1;
            } else {
                perdu = true;
            }
        };
        let mut r = p.avancer(&mut note);
        match ordre() {
            Some(b'v') => {
                r = r.and(p.verrouiller(&mut note));
                dire!(ecran::BLANC, "NVXHCI2 verrouillee");
            }
            Some(b'd') => {
                p.deverrouiller();
                dire!(ecran::BLANC, "NVXHCI2 deverrouillee");
            }
            Some(b'a') => {
                let (k, d) = p.claviers();
                match (k, d) {
                    (Some(k), Some(d)) => {
                        let x = p.accepter(d, Accord::Clavier(k), &mut note);
                        dire!(ecran::BLANC, "NVXHCI2 accord slot={} resultat={:?}", d.slot(), x);
                    }
                    _ => dire!(ecran::JAUNE, "NVXHCI2 accord impossible"),
                }
            }
            Some(b's') => {
                let an = p.c.anomalies;
                dire!(ecran::BLANC, "NVXHCI2 bilan octets={} erreurs={} hors_anneau={} orphelins={} inconnus={} perdus={}",
                    octets, erreurs, an.hors_anneau, an.orphelins, an.inconnus, p.c.slots_perdus);
            }
            Some(b'q') => termine = true,
            _ => {}
        }
        if perdu {
            dire!(ecran::ROUGE, "NVXHCI2 avis perdus");
            erreurs += 1;
        }
        panne = r.err();
        for a in file.iter().flatten() {
            dire_avis(a);
            match a {
                Avis::Arrivee(app, _, Fonction::Autre(i)) => {
                    let ep = |entrant| i.endpoints().iter().find(|e| e.entrant() == entrant).map(|e| e.dci());
                    let libre = supports.iter_mut().find(|s| s.is_none());
                    if let (Some(place), Some(entree), Some(sortie)) = (libre, ep(true), ep(false)) {
                        let mut s = Support { app: *app, entree, sortie, phase: Phase::Commande, etiquette: 0, lba: 0, blocs: 0, refus: 0 };
                        match s.lancer(&mut p) {
                            Ok(()) => *place = Some(s),
                            Err(e) => dire!(ecran::ROUGE, "NVXHCI2 support slot={} erreur={:?}", app.slot(), e),
                        }
                    }
                }
                Avis::EpreuveRequise(app, _) => {
                    // Banc seulement : tiré du TSC et écrit sur COM1. NovaOS
                    // emploiera son aléa sûr et l'écran seul.
                    let mut x = tsc();
                    let code = core::array::from_fn(|_| {
                        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        ((x >> 40) % 10) as u8
                    });
                    match p.eprouver(*app, code, &mut |a| dire_avis(&a)) {
                        Ok(()) => dire!(ecran::JAUNE, "NVXHCI2 code slot={} chiffres={}{}{}{}{}{}", app.slot(), code[0], code[1], code[2], code[3], code[4], code[5]),
                        Err(e) => dire!(ecran::ROUGE, "NVXHCI2 epreuve slot={} erreur={:?}", app.slot(), e),
                    }
                }
                _ => {}
            }
        }
        for place in &mut supports {
            let Some(s) = place else { continue };
            let avant = s.blocs;
            let r = s.avancer(&mut p);
            octets += (s.blocs - avant) as u64 * BLOC as u64;
            if let Err(e) = r {
                dire!(ecran::BLANC, "NVXHCI2 support slot={} fin={:?} phase={:?} blocs={} refus={}", s.app.slot(), e, s.phase, s.blocs, s.refus);
                if e != Erreur::Deconnecte {
                    erreurs += 1;
                }
                *place = None;
            }
        }
    }
    let an = p.c.anomalies;
    let sts = p.c.usbsts();
    let arret = p.c.arreter();
    let ok = termine && panne.is_none() && erreurs == 0 && arret.is_ok() && an.hors_anneau == 0 && an.inconnus == 0 && p.c.slots_perdus == 0 && sts & 0x1004 == 0;
    dire!(if ok { ecran::VERT } else { ecran::ROUGE },
        "NVXHCI2 verdict={} panne={:?} octets={} erreurs={} hors_anneau={} orphelins={} inconnus={} perdus={} usbsts={:#x}",
        if ok { "OK" } else { "ECHEC" }, panne, octets, erreurs, an.hors_anneau, an.orphelins, an.inconnus, p.c.slots_perdus, sts);
}
