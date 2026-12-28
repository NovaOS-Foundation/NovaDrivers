// SPDX-License-Identifier: MIT
//! Pile USB : hubs, branchement et retrait à chaud, admission des appareils.
//!
//! [`Pile::avancer`] fait progresser le bus et rend des [`Avis`]. Un appareil
//! refusé ou en attente n'est jamais configuré : il est au plus adressé, le
//! temps de lire ses descripteurs. Un appareil retiré emporte sa descendance,
//! et sa date interdit qu'un ancien [`Appareil`] désigne son successeur.
use crate::controleur::{Controleur, Peripherique, Place, MAX_SLOTS};
use crate::memoire::Materiel;
use crate::politique::{Epreuve, Etape, Fonction, Politique, Situation, Verdict, CHIFFRES};
use crate::registres::*;
use crate::usb::{self, Interface, Support};
use crate::Erreur;

pub const MAX_HUBS: usize = 8;
/// Hubs traversés au plus entre la racine et un appareil (§8.9 USB 3.2).
pub const MAX_PROFONDEUR: u8 = 5;
/// Stabilité exigée d'une connexion (USB 2.0 §7.1.7.3, TATTDB).
const STABILITE_US: u32 = 100_000;
const D_RESET_HUB_MS: u32 = 500;
/// Erreurs de suite tolérées sur l'endpoint d'un hub ou d'un clavier.
const MAX_ERREURS: u8 = 3;
/// Repos laissé à une clé avant de relire son interface.
const RELECTURE_US: u32 = 50_000;
/// Tentatives sur une erreur de transaction pendant l'énumération.
const TENTATIVES: u8 = 3;

/// Désigne un appareil présent. Périmé dès son retrait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appareil {
    slot: u8,
    date: u64,
}
impl Appareil {
    pub fn slot(&self) -> u8 {
        self.slot
    }
    /// Distingue deux appareils passés par le même slot.
    pub fn date(&self) -> u64 {
        self.date
    }
}

