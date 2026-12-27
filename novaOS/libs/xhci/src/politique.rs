// SPDX-License-Identifier: MIT
//! Politique d'admission des appareils USB, décidée par Théo le 25 décembre
//! 2026. Tout est refusé par défaut. Un identifiant USB se falsifie : rien
//! n'est mémorisé d'un branchement à l'autre et VID/PID ne donnent aucun droit.
use crate::controleur::Peripherique;
pub use crate::epreuve::{Epreuve, Etape, CHIFFRES, ESSAIS};
use crate::usb::{self, Interface, Support};

/// Fonction reconnue d'un appareil. Seule l'interface retenue sera ouverte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fonction {
    Hub,
    Clavier(Interface),
    Autre(Interface),
    Support(Support),
    /// Clé de sécurité : son interface FIDO. Sa carte à puce est ouverte aussi, si elle en
    /// a une (`Interfaces::carte`). Son clavier ne l'est jamais.
    Cle(Interface),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Admettre(Fonction),
    /// Clavier à accepter depuis un clavier déjà autorisé.
    Demander(Interface),
    /// Clé ou disque, à accepter de même. Jamais ouvert de lui-même.
    DemanderSupport(Support),
    /// Aucun clavier autorisé : recopier un code affiché à l'écran.
    Eprouver(Interface),
    Refuser(&'static str),
}

/// Ce que la pile sait au moment de juger.
#[derive(Clone, Copy, Debug, Default)]
pub struct Situation {
    pub verrouillee: bool,
    pub clavier_autorise: bool,
    pub epreuve_en_cours: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Politique {
    /// Un clavier interne (i8042) est autorisé par construction.
    pub clavier_interne: bool,
    /// Autres triplets classe, sous-classe, protocole admis. Vide en v0.26.0.
    pub admis: &'static [(u8, u8, u8)],
    /// Clés et disques proposés à l'utilisateur ; refusés sinon.
    pub supports: bool,
    /// Clés de sécurité FIDO ouvertes d'elles-mêmes : elles ne tapent rien, et répondent
    /// seulement à ce qu'on leur demande.
    pub cles: bool,
}

impl Politique {
    pub const fn ordinaire(clavier_interne: bool) -> Self {
        Self { clavier_interne, admis: &[], supports: false, cles: false }
    }

    /// Interface à confirmer par son descripteur de rapport. Un hub n'en a pas.
    pub fn candidate_cle(&self, p: &Peripherique) -> Option<Interface> {
        let l = p.interfaces.liste();
        if !self.cles || p.device.classe == usb::CLASSE_HUB || l.iter().any(|i| matches!(i.classe, usb::CLASSE_HUB | usb::CLASSE_STOCKAGE)) {
            return None;
        }
        l.iter().find(|i| i.candidate_cle()).copied()
    }

    pub fn juger(&self, p: &Peripherique, s: Situation) -> Verdict {
        if s.verrouillee {
            return Verdict::Refuser("session verrouillée");
        }
        let l = p.interfaces.liste();
        let hub = |i: &Interface| i.classe == usb::CLASSE_HUB;
        if p.device.classe == usb::CLASSE_HUB || l.iter().any(hub) {
            // Un vrai hub n'a qu'une interface. Un hub qui est aussi autre
            // chose est refusé en entier.
            return if p.device.classe == usb::CLASSE_HUB && l.len() == 1 && hub(&l[0]) {
                Verdict::Admettre(Fonction::Hub)
            } else {
                Verdict::Refuser("hub composite")
            };
        }
        // Un appareil qui contient un clavier est jugé comme un clavier, même
        // si une autre de ses interfaces est admise.
        let mut claviers = l.iter().filter(|i| i.triplet() == usb::CLAVIER_BOOT);
        if let Some(c) = claviers.next() {
            if claviers.next().is_some() {
                return Verdict::Refuser("plusieurs claviers dans un appareil");
            }
            return if self.clavier_interne || s.clavier_autorise || s.epreuve_en_cours {
                Verdict::Demander(*c)
            } else {
                Verdict::Eprouver(*c)
            };
        }
        match l.iter().find(|i| self.admis.contains(&i.triplet())) {
            Some(i) => Verdict::Admettre(Fonction::Autre(*i)),
            None if self.supports && l.iter().any(|i| i.classe == usb::CLASSE_STOCKAGE) => {
                // Une clé qui est aussi autre chose est refusée en entier. UAS
                // d'abord, comme la norme le demande quand il est offert.
                match p.uas.or(l[0].bot()) {
                    Some(s) if l.len() == 1 => Verdict::DemanderSupport(s),
                    _ => Verdict::Refuser("support composite ou incohérent"),
                }
            }
            None => Verdict::Refuser("appareil non pris en charge"),
        }
    }
}
