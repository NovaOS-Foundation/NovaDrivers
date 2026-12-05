// SPDX-License-Identifier: MIT
//! Courtier uniquement. Le pilote ne fournit ni adresse de registre, ni
//! valeur à écrire, ni preuve de révocation. Aucun accès physique implicite.
use super::{Bail, Bilan, Preuve, Source, Suivi, Variante, controle, debut};

/// Compteurs absolus du gestionnaire, après gel des propositions.
/// Tous les prêts hors RX doivent être soldés. Les RX sont une file FIFO
/// sans trou dont les séries sont (consomme, produit].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Solde {
    pub consomme: u64,
    pub produit: u64,
    pub autres: u64,
}

pub trait Garde: Source {
    /// Identité et classe/révision relues sur la fonction attribuée, hors IPC.
    fn pci(&self, b: Bail) -> Option<(u32, u32)>;
    /// Garde du gestionnaire (plateforme, fonction, PHY, chemin INTx neutralisé,
    /// domaine et génération exclusifs). Reste tenue jusqu'au retour.
    fn exclusive(&self, b: Bail) -> bool;
    /// Sous la même exclusion, revérifier bail, séquence, ancienne valeur
    /// et masques juste avant écriture. ALX = COMMAND 16 bits, TGP =
    /// EXTCNF_CTRL 32 bits. Avancer la séquence même sur retour à l'identique.
    fn commuter(&mut self, b: Bail, sequence: u64, ancien: u32, nouveau: u32) -> bool;
    /// Hors IPC du pilote. None tant que ses droits ne sont pas retirés,
    /// qu'une transaction subsiste ou que le registre des prêts est incomplet.
    fn apres_revocation(&self, b: Bail) -> Option<Solde>;
    /// Fermer les entrées et retenir les pages. Aucun reset compensatoire.
    fn isoler(&mut self, b: Bail);
}

#[must_use]
pub struct Prise {
    bail: Bail,
    valeurs: [u32; 2],
    admission: u64,
    pci: (u32, u32),
}

fn lire(s: &impl Garde, b: Bail, retrait: bool) -> Option<(u64, u32, (u32, u32))> {
    let seq = debut(s, b)?;
    if !s.exclusive(b) {
        return None;
    }
    use crate::selection::{Profil, Selection, choisir};
    let (id, cr) = s.pci(b)?;
    let profil = match b.profil {
        Variante::Alx => Profil::AlxB0,
        Variante::Tgp => Profil::I219Tgp,
    };
    if choisir(cr >> 8, id as u16, (id >> 16) as u16, cr as u8) != Selection::Modele(profil) {
        return None;
    }
    controle(s, b, retrait)?;
    if !retrait && !s.constate(b, Preuve::MsiRemappe) {
        return None;
    }
    let c = s.commande()?;
    if c & 7 != 2 {
        return None;
    }
    let mac = super::mac_au_repos(s, b)?;
    let v = match b.profil {
        Variante::Alx => u32::from(c),
        Variante::Tgp => mac[8],
    };
    (v != u32::MAX
        && super::mac_au_repos(s, b)? == mac
        && s.commande()? == c
        && s.pci(b)? == (id, cr)
        && debut(s, b)? == seq)
        .then_some((seq, v, (id, cr)))
}

fn changer(
    s: &mut impl Garde,
    b: Bail,
    retrait: bool,
    seq: u64,
    a: u32,
    z: u32,
    pci: (u32, u32),
) -> Option<u64> {
    if lire(s, b, retrait)? != (seq, a, pci) || !s.commuter(b, seq, a, z) {
        return None;
    }
    let apres = lire(s, b, retrait)?;
    (apres.0 > seq && apres.1 == z && apres.2 == pci && lire(s, b, retrait)? == apres)
        .then_some(apres.0)
}

impl Prise {
    pub fn prendre(s: &mut impl Garde, b: Bail) -> Option<(Self, Suivi, [u8; 37])> {
        let essai = (|| {
            let (seq, a, pci) = lire(s, b, false)?;
            let z = match b.profil {
                Variante::Alx if a & 0x400 != 0 => a & !0x400,
                Variante::Tgp if a & 32 == 0 => a | 32,
                _ => return None,
            };
            let nouvelle = changer(s, b, false, seq, a, z, pci)?;
            let (suivi, route) = Suivi::ouvrir(s, b)?;
            if s.pci(b)? != pci || suivi.sequence != nouvelle || s.transition(b)? != [a, z] {
                return None;
            }
            Some((
                Self {
                    bail: b,
                    valeurs: [a, z],
                    admission: nouvelle,
                    pci,
                },
                suivi,
                route,
            ))
        })();
        if essai.is_none() {
            s.isoler(b)
        }
        essai
    }

    /// À appeler sous exclusion juste avant la première base d'anneau.
    /// Les deux réponses IPC ne maintiennent pas la propriété du port.
    pub fn engager(&self, s: &mut impl Garde, suivi: Suivi) -> Option<Suivi> {
        let b = self.bail;
        let attendu = (self.admission, self.valeurs[1], self.pci);
        let essai = (|| {
            if suivi.bail != b
                || suivi.admission_initiale != self.admission
                || lire(s, b, false)? != attendu
            {
                return None;
            }
            let actif = suivi.engager(s)?;
            (lire(s, b, false)? == attendu).then_some(actif)
        })();
        if essai.is_none() {
            s.isoler(b)
        }
        essai
    }

    /// Consomme la garde après les deux observations d'arrêt. Un accusé
    /// favorable ne rend aucune page. La libération appartient au gestionnaire.
    pub fn rendre(self, s: &mut impl Garde, suivi: Suivi, rx: [u64; 2]) -> Bilan {
        let b = self.bail;
        let essai = (|| {
            let [a, z] = self.valeurs;
            let [consomme, produit] = rx;
            let solde = Solde {
                consomme,
                produit,
                autres: 0,
            };
            let seq = suivi.sequence;
            if !s.exclusive(b)
                || s.pci(b)? != self.pci
                || suivi.bail != b
                || suivi.admission_initiale != self.admission
                || produit.checked_sub(consomme)? > u64::from(u8::MAX)
                || s.apres_revocation(b)? != solde
                || s.transition(b)? != [a, z]
                || suivi.phase != super::Phase::Termine
                || suivi.verifier_fin(s).is_none()
                || s.apres_revocation(b)? != solde
            {
                return None;
            }
            let fin = changer(s, b, true, seq, z, a, self.pci)?;
            (s.apres_revocation(b)? == solde && debut(s, b)? == fin).then_some(())
        })();
        if essai.is_none() {
            s.isoler(b);
            Bilan::Quarantaine
        } else {
            Bilan::RetraitCorrobore
        }
    }
}
