// SPDX-License-Identifier: MIT
//! Clé de sécurité : porte à son interface FIDO ou à sa carte à puce les demandes du service
//! des comptes, sans bloquer les claviers. Le pilote voit passer des octets. Ceux de FIDO
//! sont chiffrés entre la clé et le service. Ceux de la carte à puce ne le sont pas : le
//! code PIN y passe en clair, tout tampon est donc effacé sitôt lu.
use super::{Noyau, cause, fil::*};
use xhci::cle::{self, Motif, PAQUET, Suite};
use xhci::politique::Fonction;
use xhci::usb::Endpoint;
use xhci::{Appareil, Avis, Erreur, Pile, carte};

/// Une clé qui travaille le dit dix fois par seconde.
const SILENCE_MS: u64 = 3000;
/// Une carte qui fabrique une clé peut se taire plus longtemps.
const SILENCE_CARTE_MS: u64 = 15_000;
/// Un toucher attendu compris.
const DUREE_MS: u64 = 60_000;
const ABANDON_MS: u64 = 2000;
const PAUSE_MS: u64 = 500;

/// Ce qu'un protocole met sur ses deux endpoints.
trait Protocole {
    /// Rend la longueur du message, zéro s'il n'y a rien à envoyer.
    fn a_emettre(&mut self, m: &mut [u8; carte::MESSAGE_MAX]) -> usize;
    fn recevoir(&mut self, p: &[u8], fin: bool) -> Suite;
}
impl Protocole for cle::Echange {
    fn a_emettre(&mut self, m: &mut [u8; carte::MESSAGE_MAX]) -> usize {
        cle::Echange::a_emettre(self).map_or(0, |p| {
            m[..PAQUET].copy_from_slice(&p);
            PAQUET
        })
    }
    fn recevoir(&mut self, p: &[u8], _: bool) -> Suite {
        p.try_into().map_or(Suite::Echec(Motif::Trame), |p| cle::Echange::recevoir(self, p))
    }
}
impl Protocole for carte::Echange {
    fn a_emettre(&mut self, m: &mut [u8; carte::MESSAGE_MAX]) -> usize {
        carte::Echange::a_emettre(self, m)
    }
    fn recevoir(&mut self, p: &[u8], fin: bool) -> Suite {
        carte::Echange::recevoir(self, p, fin)
    }
}

/// Endpoints d'une interface, et leurs transferts en vol.
#[derive(Clone, Copy)]
struct Voie {
    entree: u8,
    sortie: u8,
    paquet: usize,
    lecture: bool,
    envoi: bool,
}
impl Voie {
    fn neuve(e: &[Endpoint]) -> Self {
        let (e, s) = if e[0].entrant() { (e[0], e[1]) } else { (e[1], e[0]) };
        Self { entree: e.dci(), sortie: s.dci(), paquet: usize::from(e.mps).min(carte::PAQUET_MAX), lecture: false, envoi: false }
    }
    /// Vrai si quelque chose a bougé, et l'issue de l'échange s'il est fini.
    fn avancer(&mut self, x: &mut impl Protocole, p: &mut Pile<Noyau>, cle: Appareil) -> Result<(bool, Option<Result<usize, Motif>>), Erreur> {
        let mut bouge = false;
        if self.lecture {
            let mut b = [0; carte::PAQUET_MAX];
            if let Some(r) = p.recolter(cle, self.entree, &mut b) {
                self.lecture = false;
                bouge = true;
                let n = r?;
                let s = x.recevoir(&b[..n], n < self.paquet);
                effacer(&mut b[..n]);
                match s {
                    Suite::EnCours => {}
                    Suite::Finie(n) => return Ok((true, Some(Ok(n)))),
                    Suite::Echec(m) => return Ok((true, Some(Err(m)))),
                }
            }
        }
        // Toujours une lecture prête avant d'écrire : la réponse a où arriver.
        if !self.lecture {
            p.recevoir(cle, self.entree, self.paquet)?;
            self.lecture = true;
        }
        if self.envoi && let Some(r) = p.recolter(cle, self.sortie, &mut []) {
            self.envoi = false;
            r?;
        }
        if !self.envoi {
            let mut m = [0; carte::MESSAGE_MAX];
            let n = x.a_emettre(&mut m);
            if n != 0 {
                p.emettre(cle, self.sortie, &m[..n])?;
                effacer(&mut m[..n]);
                self.envoi = true;
                bouge = true;
            }
        }
        Ok((bouge, None))
    }
    /// Endpoints remis au repos, chacun de son côté. Si l'un ne le peut pas, il resterait occupé
    /// et toute la suite échouerait : la clé est reprise comme si elle venait d'être branchée.
    fn relancer(&mut self, p: &mut Pile<Noyau>, cle: Appareil) -> Result<(), Erreur> {
        (self.lecture, self.envoi) = (false, false);
        for dci in [self.entree, self.sortie] {
            match p.relancer(cle, dci, true) {
                Err(e) if e.fatale() => return Err(e),
                Err(e) => {
                    p.c.hw.avis(A_INCIDENT, cle.slot(), 0, cause(&e));
                    p.reprendre_cle(cle);
                }
                Ok(()) => {}
            }
        }
        Ok(())
    }
}
/// Motif, et le code que la clé a donné avec son refus.
fn echec(m: Motif, code: u8) -> u64 {
    (m as u64) << 32 | u64::from(code)
}
fn effacer(b: &mut [u8]) {
    // Sûreté : chaque référence est exclusive et valide.
    b.iter_mut().for_each(|o| unsafe { core::ptr::write_volatile(o, 0) });
}

