// SPDX-License-Identifier: MIT
//! Collecteur du courtier privé, sans accès matériel implicite. La source
//! doit rester sous la garde exclusive du gestionnaire pendant le relevé.
//! Une réponse absente impose la quarantaine au gestionnaire.
#[allow(dead_code)]
#[path = "lecture_bornee.rs"]
mod lecture_bornee;
#[path = "prise.rs"]
pub mod prise;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Variante {
    Alx,
    Tgp,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Bail {
    pub boot: [u64; 2],
    // Port, titulaire, canal, incarnation, époque.
    pub ids: [u64; 5],
    pub profil: Variante,
    pub phy: u32,
    pub taille: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Preuve {
    Mac,
    Phy,
    Domaine,
    IrqMasquee,
    Drainage,
    Purge,
    Invalidations,
    Pages,
    MsiRemappe,
}

/// Réservé au producteur de confiance. Une opération non vérifiée doit
/// renvoyer None. Ne pas déduire les complétions de la seule inactivité MAC.
pub trait Source {
    /// Séquence du gestionnaire liée au bail. Impaire pendant toute
    /// mutation, paire et non nulle au repos. Avancer aussi en cas de
    /// retrait suivi d'un retour à l'identique. Ne jamais recycler une
    /// séquence dans une incarnation. Refuser à épuisement ou sans suivi.
    /// Couvre le titre BAR, le PHY, les pages, la route IRQ et le domaine.
    fn sequence(&self, _b: Bail) -> Option<u64> {
        None
    }
    fn courant(&self) -> Option<Bail>;
    fn constate(&self, b: Bail, p: Preuve) -> bool;
    fn commande(&self) -> Option<u16>;
    fn registre(&self, offset: u32) -> Option<u32>;
    fn identite_phy(&self) -> Option<u32>;
    fn anneaux_pch(&self) -> Option<u16>;
    /// Valeurs initiale et effectivement soumise par le gestionnaire.
    fn transition(&self, b: Bail) -> Option<[u32; 2]>;
}

fn debut(s: &impl Source, b: Bail) -> Option<u64> {
    if s.courant() != Some(b) {
        return None;
    }
    s.sequence(b).filter(|x| *x != 0 && x & 1 == 0)
}

fn controle(s: &impl Source, b: Bail, retrait: bool) -> Option<u16> {
    use Preuve::*;
    if s.courant() != Some(b)
        || b.boot == [0; 2]
        || b.ids.contains(&0)
        || matches!(b.phy >> 4, 0 | 0x0fffffff)
        || b.taille
            < (if b.profil == Variante::Alx {
                0x1608
            } else {
                0x5f08
            })
    {
        return None;
    }
    let mut masque = 0;
    for (p, bit) in [
        (Mac, 1),
        (Phy, 2),
        (Domaine, 4),
        (IrqMasquee, 8),
        (Drainage, 16),
        (Purge, 32),
        if retrait {
            (Invalidations, 64)
        } else {
            (Pages, 128)
        },
    ] {
        if !s.constate(b, p) {
            return None;
        }
        masque |= bit;
    }
    Some(masque)
}

fn mot(s: &impl Source, o: u32) -> Option<u32> {
    s.registre(o).filter(|v| *v != u32::MAX)
}
// Lecture non destructive commune avant la transition, pendant la garde
// et après restitution. Ne pas solliciter le PHY sans propriété du sémaphore.
fn mac_au_repos(s: &impl Source, b: Bail) -> Option<[u32; 10]> {
    let mut v = [0; 10];
    match b.profil {
        Variante::Alx => {
            v[2] = mot(s, 0x1604)?;
            v[3] = mot(s, 0x15a0)?;
            v[4] = mot(s, 0x1590)?;
            v[5] = mot(s, 0x1480)?;
            v[6] = mot(s, 0x1410)?;
            if v[2] != 0 || v[3] >> 31 != 0 || v[4] & 32 != 0 || v[5] & 3 != 0 || v[6] & 15 != 0 {
                return None;
            }
        }
        Variante::Tgp => {
            v[2] = mot(s, 0xd0)?; // IMS, sans acquitter ICR
            v[3] = mot(s, 0x100)?;
            v[4] = mot(s, 0x400)?;
            v[6] = mot(s, 8)?;
            v[7] = s.anneaux_pch()?.into();
            let gestion=(mot(s,0x5b54)?,mot(s,0x5820)?);
            if lecture_bornee::gestion_suspecte(gestion.0,gestion.1) ||
                gestion!=(mot(s,0x5b54)?,mot(s,0x5820)?) {return None}
            v[8] = mot(s, 0xf00)?;
            v[9] = mot(s, 0x5f04)?;
            if v[2] != 0
                || (v[3] | v[4]) & 2 != 0
                || v[6] & 0x80000 != 0
                || v[7] & 0x100 != 0
                || v[9] & 0x1000 == 0
            {
                return None;
            }
        }
    }
    Some(v)
}
fn etat(s: &impl Source, b: Bail, retrait: bool) -> Option<[u32; 10]> {
    let preuves = controle(s, b, retrait)?;
    let c = s.commande()?;
    if c & 7 != 2 || s.identite_phy()? != b.phy {
        return None;
    }
    let mut v = mac_au_repos(s, b)?;
    if match b.profil {
        Variante::Alx => c & 0x400 != 0,
        Variante::Tgp => v[8] & 32 == 0,
    } {
        return None;
    }
    v[0] = u32::from(c) | (u32::from(preuves) << 16);
    v[1] = b.phy;
    // Les dernières observations appartiennent encore à la même
    // incarnation. Le producteur doit détenir la garde sur tout l'intervalle.
    if controle(s, b, retrait)? != preuves
        || s.commande()? != c
        || s.identite_phy()? != b.phy
        || s.courant() != Some(b)
    {
        return None;
    }
    Some(v)
}

/// Produire les deux passages sous la même garde avant de livrer le premier.
pub fn repos(s: &impl Source, b: Bail, retrait: bool) -> Option<[[u8; 100]; 2]> {
    let garde = debut(s, b)?;
    let v = etat(s, b, retrait)?;
    if etat(s, b, retrait)? != v {
        return None;
    }
    let mut paire = [[0; 100]; 2];
    for (i, r) in paire.iter_mut().enumerate() {
        r[..4].copy_from_slice(&[
            1,
            retrait as u8,
            i as u8,
            if b.profil == Variante::Alx { 1 } else { 2 },
        ]);
        for (dst, id) in r[4..60]
            .chunks_exact_mut(8)
            .zip(b.boot.into_iter().chain(b.ids))
        {
            dst.copy_from_slice(&id.to_le_bytes());
        }
        for (dst, x) in r[60..].chunks_exact_mut(4).zip(v) {
            dst.copy_from_slice(&x.to_le_bytes());
        }
    }
    (debut(s, b)? == garde).then_some(paire)
}

/// Route 2 uniquement (MSI remappé du modèle). La transition appartient
/// à la même incarnation. Ce collecteur ne la provoque jamais.
pub fn entree_msi(s: &impl Source, b: Bail) -> Option<[u8; 37]> {
    let garde = debut(s, b)?;
    let v = etat(s, b, false)?;
    if !s.constate(b, Preuve::MsiRemappe) {
        return None;
    }
    let [a, z] = s.transition(b)?;
    if etat(s, b, false)? != v
        || s.transition(b)? != [a, z]
        || !s.constate(b, Preuve::MsiRemappe)
        || s.courant() != Some(b)
    {
        return None;
    }
    match b.profil {
        Variante::Alx if a <= 65535 && a & 0x400 != 0 && z == a & !0x400 && z == v[0] & 65535 => {}
        Variante::Tgp if a & 32 == 0 && z == a | 32 && z == v[8] => {}
        _ => return None,
    }
    let mut r = [0; 37];
    r[0] = 2;
    r[1..5].copy_from_slice(&b.taille.to_le_bytes());
    r[5..7].copy_from_slice(&(v[0] as u16).to_le_bytes());
    r[7] = 2;
    r[8] = 1;
    for (dst, x) in r[9..]
        .chunks_exact_mut(4)
        .zip([b.phy, b.phy, b.phy, v[8], v[9], a, z])
    {
        dst.copy_from_slice(&x.to_le_bytes());
    }
    (debut(s, b)? == garde).then_some(r)
}

/// Réunir les deux preuves sous la même garde. Aucune émission partielle
/// si les lectures du repos et de la route donnent des valeurs incompatibles.
/// La garde exclusive et le suivi des mutations restent indispensables.
pub fn remise(s: &impl Source, b: Bail) -> Option<([[u8; 100]; 2], [u8; 37])> {
    let garde = debut(s, b)?;
    let avant = repos(s, b, false)?;
    let route = entree_msi(s, b)?;
    let apres = repos(s, b, false)?;
    let mot = |o: usize| u32::from_le_bytes(avant[0][o..o + 4].try_into().unwrap());
    let msi = |o: usize| u32::from_le_bytes(route[o..o + 4].try_into().unwrap());
    if avant != apres
        || avant[0][60..62] != route[5..7]
        || mot(64) != msi(9)
        || mot(92) != msi(21)
        || mot(96) != msi(25)
        || s.transition(b)? != [msi(29), msi(33)]
        || !s.constate(b, Preuve::MsiRemappe)
        || controle(s, b, false).is_none()
        || s.courant() != Some(b)
    {
        return None;
    }
    (debut(s, b)? == garde).then_some((avant, route))
}

/// État privé du courtier, non copiable. Garder la garde du gestionnaire
/// jusqu'à l'envoi de chaque réponse. Toute perte de l'état ou erreur
/// impose la quarantaine. Aucune de ces observations ne libère une page.
#[must_use]
pub struct Suivi {
    admission_initiale: u64,
    bail: Bail,
    sequence: u64,
    route: [u8; 37],
    paire: [[u8; 100]; 2],
    phase: Phase,
}

#[derive(PartialEq, Eq)]
enum Phase {
    Admission(u8),
    EnCours,
    Retrait,
    Termine,
}

#[derive(PartialEq, Eq, Debug)]
pub enum Bilan {
    Quarantaine,
    // Le gestionnaire doit encore statuer sur la restitution effective.
    RetraitCorrobore,
}

impl Suivi {
    pub fn ouvrir(s: &impl Source, b: Bail) -> Option<(Self, [u8; 37])> {
        let sequence = debut(s, b)?;
        let (paire, route) = remise(s, b)?;
        if debut(s, b)? != sequence {
            return None;
        }
        Some((
            Self {
                bail: b,
                admission_initiale: sequence,
                sequence,
                route,
                paire,
                phase: Phase::Admission(0),
            },
            route,
        ))
    }

    fn admission(&self, s: &impl Source) -> Option<()> {
        let b = self.bail;
        (debut(s, b)? == self.sequence
            && remise(s, b)? == (self.paire, self.route)
            && debut(s, b)? == self.sequence)
            .then_some(())
    }

    /// Consommer une fois chaque moitié du protocole privé. Ne jamais
    /// ressortir la moitié mémorisée après une perte de garde ou un ABA.
    pub fn passage(
        mut self,
        s: &impl Source,
        retrait: bool,
        tour: u8,
    ) -> Option<(Self, [u8; 100])> {
        let b = self.bail;
        match (&self.phase, retrait, tour) {
            (Phase::Admission(i), false, 0 | 1) if *i == tour => {
                self.admission(s)?;
                self.phase = Phase::Admission(tour + 1);
            }
            (Phase::EnCours, true, 0) => {
                let nouvelle = debut(s, b)?;
                if nouvelle <= self.sequence {
                    return None;
                }
                self.paire = repos(s, b, true)?;
                if debut(s, b)? != nouvelle {
                    return None;
                }
                self.sequence = nouvelle;
                self.phase = Phase::Retrait;
            }
            (Phase::Retrait, true, 1) => {
                self.verifier_fin(s)?;
                self.phase = Phase::Termine;
            }
            _ => return None,
        }
        let message = self.paire[tour as usize];
        Some((self, message))
    }

    /// Dernier contrôle avant le premier changement sous garde exclusive.
    pub fn engager(mut self, s: &impl Source) -> Option<Self> {
        if self.phase != Phase::Admission(2) {
            return None;
        }
        self.admission(s)?;
        self.phase = Phase::EnCours;
        Some(self)
    }

    fn verifier_fin(&self, s: &impl Source) -> Option<()> {
        let b = self.bail;
        (debut(s, b)? == self.sequence
            && repos(s, b, true)? == self.paire
            && debut(s, b)? == self.sequence)
            .then_some(())
    }

    /// Le signal du client peut opposer un veto. Seul le gestionnaire
    /// fournit le solde des prêts et la preuve de révocation effective.
    pub fn terminer(
        self,
        s: &impl Source,
        prets: Option<u64>,
        revoque: bool,
        doute: bool,
    ) -> Bilan {
        if self.phase == Phase::Termine
            && !doute
            && prets == Some(0)
            && revoque
            && self.verifier_fin(s).is_some()
        {
            Bilan::RetraitCorrobore
        } else {
            Bilan::Quarantaine
        }
    }
}