/// Qui accorde l'entrée d'un nouveau clavier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accord {
    ClavierInterne,
    Clavier(Appareil),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Avis {
    /// Admis et configuré.
    Arrivee(Appareil, Peripherique, Fonction),
    /// Clavier bloqué, à accepter depuis un clavier déjà autorisé.
    Demande(Appareil, Peripherique),
    /// Clé ou disque bloqué, à accepter de la même façon.
    DemandeSupport(Appareil, Peripherique),
    /// Premier clavier : tirer un code, l'afficher, puis [`Pile::eprouver`].
    EpreuveRequise(Appareil, Peripherique),
    /// Résultat d'un code recopié.
    Epreuve(Appareil, Etape),
    /// Refusé par la politique. Port racine et route.
    Refus(Place, Peripherique, &'static str),
    /// Port ou appareil en défaut. Le port attend un nouveau branchement.
    Echec(Place, Erreur),
    /// Lecture manquée d'un appareil admis ou jugé, qui garde ses droits.
    Incident(Appareil, Erreur),
    Depart(Appareil),
    /// Rapport Boot d'un clavier autorisé.
    Rapport(Appareil, [u8; 8]),
    /// Rapport d'un clavier que juge l'appelant ([`Pile::faire_juger`]).
    AJuger(Appareil, [u8; 8]),
}

#[derive(Clone, Copy, PartialEq)]
enum Etat {
    /// Adressé, non configuré.
    Attente(Interface),
    AttenteSupport(Support),
    AttenteEpreuve(Interface),
    Epreuve(Interface, Epreuve),
    /// Lu, mais jugé par l'appelant.
    Juge(Interface),
    Actif(Fonction),
}

#[derive(Clone, Copy)]
struct Membre {
    app: Appareil,
    desc: Peripherique,
    etat: Etat,
    /// Courant réservé sur le port, en mA.
    courant: u16,
    erreurs: u8,
}

#[derive(Clone, Copy)]
struct Hub {
    slot: u8,
    ports: u8,
    ss: bool,
    /// Alimentation propre : chaque port fournit le courant maximal.
    autonome: bool,
    /// Courant que l'hôte lui a accordé.
    accorde: u16,
    dci: u8,
    a_voir: u32,
    bloques: u32,
}

/// Changements d'un port : cinq premiers bits communs, le reste en USB 3.
const CHANGEMENTS_HUB: [(u16, u16); 8] = [(0, 16), (1, 17), (2, 18), (3, 19), (4, 20), (5, 29), (6, 25), (7, 26)];

pub struct Pile<H: Materiel> {
    pub c: Controleur<H>,
    politique: Politique,
    membres: [Option<Membre>; MAX_SLOTS + 1],
    hubs: [Option<Hub>; MAX_HUBS],
    date: u64,
    /// Ports racine dont l'appareil est refusé jusqu'au prochain branchement.
    bloques: u64,
    a_voir: u64,
    verrouillee: bool,
    /// Session verrouillée, mais une clé de sécurité est attendue : elle seule peut entrer.
    cherche_cle: bool,
    /// Des claviers en attente sont peut-être des clés mal lues : à relire.
    a_relire: bool,
    /// Clé dont un endpoint ne se remet pas au repos : à reprendre depuis le début.
    a_reprendre: Option<Appareil>,
}

type Sortie<'a> = &'a mut dyn FnMut(Avis);

/// Ne laisse remonter que les pannes du contrôleur. Une erreur propre à un
/// appareil devient `false`.
fn tolerer(r: Result<(), Erreur>) -> Result<bool, Erreur> {
    match r {
        Ok(()) => Ok(true),
        Err(e) if e.fatale() => Err(e),
        Err(_) => Ok(false),
    }
}

impl<H: Materiel> Pile<H> {
    pub fn neuve(mut c: Controleur<H>, politique: Politique) -> Self {
        let a_voir = c.ports_connectes();
        Self {
            c,
            politique,
            membres: [None; MAX_SLOTS + 1],
            hubs: [None; MAX_HUBS],
            date: 0,
            bloques: 0,
            a_voir,
            verrouillee: false,
            cherche_cle: false,
            a_relire: false,
            a_reprendre: None,
        }
    }

    // --- État ---------------------------------------------------------------

    fn membre(&self, a: Appareil) -> Result<&Membre, Erreur> {
        self.membres.get(a.slot as usize).and_then(|m| m.as_ref()).filter(|m| m.app == a).ok_or(Erreur::Deconnecte)
    }
    /// L'appareil présent de ce slot, s'il a toujours cette date.
    pub fn appareil(&self, slot: u8, date: u64) -> Option<Appareil> {
        let a = Appareil { slot, date };
        self.present(a).then_some(a)
    }
    pub fn present(&self, a: Appareil) -> bool {
        self.membre(a).is_ok()
    }
    /// Un clavier autorisé et un clavier en attente, s'ils existent : de quoi
    /// poser la question sur le premier.
    pub fn claviers(&self) -> (Option<Appareil>, Option<Appareil>) {
        let trouver = |g: fn(&Etat) -> bool| self.membres.iter().flatten().find(|m| g(&m.etat)).map(|m| m.app);
        (trouver(|e| matches!(e, Etat::Actif(Fonction::Clavier(_)))), trouver(|e| matches!(e, Etat::Attente(_))))
    }
    fn poser_etat(&mut self, slot: u8, etat: Etat) {
        if let Some(m) = self.membres[slot as usize].as_mut() {
            m.etat = etat;
        }
    }
    fn clavier_autorise(&self) -> bool {
        self.membres.iter().flatten().any(|m| matches!(m.etat, Etat::Actif(Fonction::Clavier(_))))
    }
    fn situation(&self) -> Situation {
        Situation {
            verrouillee: self.verrouillee,
            clavier_autorise: self.clavier_autorise(),
            epreuve_en_cours: self.membres.iter().flatten().any(|m| matches!(m.etat, Etat::AttenteEpreuve(_) | Etat::Epreuve(..))),
        }
    }

    /// Session verrouillée : aucun nouvel appareil. Ceux qui attendaient une
    /// décision sont retirés ; les appareils déjà admis continuent.
    pub fn verrouiller(&mut self, f: Sortie) -> Result<(), Erreur> {
        (self.verrouillee, self.cherche_cle) = (true, false);
        for s in 1..=MAX_SLOTS as u8 {
            if self.membres[s as usize].is_some_and(|m| !matches!(m.etat, Etat::Actif(_))) {
                self.refuser_slot(s, f)?;
            }
        }
        Ok(())
    }
    /// Réexamine les ports occupés que le verrouillage avait écartés, comme
    /// après un branchement : rien n'est admis sans passer par la politique.
    pub fn deverrouiller(&mut self) {
        (self.verrouillee, self.cherche_cle) = (false, false);
        self.revoir_ports();
    }
    /// Une clé de sécurité est attendue. Les ports écartés sont revus pour elle : le verrou,
    /// une lecture manquée ou une autre clé avaient pu l'y laisser. Session verrouillée, elle
    /// entre et rien d'autre.
    pub fn chercher_cle(&mut self, oui: bool) {
        if self.cherche_cle != oui {
            self.cherche_cle = oui;
            self.a_relire = oui;
            if oui {
                self.revoir_ports();
            }
        }
    }
    /// Reprend une clé de sécurité comme si elle venait d'être rebranchée, au prochain pas.
    pub fn reprendre_cle(&mut self, a: Appareil) {
        self.a_reprendre = Some(a);
    }
    /// Une clé dont l'interface n'a pas pu être lue passe pour un clavier, qui attend un accord
    /// et occupe son port. Elle est relue depuis le début ; un clavier admis n'est pas touché.
    fn relire_cles(&mut self, f: Sortie) -> Result<(), Erreur> {
        if let Some(a) = self.a_reprendre.take().filter(|a| self.present(*a)) {
            self.refuser_slot(a.slot, f)?;
            self.revoir_ports();
        }
        if !core::mem::take(&mut self.a_relire) {
            return Ok(());
        }
        for s in 1..=MAX_SLOTS as u8 {
            let attend = |m: &Membre| matches!(m.etat, Etat::Attente(_) | Etat::AttenteEpreuve(_) | Etat::Juge(_));
            if self.membres[s as usize].is_some_and(|m| attend(&m) && self.politique.candidate_cle(&m.desc).is_some()) {
                self.refuser_slot(s, f)?;
                self.revoir_ports();
            }
        }
        Ok(())
    }
    fn revoir_ports(&mut self) {
        self.a_voir |= core::mem::take(&mut self.bloques);
        for h in self.hubs.iter_mut().flatten() {
            h.a_voir |= core::mem::take(&mut h.bloques);
        }
    }

    // --- Décisions ------------------------------------------------------------

    /// Accepte un clavier ou un support en attente. L'accord doit venir d'un clavier qui
    /// est lui-même autorisé et présent.
    pub fn accepter(&mut self, a: Appareil, accord: Accord, f: Sortie) -> Result<(), Erreur> {
        if self.verrouillee {
            return Err(Erreur::Refus("session verrouillée"));
        }
        let valable = match accord {
            Accord::ClavierInterne => self.politique.clavier_interne,
            Accord::Clavier(c) => matches!(self.membre(c)?.etat, Etat::Actif(Fonction::Clavier(_))),
        };
        if !valable {
            return Err(Erreur::Refus("accord sans clavier autorisé"));
        }
        let m = *self.membre(a)?;
        let i = match m.etat {
            Etat::Attente(i) => i,
            Etat::AttenteSupport(i) => return self.ouvrir_support(a, &m.desc, i, f),
            _ => return Err(Erreur::Refus("aucune demande en attente")),
        };
        self.activer_clavier(a, &i, f)?;
        self.poser_etat(a.slot, Etat::Actif(Fonction::Clavier(i)));
        f(Avis::Arrivee(a, m.desc, Fonction::Clavier(i)));
        Ok(())
    }

    fn ouvrir_support(&mut self, a: Appareil, d: &Peripherique, s: Support, f: Sortie) -> Result<(), Erreur> {
        let r = (|| {
            self.c.configurer(d.slot, d.config.valeur)?;
            if s.alternative != 0 {
                self.c.choisir_alternative(d.slot, s.interface, s.alternative)?;
            }
            s.voies().iter().try_for_each(|e| self.c.ouvrir_endpoint(d.slot, e))
        })();
        if let Err(e) = r {
            if !e.fatale() {
                self.refuser_slot(a.slot, f)?;
            }
            return Err(e);
        }
        self.poser_etat(a.slot, Etat::Actif(Fonction::Support(s)));
        f(Avis::Arrivee(a, *d, Fonction::Support(s)));
        Ok(())
    }

    /// Commence l'épreuve avec un code tiré par l'appelant d'un aléa sûr.
    pub fn eprouver(&mut self, a: Appareil, code: [u8; CHIFFRES], f: Sortie) -> Result<(), Erreur> {
        if self.verrouillee {
            return Err(Erreur::Refus("session verrouillée"));
        }
        let Etat::AttenteEpreuve(i) = self.membre(a)?.etat else {
            return Err(Erreur::Refus("aucune épreuve attendue"));
        };
        let e = Epreuve::neuve(code).ok_or(Erreur::Refus("code d'épreuve"))?;
        self.activer_clavier(a, &i, f)?;
        self.poser_etat(a.slot, Etat::Epreuve(i, e));
        Ok(())
    }

    /// Fait lire un clavier en attente par l'appelant, qui juge ses frappes.
    /// Réservé à une politique où l'accord vient de l'extérieur.
    pub fn faire_juger(&mut self, a: Appareil, f: Sortie) -> Result<(), Erreur> {
        // Déjà lu : l'appelant a seulement changé de code.
        if matches!(self.membre(a)?.etat, Etat::Juge(_)) && !self.verrouillee {
            return Ok(());
        }
        let i = self.a_decider(a)?;
        self.activer_clavier(a, &i, f)?;
        self.poser_etat(a.slot, Etat::Juge(i));
        Ok(())
    }
    /// Admet un clavier en attente ou jugé, sur décision de l'appelant.
    pub fn admettre(&mut self, a: Appareil, f: Sortie) -> Result<(), Erreur> {
        let m = *self.membre(a)?;
        let i = if let Etat::Juge(i) = m.etat { i } else { return self.accepter(a, Accord::ClavierInterne, f) };
        if self.verrouillee {
            return Err(Erreur::Refus("session verrouillée"));
        }
        self.poser_etat(a.slot, Etat::Actif(Fonction::Clavier(i)));
        f(Avis::Arrivee(a, m.desc, Fonction::Clavier(i)));
        Ok(())
    }
    fn a_decider(&self, a: Appareil) -> Result<Interface, Erreur> {
        match self.membre(a)?.etat {
            _ if self.verrouillee => Err(Erreur::Refus("session verrouillée")),
            Etat::Attente(i) if self.politique.clavier_interne => Ok(i),
            _ => Err(Erreur::Refus("aucune demande en attente")),
        }
    }

    /// Écarte un appareil jusqu'à son prochain branchement.
    pub fn refuser(&mut self, a: Appareil, f: Sortie) -> Result<(), Erreur> {
        self.membre(a)?;
        self.refuser_slot(a.slot, f)?;
        self.revoir_attentes(f)
    }

    fn refuser_slot(&mut self, slot: u8, f: Sortie) -> Result<(), Erreur> {
        if let Some(p) = self.c.place(slot) {
            self.bloquer(&p);
        }
        self.retirer(slot, f)
    }

    /// Un clavier qui attendait derrière une épreuve terminée est rejugé.
    fn revoir_attentes(&mut self, f: Sortie) -> Result<(), Erreur> {
        if self.verrouillee || self.politique.clavier_interne {
            return Ok(());
        }
        let s = self.situation();
        if s.clavier_autorise || s.epreuve_en_cours {
            return Ok(());
        }
        for m in self.membres.iter_mut().flatten() {
            if let Etat::Attente(i) = m.etat {
                m.etat = Etat::AttenteEpreuve(i);
                f(Avis::EpreuveRequise(m.app, m.desc));
                break;
            }
        }
        Ok(())
    }

    // --- Progression ------------------------------------------------------------

    /// Fait avancer le bus d'un pas. Une erreur rendue ici est celle du
    /// contrôleur : la pile ne doit plus servir et la liaison doit fermer
    /// l'accès mémoire du contrôleur.
    pub fn avancer(&mut self, f: Sortie) -> Result<(), Erreur> {
        self.c.pomper()?;
        self.relire_cles(f)?;
        self.a_voir |= self.c.prendre_changements();
        for p in 1..=self.c.cap.max_ports {
            if self.a_voir & 1 << p != 0 {
                self.a_voir &= !(1 << p);
                self.voir_racine(p, f)?;
            }
        }
        for n in 0..MAX_HUBS {
            self.voir_hub(n, f)?;
        }
        for s in 1..=MAX_SLOTS as u8 {
            self.lire_clavier(s, f)?;
        }
        Ok(())
    }

    fn voir_racine(&mut self, port: u8, f: Sortie) -> Result<(), Erreur> {
        let v = self.c.portsc(port);
        self.c.acquitter_port(port);
        let connecte = v & PS_CCS != 0;
        let change = v & PS_CSC != 0;
        if change || !connecte {
            self.bloques &= !(1 << port);
        }
        if let Some(s) = self.c.occupant(0, port) {
            if !change && connecte && v & PS_PED != 0 {
                return Ok(());
            }
            self.retirer(s, f)?;
            self.revoir_attentes(f)?;
        }
        if !connecte || self.bloques & 1 << port != 0 {
            return Ok(());
        }
        // Tout échec ou refus ci-dessous vaut jusqu'au prochain branchement.
        self.bloques |= 1 << port;
        let mut place = Place { port, ..Default::default() };
        if v & PS_OCA != 0 {
            f(Avis::Echec(place, Erreur::Refus("surintensité")));
            return Ok(());
        }
        if self.verrouillee && !self.cherche_cle {
            return Ok(());
        }
        self.c.hw.attendre_us(STABILITE_US);
        let v = self.c.portsc(port);
        if v & PS_CCS == 0 || v & PS_CSC != 0 {
            // Connexion instable : le changement sera revu au prochain pas.
            self.bloques &= !(1 << port);
            self.a_voir |= 1 << port;
            return Ok(());
        }
        let mut reste = TENTATIVES;
        loop {
            reste -= 1;
            let r = self.c.preparer_port(port).and_then(|v| {
                place.vitesse = v;
                self.c.ouvrir(place)
            });
            match r {
                Err(Erreur::Completion(crate::trb::CC_TRANSACTION)) if reste > 0 => continue,
                r => return self.juger(place, r, f),
            }
        }
    }

    /// Suite commune à un port racine et à un port de hub. Le port est déjà
    /// bloqué ; seule une admission ou une attente l'ouvre.
    fn juger(&mut self, place: Place, r: Result<Peripherique, Erreur>, f: Sortie) -> Result<(), Erreur> {
        let desc = match r {
            Ok(d) => d,
            Err(e) if e.fatale() => return Err(e),
            Err(e) => {
                f(Avis::Echec(place, e));
                return Ok(());
            }
        };
        let slot = desc.slot;
        self.date += 1;
        let app = Appareil { slot, date: self.date };
        let verdict = match self.reconnaitre_cle(&desc)? {
            Some(_) if self.membres.iter().flatten().any(|m| matches!(m.etat, Etat::Actif(Fonction::Cle(_)))) => {
                Verdict::Refuser("une seule clé de sécurité à la fois")
            }
            Some(i) => Verdict::Admettre(Fonction::Cle(i)),
            None => self.politique.juger(&desc, self.situation()),
        };
        let verdict = match verdict {
            Verdict::Refuser(motif) => {
                self.c.desactiver(slot)?;
                f(Avis::Refus(place, desc, motif));
                return Ok(());
            }
            v => v,
        };
        let courant = desc.config.puissance as u16 * if place.vitesse == SUPER { 8 } else { 2 };
        if courant > self.courant_libre(&place) {
            self.c.desactiver(slot)?;
            f(Avis::Refus(place, desc, "budget de courant dépassé"));
            return Ok(());
        }
        let etat = match verdict {
            Verdict::Admettre(x) => Etat::Actif(x),
            Verdict::Demander(i) => Etat::Attente(i),
            Verdict::DemanderSupport(i) => Etat::AttenteSupport(i),
            Verdict::Eprouver(i) => Etat::AttenteEpreuve(i),
            Verdict::Refuser(_) => return Ok(()),
        };
        self.membres[slot as usize] = Some(Membre { app, desc, etat, courant, erreurs: 0 });
        match etat {
            Etat::Actif(x) => {
                let r = match x {
                    Fonction::Hub => self.activer_hub(place, &desc, courant),
                    Fonction::Clavier(i) | Fonction::Autre(i) => self.activer(&desc, i.endpoints()),
                    Fonction::Cle(i) => self.activer(&desc, i.endpoints())
                        .and_then(|()| desc.interfaces.carte().iter().flatten().try_for_each(|e| self.c.ouvrir_endpoint(slot, e))),
                    // Jamais admis d'office : ouvert par `ouvrir_support`.
                    Fonction::Support(_) => Err(Erreur::Refus("support sans accord")),
                };
                if let Err(e) = r {
                    if e.fatale() {
                        return Err(e);
                    }
                    f(Avis::Echec(place, e));
                    return self.retirer(slot, f);
                }
                f(Avis::Arrivee(app, desc, x));
            }
            Etat::Attente(_) => f(Avis::Demande(app, desc)),
            Etat::AttenteSupport(_) => f(Avis::DemandeSupport(app, desc)),
            _ => f(Avis::EpreuveRequise(app, desc)),
        }
        Ok(())
    }

    /// Interface FIDO d'une clé de sécurité, confirmée par son descripteur de rapport. Il ne
    /// se lit qu'une fois l'appareil configuré. Aucun endpoint n'est ouvert : un clavier de
    /// l'appareil reste muet. Une lecture manquée ne donne aucun droit.
    fn reconnaitre_cle(&mut self, d: &Peripherique) -> Result<Option<Interface>, Erreur> {
        let Some(i) = self.politique.candidate_cle(d).filter(|_| !self.verrouillee || self.cherche_cle) else { return Ok(None) };
        let mut b = [0u8; usb::RAPPORT_MAX];
        let mut lire = |c: &mut Controleur<H>| c.configurer(d.slot, d.config.valeur)
            .and_then(|()| c.controle(d.slot, usb::get_rapport_hid(i.numero, i.rapport), &mut b));
        // Une clé à peine branchée peut manquer une réponse.
        let mut r = lire(&mut self.c);
        for _ in 1..TENTATIVES {
            if r.as_ref().is_ok_and(|n| *n == i.rapport as usize) || r.as_ref().is_err_and(|e| e.fatale()) {
                break;
            }
            self.c.hw.attendre_us(RELECTURE_US);
            r = lire(&mut self.c);
        }
        match r {
            Ok(n) => Ok((n == i.rapport as usize && usb::rapport_fido(&b[..n])).then_some(i)),
            Err(e) if e.fatale() => Err(e),
            Err(_) => Ok(None),
        }
    }

    /// Courant encore disponible pour un appareil à cette place (USB 2.0
    /// §7.2.1, USB 3.2 §11.4.1).
    fn courant_libre(&self, p: &Place) -> u16 {
        let (plein, unite) = if p.vitesse == SUPER { (900, 150) } else { (500, 100) };
        let Some(h) = self.hubs.iter().flatten().find(|h| h.slot == p.parent) else {
            return plein; // port racine
        };
        if h.autonome {
            return plein;
        }
        // Hub alimenté par le bus : une unité par port, prise sur sa part.
        let pris: u16 = (1..=MAX_SLOTS as u8)
            .filter(|&s| self.c.place(s).is_some_and(|q| q.parent == h.slot))
            .filter_map(|s| self.membres[s as usize].map(|m| m.courant))
            .sum();
        unite.min(plein.saturating_sub(h.accorde).saturating_sub(pris))
    }

    fn activer(&mut self, d: &Peripherique, eps: &[usb::Endpoint]) -> Result<(), Erreur> {
        self.c.configurer(d.slot, d.config.valeur)?;
        eps.iter().filter(|e| matches!(e.type_, usb::EP_BULK | usb::EP_INTERRUPT)).try_for_each(|e| self.c.ouvrir_endpoint(d.slot, e))
    }

    fn entree_interrupt(i: &Interface) -> Result<usb::Endpoint, Erreur> {
        i.endpoints().iter().copied().find(|e| e.type_ == usb::EP_INTERRUPT && e.entrant()).ok_or(Erreur::Refus("endpoint Interrupt IN absent"))
    }

    /// Une activation ratée retire le clavier : pas d'état intermédiaire.
    fn activer_clavier(&mut self, a: Appareil, i: &Interface, f: Sortie) -> Result<(), Erreur> {
        let d = self.membre(a)?.desc;
        let r = (|| {
            let e = Self::entree_interrupt(i)?;
            self.activer(&d, &[e])?;
            self.c.controle(d.slot, usb::set_protocol_boot(i.numero), &mut [])?;
            // Facultatif pour un appareil ; sans lui, il répète ses rapports.
            match self.c.controle(d.slot, usb::set_idle(i.numero), &mut []) {
                Ok(_) | Err(Erreur::Stall) => {}
                Err(e) => return Err(e),
            }
            self.c.recevoir(d.slot, e.dci(), longueur_rapport(&e))
        })();
        if let Err(e) = r {
            if !e.fatale() {
                self.refuser_slot(a.slot, f)?;
            }
            return Err(e);
        }
        Ok(())
    }

    // --- Hubs --------------------------------------------------------------------

    fn activer_hub(&mut self, place: Place, d: &Peripherique, courant: u16) -> Result<(), Erreur> {
        if place.profondeur >= MAX_PROFONDEUR {
            return Err(Erreur::Refus("trop de hubs en cascade"));
        }
        let libre = self.hubs.iter().position(|h| h.is_none()).ok_or(Erreur::Refus("trop de hubs"))?;
        let ss = place.vitesse == SUPER;
        let e = Self::entree_interrupt(&d.interfaces.liste[0])?;
        self.c.configurer(d.slot, d.config.valeur)?;
        let mut b = [0u8; 12];
        let n = self.c.controle(d.slot, usb::get_hub_descriptor(ss), &mut b)?;
        let h = usb::descripteur_hub(&b[..n], ss).ok_or(Erreur::Refus("descripteur Hub"))?;
        let n = self.c.controle(d.slot, usb::get_status_appareil(), &mut b)?;
        if n < 2 {
            return Err(Erreur::Refus("état du hub"));
        }
        let autonome = b[0] & 1 != 0;
        self.c.declarer_hub(d.slot, h.ports, if place.vitesse == HIGH { h.ttt } else { 0 })?;
        if ss {
            self.c.controle(d.slot, usb::set_hub_depth(place.profondeur), &mut [])?;
        }
        self.c.ouvrir_endpoint(d.slot, &e)?;
        for p in 1..=h.ports {
            self.c.controle(d.slot, usb::port_feature(p, usb::PORT_POWER, true), &mut [])?;
        }
        self.c.hw.attendre_us(h.delai_ms.max(20) * 1000);
        self.c.recevoir(d.slot, e.dci(), longueur_statut(h.ports, &e))?;
        // Les ports déjà occupés ne sont pas forcément signalés : tous sont vus.
        self.hubs[libre] = Some(Hub { slot: d.slot, ports: h.ports, ss, autonome, accorde: courant, dci: e.dci(), a_voir: (2 << h.ports) - 2, bloques: 0 });
        Ok(())
    }

    fn voir_hub(&mut self, n: usize, f: Sortie) -> Result<(), Erreur> {
        let Some(h) = self.hubs[n] else { return Ok(()) };
        let mut b = [0u8; 64];
        match self.c.recolter(h.slot, h.dci, &mut b) {
            None => {}
            Some(Ok(l)) => {
                let mut m = [0u8; 4];
                let l = l.min(4);
                m[..l].copy_from_slice(&b[..l]);
                let vus = u32::from_le_bytes(m) & ((2 << h.ports) - 1);
                if let Some(h) = self.hubs[n].as_mut() {
                    h.a_voir |= vus;
                }
                let e = self.reprendre_lecture(h.slot, h.dci, None);
                self.compter(h.slot, e, f)?;
            }
            Some(Err(e)) => {
                let e = self.reprendre_lecture(h.slot, h.dci, Some(e));
                self.compter(h.slot, e, f)?;
            }
        }
        for p in 0..=h.ports {
            // Le hub peut disparaître entre deux ports, et sa place servir à un autre.
            let Some(x) = self.hubs[n].as_mut().filter(|x| x.slot == h.slot) else { return Ok(()) };
            if x.a_voir & 1 << p == 0 {
                continue;
            }
            x.a_voir &= !(1 << p);
            let r = if p == 0 { self.voir_etat_hub(&h) } else { self.voir_port(n, &h, p, f) };
            if let Err(e) = r {
                if e.fatale() {
                    return Err(e);
                }
                if let Some(x) = self.hubs[n].as_mut().filter(|x| x.slot == h.slot) {
                    x.a_voir |= 1 << p;
                }
                return self.compter(h.slot, Err(e), f);
            }
            if let Some(m) = self.membres[h.slot as usize].as_mut() {
                m.erreurs = 0;
            }
        }
        Ok(())
    }

    /// Lit l'état d'un port (0 : le hub) et rend `(état, changements)`.
    fn etat_port(&mut self, slot: u8, port: u8) -> Result<(u16, u16), Erreur> {
        let mut b = [0u8; 4];
        if self.c.controle(slot, usb::get_status_hub(port), &mut b)? != 4 {
            return Err(Erreur::Refus("état de port tronqué"));
        }
        Ok((u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]])))
    }
    fn voir_etat_hub(&mut self, h: &Hub) -> Result<(), Erreur> {
        let (_, change) = self.etat_port(h.slot, 0)?;
        for bit in 0..2u16 {
            if change & 1 << bit != 0 {
                self.c.controle(h.slot, usb::port_feature(0, bit, false), &mut [])?;
            }
        }
        Ok(())
    }
    /// État du port, ses changements une fois acquittés.
    fn relever_port(&mut self, h: &Hub, port: u8) -> Result<(u16, u16), Erreur> {
        let (etat, change) = self.etat_port(h.slot, port)?;
        for (bit, feature) in CHANGEMENTS_HUB {
            // En USB 3, les bits 1 et 2 sont réservés ; en USB 2, au-delà de 4.
            let connu = if h.ss { !matches!(bit, 1 | 2) } else { bit <= 4 };
            if connu && change & 1 << bit != 0 {
                self.c.controle(h.slot, usb::port_feature(port, feature, false), &mut [])?;
            }
        }
        Ok((etat, change))
    }

    fn voir_port(&mut self, n: usize, h: &Hub, port: u8, f: Sortie) -> Result<(), Erreur> {
        let (etat, change) = self.relever_port(h, port)?;
        let connecte = etat & 1 != 0;
        let nouveau = change & 1 != 0;
        let marque = 1u32 << port;
        if nouveau || !connecte {
            self.marquer(n, |x| x.bloques &= !marque);
        }
        if let Some(s) = self.c.occupant(h.slot, port) {
            if !nouveau && connecte && etat & 2 != 0 {
                return Ok(());
            }
            self.retirer(s, f)?;
            self.revoir_attentes(f)?;
        }
        if !connecte || self.hubs[n].is_none_or(|x| x.bloques & marque != 0) {
            return Ok(());
        }
        self.marquer(n, |x| x.bloques |= marque);
        let parent = self.c.place(h.slot).ok_or(Erreur::Deconnecte)?;
        let mut place = Place {
            port: parent.port,
            vitesse: 0,
            route: parent.route | (port as u32) << (4 * parent.profondeur),
            profondeur: parent.profondeur + 1,
            parent: h.slot,
            port_parent: port,
            tt: (0, 0),
        };
        if etat & 1 << 3 != 0 {
            f(Avis::Echec(place, Erreur::Refus("surintensité")));
            return Ok(());
        }
        if self.verrouillee && !self.cherche_cle {
            return Ok(());
        }
        self.c.hw.attendre_us(STABILITE_US);
        let (etat, change) = self.relever_port(h, port)?;
        if etat & 1 == 0 || change & 1 != 0 {
            self.marquer(n, |x| {
                x.bloques &= !marque;
                x.a_voir |= marque;
            });
            return Ok(());
        }
        let mut reste = TENTATIVES;
        loop {
            reste -= 1;
            let etat = match self.reinitialiser_port(h, port) {
                Ok(e) => e,
                // Le hub répond : c'est le port ou l'appareil qui est en cause.
                Err(e @ Erreur::Refus(_)) => {
                    f(Avis::Echec(place, e));
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            place.vitesse = match etat {
                _ if h.ss => SUPER,
                e if e & 1 << 10 != 0 => HIGH,
                e if e & 1 << 9 != 0 => LOW,
                _ => FULL,
            };
            // Un appareil lent derrière un hub High Speed passe par son TT ;
            // plus bas dans la branche, il hérite du même.
            place.tt = match place.vitesse {
                LOW | FULL if parent.vitesse == HIGH => (h.slot, port),
                LOW | FULL => parent.tt,
                _ => (0, 0),
            };
            match self.c.ouvrir(place) {
                Err(Erreur::Completion(crate::trb::CC_TRANSACTION)) if reste > 0 => continue,
                r => return self.juger(place, r, f),
            }
        }
    }

    /// Réinitialise un port USB 2, ou attend la liaison d'un port USB 3.
    fn reinitialiser_port(&mut self, h: &Hub, port: u8) -> Result<u16, Erreur> {
        if !h.ss {
            self.c.controle(h.slot, usb::port_feature(port, usb::PORT_RESET, true), &mut [])?;
        }
        for _ in 0..D_RESET_HUB_MS / 10 {
            self.c.hw.attendre_us(10_000);
            let (etat, change) = self.etat_port(h.slot, port)?;
            if etat & 1 == 0 || change & 1 != 0 {
                // Laissé non acquitté : le retrait sera revu au prochain pas.
                return Err(Erreur::Refus("appareil retiré pendant le reset"));
            }
            if (h.ss || change & 1 << 4 != 0) && etat & 1 << 4 == 0 && etat & 2 != 0 {
                self.relever_port(h, port)?;
                self.c.hw.attendre_us(10_000); // TRSTRCY
                return Ok(etat);
            }
        }
        Err(Erreur::Refus("port de hub non activé après reset"))
    }

    fn marquer(&mut self, n: usize, g: impl FnOnce(&mut Hub)) {
        if let Some(h) = self.hubs[n].as_mut() {
            g(h);
        }
    }
    fn bloquer(&mut self, p: &Place) {
        if p.parent == 0 {
            self.bloques |= 1 << p.port;
        } else if let Some(h) = self.hubs.iter_mut().flatten().find(|h| h.slot == p.parent) {
            h.bloques |= 1 << p.port_parent;
        }
    }

    // --- Lectures périodiques ------------------------------------------------------

    /// Relance la lecture périodique d'un endpoint. L'erreur `e` qui l'a
    /// interrompue est réparée, puis rendue pour être comptée.
    fn reprendre_lecture(&mut self, slot: u8, dci: u8, e: Option<Erreur>) -> Result<(), Erreur> {
        if e.is_some() {
            self.c.relancer(slot, dci, true)?;
        }
        let d = self.membres[slot as usize].ok_or(Erreur::Deconnecte)?;
        let ep = d.desc.interfaces.liste().iter().flat_map(|i| i.endpoints()).find(|x| x.dci() == dci).ok_or(Erreur::Refus("endpoint fermé"))?;
        let l = match self.hubs.iter().flatten().find(|h| h.slot == slot) {
            Some(h) => longueur_statut(h.ports, ep),
            None => longueur_rapport(ep),
        };
        self.c.recevoir(slot, dci, l)?;
        e.map_or(Ok(()), Err)
    }

    /// Compte les erreurs de suite d'un appareil ; à la troisième, il est
    /// écarté jusqu'à son prochain branchement.
    fn compter(&mut self, slot: u8, r: Result<(), Erreur>, f: Sortie) -> Result<(), Erreur> {
        let Err(e) = r else { return Ok(()) };
        if e.fatale() {
            return Err(e);
        }
        let Some(m) = self.membres[slot as usize].as_mut() else { return Ok(()) };
        m.erreurs += 1;
        if m.erreurs < MAX_ERREURS {
            f(Avis::Incident(m.app, e));
            return Ok(());
        }
        if let Some(p) = self.c.place(slot) {
            f(Avis::Echec(p, e));
        }
        self.refuser_slot(slot, f)?;
        self.revoir_attentes(f)
    }

    fn lire_clavier(&mut self, slot: u8, f: Sortie) -> Result<(), Erreur> {
        let Some(m) = self.membres[slot as usize] else { return Ok(()) };
        let (Etat::Epreuve(i, _) | Etat::Juge(i) | Etat::Actif(Fonction::Clavier(i))) = m.etat else { return Ok(()) };
        let dci = Self::entree_interrupt(&i)?.dci();
        let mut b = [0u8; 64];
        let lu = match self.c.recolter(slot, dci, &mut b) {
            None => return Ok(()),
            Some(Ok(n)) if n >= 8 => {
                let e = self.reprendre_lecture(slot, dci, None);
                self.compter(slot, e, f)?;
                Ok(())
            }
            Some(Ok(_)) => {
                let e = self.reprendre_lecture(slot, dci, None);
                e.and(Err(Erreur::Refus("rapport de clavier tronqué")))
            }
            Some(Err(e)) => self.reprendre_lecture(slot, dci, Some(e)),
        };
        if lu.is_err() {
            return self.compter(slot, lu, f);
        }
        let Some(x) = self.membres[slot as usize].as_mut().filter(|x| x.app == m.app) else { return Ok(()) };
        x.erreurs = 0;
        let mut r = [0u8; 8];
        r.copy_from_slice(&b[..8]);
        let e = match &mut x.etat {
            Etat::Epreuve(_, e) => e,
            Etat::Juge(_) => {
                f(Avis::AJuger(m.app, r));
                return Ok(());
            }
            _ => {
                f(Avis::Rapport(m.app, r));
                return Ok(());
            }
        };
        match e.suivre(&r) {
            Etape::EnCours => Ok(()),
            Etape::Recommencer => {
                f(Avis::Epreuve(m.app, Etape::Recommencer));
                Ok(())
            }
            Etape::Reussie => {
                x.etat = Etat::Actif(Fonction::Clavier(i));
                f(Avis::Epreuve(m.app, Etape::Reussie));
                f(Avis::Arrivee(m.app, m.desc, Fonction::Clavier(i)));
                Ok(())
            }
            Etape::Echouee => {
                f(Avis::Epreuve(m.app, Etape::Echouee));
                self.refuser_slot(slot, f)?;
                self.revoir_attentes(f)
            }
        }
    }

    // --- Retrait ----------------------------------------------------------------------

    /// Retire un appareil et toute sa descendance, les plus profonds d'abord.
    fn retirer(&mut self, slot: u8, f: Sortie) -> Result<(), Erreur> {
        // Au plus un slot par tour : la boucle est bornée par leur nombre.
        for _ in 0..=MAX_SLOTS {
            let mut s = slot;
            while let Some(e) = (1..=MAX_SLOTS as u8).find(|&e| self.c.place(e).is_some_and(|p| p.parent == s)) {
                s = e;
            }
            if self.c.place(s).is_some() {
                // Un refus de Disable Slot n'arrête pas le retrait : le cœur
                // a condamné la mémoire du slot.
                tolerer(self.c.desactiver(s))?;
            }
            if let Some(h) = self.hubs.iter_mut().find(|h| h.is_some_and(|h| h.slot == s)) {
                *h = None;
            }
            if let Some(m) = self.membres[s as usize].take() {
                f(Avis::Depart(m.app));
                // Une seconde clé, refusée tant que celle-ci servait, peut la remplacer.
                if matches!(m.etat, Etat::Actif(Fonction::Cle(_))) && (!self.verrouillee || self.cherche_cle) {
                    self.revoir_ports();
                }
            }
            if s == slot {
                break;
            }
        }
        Ok(())
    }

    // --- Pilotes de classe --------------------------------------------------------------

    /// Slot d'un appareil admis hors hub et clavier, qui restent à la pile.
    fn confie(&self, a: Appareil, dci: u8) -> Result<u8, Erreur> {
        match self.membre(a)?.etat {
            Etat::Actif(Fonction::Autre(i) | Fonction::Cle(i)) if i.endpoints().iter().any(|e| e.dci() == dci) => Ok(a.slot),
            Etat::Actif(Fonction::Cle(_)) if self.membre(a)?.desc.interfaces.carte().iter().flatten().any(|e| e.dci() == dci) => Ok(a.slot),
            Etat::Actif(Fonction::Support(s)) if s.voies().iter().any(|e| e.dci() == dci) => Ok(a.slot),
            _ => Err(Erreur::Refus("appareil ou endpoint non confié")),
        }
    }
    pub fn recevoir(&mut self, a: Appareil, dci: u8, longueur: usize) -> Result<(), Erreur> {
        let s = self.confie(a, dci)?;
        self.c.recevoir(s, dci, longueur)
    }
    pub fn emettre(&mut self, a: Appareil, dci: u8, octets: &[u8]) -> Result<(), Erreur> {
        let s = self.confie(a, dci)?;
        self.c.emettre(s, dci, octets)
    }
    /// `None` tant que le transfert est en vol ; `Deconnecte` après un retrait.
    pub fn recolter(&mut self, a: Appareil, dci: u8, lecture: &mut [u8]) -> Option<Result<usize, Erreur>> {
        match self.confie(a, dci) {
            Ok(s) => self.c.recolter(s, dci, lecture),
            Err(e) => Some(Err(e)),
        }
    }
    /// Efface les octets d'un endpoint au repos : ils ont porté un secret en clair.
    pub fn oublier(&mut self, a: Appareil, dci: u8) -> Result<(), Erreur> {
        let s = self.confie(a, dci)?;
        self.c.oublier(s, dci)
    }
    /// Annule un transfert ou répare un endpoint arrêté.
    pub fn relancer(&mut self, a: Appareil, dci: u8, rearmer: bool) -> Result<(), Erreur> {
        let s = self.confie(a, dci)?;
        self.c.relancer(s, dci, rearmer)
    }
}

/// Un paquet entier est demandé : un appareil bavard ne provoque pas d'erreur.
fn longueur_rapport(e: &usb::Endpoint) -> usize {
    (e.mps as usize).clamp(8, 64)
}
fn longueur_statut(ports: u8, e: &usb::Endpoint) -> usize {
    (ports as usize / 8 + 1).max(e.mps as usize).min(64)
}