pub struct Lecteur {
    /// Clé branchée, son interface FIDO, et sa carte à puce si elle en a une.
    cle: Option<(Appareil, Voie, Option<Voie>)>,
    fido: cle::Echange,
    carte: carte::Echange,
    debut: u64,
    entendue: u64,
    /// Dernier pas : un silence ne compte que si le pilote écoutait.
    vue: u64,
    tard: bool,
    /// Échange raté d'une clé qu'on reprend : annoncé une fois qu'elle est partie.
    ratee: Option<u64>,
}

impl Lecteur {
    pub const fn neuf() -> Self {
        Self { cle: None, fido: cle::Echange::neuf(), carte: carte::Echange::neuf(), debut: 0, entendue: 0, vue: 0, tard: false, ratee: None }
    }
    /// Arrivée et départ de la clé. Un départ termine l'échange en cours.
    pub fn suivre(&mut self, hw: Noyau, a: &Avis) {
        match a {
            Avis::Arrivee(x, d, Fonction::Cle(i)) => {
                self.cle = Some((*x, Voie::neuve(i.endpoints()), d.interfaces.carte().map(|c| Voie::neuve(&c))));
                hw.avis(A_CLE, x.slot(), d.port, 0);
            }
            Avis::Depart(x) if self.cle.is_some_and(|(c, ..)| c == *x) => {
                if let Some(v) = self.ratee.take() {
                    hw.avis(A_CLE_FAITE, x.slot(), 0, v);
                } else if self.en_cours() {
                    self.rendre(hw, Err(Motif::Partie));
                }
                self.cle = None;
            }
            _ => {}
        }
    }
    fn en_cours(&self) -> bool {
        self.fido.en_cours() || self.carte.en_cours()
    }
    pub fn commencer(&mut self, hw: Noyau) {
        let n = hw.appel(CLE_LIRE, 0, 0) as usize;
        let alea = hw.appel(HEURE, 0, 0);
        let remplir = |b: &mut [u8]| {
            for (rang, mot) in b.chunks_mut(8).enumerate() {
                mot.copy_from_slice(&hw.appel(CLE_LIRE, rang as u32 + 1, 0).to_le_bytes()[..mot.len()]);
            }
            true
        };
        // Une commande de carte à puce commence par zéro, qu'aucune commande CTAP2 n'utilise.
        let a_carte = n != 0 && hw.appel(CLE_LIRE, 1, 0) as u8 == 0;
        self.ratee = None;
        let pose = if a_carte { self.carte.commencer(n, remplir) } else { self.fido.commencer(alea ^ n as u64 ^ 0x4e6f_7661, n, remplir) };
        (self.debut, self.entendue, self.vue, self.tard) = (alea, alea, alea, false);
        let r = match self.cle {
            _ if !pose => Err(Motif::Trame),
            None => Err(Motif::Partie),
            Some((_, _, None)) if a_carte => Ok(self.carte.absente()),
            _ => return,
        };
        self.rendre(hw, r);
    }
    pub fn annuler(&mut self, hw: Noyau) {
        self.fido.annuler();
        // Une carte ne s'interrompt pas : sa réponse sera ignorée.
        if self.carte.en_cours() {
            self.rendre(hw, Err(Motif::Delai));
        }
    }
    fn rendre(&mut self, hw: Noyau, r: Result<usize, Motif>) {
        let valeur = match r {
            Ok(n) => {
                let b = if self.carte.reponse().is_empty() { self.fido.reponse() } else { self.carte.reponse() };
                for (rang, mot) in b.chunks(8).enumerate() {
                    let mut m = [0; 8];
                    m[..mot.len()].copy_from_slice(mot);
                    hw.appel(CLE_POSER, rang as u32, u64::from_le_bytes(m));
                }
                n as u64
            }
            Err(m) => echec(m, self.fido.code()),
        };
        self.fido.oublier();
        self.carte.oublier();
        hw.avis(A_CLE_FAITE, self.cle.map_or(0, |(c, ..)| c.slot()), 0, valeur);
    }

    /// Fait avancer l'échange. Vrai si quelque chose a bougé.
    pub fn pas(&mut self, p: &mut Pile<Noyau>) -> Result<bool, Erreur> {
        let hw = p.c.hw;
        let a_carte = self.carte.en_cours();
        let Some((cle, fido, carte)) = self.cle.as_mut().filter(|_| a_carte || self.fido.en_cours()) else { return Ok(false) };
        let cle = *cle;
        let voie = carte.as_mut().filter(|_| a_carte).unwrap_or(fido);
        let r = if a_carte { voie.avancer(&mut self.carte, p, cle) } else { voie.avancer(&mut self.fido, p, cle) };
        let (bouge, issue) = match r {
            Ok(x) => x,
            Err(e) if e.fatale() => return Err(e),
            Err(e) => {
                hw.avis(A_INCIDENT, cle.slot(), 0, cause(&e));
                voie.relancer(p, cle)?;
                (true, Some(Err(Motif::Partie)))
            }
        };
        let maintenant = hw.appel(HEURE, 0, 0);
        // Le pilote a pu être retenu par une écriture, clé de démarrage lente.
        if bouge || maintenant - self.vue > PAUSE_MS {
            self.entendue = maintenant;
        }
        self.vue = maintenant;
        let silence = if a_carte { SILENCE_CARTE_MS } else { SILENCE_MS };
        if maintenant - self.debut > DUREE_MS && !self.tard {
            // Prévenue, la clé cesse d'attendre un toucher : elle reste prête pour la suite.
            self.tard = true;
            self.fido.annuler();
        }
        let tard = maintenant - self.entendue > silence || maintenant - self.debut > DUREE_MS + ABANDON_MS;
        if let Some(r) = issue.or(tard.then_some(Err(Motif::Delai))) {
            if a_carte {
                // Une lecture encore en vol garde le sien, vide.
                for dci in [voie.entree, voie.sortie] {
                    let _ = p.oublier(cle, dci);
                }
            }
            match r {
                // Sans cela, une clé bloquée refuse chaque échange jusqu'à ce qu'on la débranche.
                // Le service n'est prévenu qu'à son départ : il attend alors son retour.
                Err(m @ (Motif::Delai | Motif::Refus | Motif::Trame)) if !a_carte => {
                    self.ratee = Some(echec(m, self.fido.code()));
                    self.fido.oublier();
                    p.reprendre_cle(cle);
                }
                r => self.rendre(hw, r),
            }
        }
        Ok(bouge)
    }
}
