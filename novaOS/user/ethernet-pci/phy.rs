// SPDX-License-Identifier: MIT
//! Propositions Clause 22 pour la page standard. Seul le courtier propriétaire
//! peut les exécuter. Son propre filtre vérifie l'offset, l'opération et la valeur.
use super::{registres, selection::Profil, silicium::Erreur};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LectureAnnonce {
    pub bar: u16,
    pub commandes: [u32; 3],
}

fn adresse(p: Profil) -> u32 {
    match p {
        Profil::I219Tgp => 2, // Page standard du PHY HV.
        Profil::I82574L => 1,
        Profil::AlxB0 => 0, // Le MAC ALX possède son PHY Clause 22 intégré.
    }
}
fn commande(p: Profil, indice: u8, ecriture: Option<u16>) -> u32 {
    let controle = match p {
        // Horloge lente conservée durant le réveil. Utiliser un préambule complet.
        Profil::AlxB0 => 0x0780_0000 | if ecriture.is_none() { 1 << 21 } else { 0 },
        _ => adresse(p) << 21 | if ecriture.is_some() { 1 << 26 } else { 2 << 26 },
    };
    controle | u32::from(indice) << 16 | u32::from(ecriture.unwrap_or(0))
}

pub fn lire_annonce(p: Profil) -> LectureAnnonce {
    LectureAnnonce {
        bar: if p == Profil::AlxB0 { 0x1414 } else { 0x20 },
        commandes: [0, 4, 9].map(|i| commande(p, i, None)),
    }
}

/// Relecture du registre de commande sur la page Clause 22 déjà attribuée.
/// Une réponse encore occupée ne contient pas de donnée utilisable.
pub fn donnee_lue(p: Profil, registre: u8, retour: u32) -> Result<Option<u16>, Erreur> {
    if registre > 31 || retour == u32::MAX {
        return Err(Erreur::Identite);
    }
    let demande = commande(p, registre, None);
    let conforme = match p {
        Profil::AlxB0 => {
            if retour & ((1 << 27) | (1 << 23)) != 0 {
                return Ok(None);
            }
            // Attendre BUSY et START effacés avant d’interpréter les données.
            let champs = (1 << 30) | (7 << 24) | (1 << 22) | (1 << 21) | (31 << 16);
            retour & champs == demande & champs
        }
        Profil::I219Tgp | Profil::I82574L => {
            if retour & (1 << 28) == 0 {
                return Ok(None);
            }
            retour & (1 << 30) == 0 && retour & 0x0fff_0000 == demande
        }
    };
    if conforme {
        Ok(Some(retour as u16))
    } else {
        Err(Erreur::Etat)
    }
}

/// Seule écriture permise : redémarrer l'auto-négociation en préservant
/// l'annonce et les champs BMCR validés, sans reset ni changement de page.
pub fn relancer(p: Profil, bmcr: u16, annonce: u16, gigabit: u16) -> Result<u32, Erreur> {
    let valeur = registres::relancer_negociation(bmcr, annonce, gigabit)?;
    Ok(commande(p, 0, Some(valeur)))
}

/// Dialogue privé. Le courtier garde le port, la page standard et la
/// sérialisation des transactions. Aucune primitive d'écriture du pilote.
pub trait Canal {
    fn lire(&mut self, registre: u8, commande: u32) -> Option<u32>;
    fn statut_mac(&mut self) -> Option<u32>;
}

fn mot(p: Profil, c: &mut impl Canal, r: u8) -> Option<u16> {
    let cmd = commande(p, r, None);
    let v = c.lire(r, cmd)?;
    let d = donnee_lue(p, r, v).ok()??;
    (d != u16::MAX).then_some(d)
}
fn identite(p: Profil, c: &mut impl Canal) -> Option<u32> {
    let id = u32::from(mot(p, c, 2)?) << 16 | u32::from(mot(p, c, 3)?);
    (!matches!(id >> 4, 0 | 0x0fff_ffff)).then_some(id)
}
pub(crate) fn liaison(p: Profil, c: &mut impl Canal, id: u32) -> Option<([u16; 2], u32)> {
    if identite(p, c)? != id {
        return None;
    }
    // BMSR peut mémoriser une coupure. Seule la deuxième lecture décrit
    // le lien courant. Ne pas réutiliser une ancienne résolution de vitesse.
    let b = [mot(p, c, 1)?, mot(p, c, 1)?];
    if super::silicium::faute_distante(b) {
        return None;
    }
    let resolu = if b[1] & 0x24 != 0x24 {
        0
    } else {
        match p {
            Profil::AlxB0 => u32::from(mot(p, c, 17)?),
            Profil::I219Tgp => c.statut_mac()?,
            _ => return None,
        }
    };
    if identite(p, c)? != id {
        return None;
    }
    // Comme dans negocie, conserver la première indication de perte depuis
    // la résolution. Un échantillon de fin absent ou incertain interdit TX.
    if b[1] & 0x24 == 0x24 && mot(p, c, 1)? & 0x34 != 0x24 {
        return None;
    }
    Some((b, resolu))
}
pub(crate) fn cause_lien_alx(c: &mut impl Canal, id: u32) -> Option<()> {
    let p = Profil::AlxB0;
    if identite(p, c)? != id {
        return None;
    }
    let v = mot(p, c, 19)?;
    // Profil limité aux transitions de liaison. Une cause non expliquée
    // ou déjà consommée ne constitue pas un acquittement.
    (v != 0 && v & !0x0c00 == 0 && identite(p, c)? == id).then_some(())
}

/// Profil cuivre initial. L'identité et la page standard restent sous la
/// garde du courtier. Aucune relance ni écriture de registre. Rejeter une
/// résolution MAC/PHY sans mode commun correspondant ou interrompue en cours
/// de lecture. L'échantillon ne garantit pas la persistance du lien.
pub(crate) fn negocie(p: Profil, c: &mut impl Canal, id: u32) -> Option<super::silicium::Lien> {
    struct CanalVerifie<'a, C>(Profil, &'a mut C);
    impl<C: Canal> Mots for CanalVerifie<'_, C> {
        fn lire(&mut self, r: u8) -> Option<u16> {
            mot(self.0, self.1, r)
        }
        fn statut_mac(&mut self) -> Option<u32> {
            self.1.statut_mac()
        }
    }
    interpreter(p, &mut CanalVerifie(p, c), id)
}

// Les sources réelles conservent leurs vérifications de commande et de fin.
// Le profil RAM fournit des mots observés dans l'ordre, sans commande MDIO.
trait Mots {
    fn lire(&mut self, r: u8) -> Option<u16>;
    fn statut_mac(&mut self) -> Option<u32>;
    fn identite(&mut self) -> Option<u32> {
        let id = (u32::from(self.lire(2)?) << 16) | u32::from(self.lire(3)?);
        (!matches!(id >> 4, 0 | 0x0fff_ffff)).then_some(id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Instantane(pub [u32; 13]);

impl Instantane {
    /// Ordre du dialogue de famille. La place 9 contient STATUS pour TGP.
    pub fn interpreter(&self, p: Profil, id: u32) -> Option<super::silicium::Lien> {
        struct Lecteur<'a>(&'a Instantane, usize);
        impl Mots for Lecteur<'_> {
            fn lire(&mut self, r: u8) -> Option<u16> {
                const ORDRE: [u8; 13] = [2, 3, 1, 1, 0, 4, 5, 9, 10, 17, 2, 3, 1];
                (*ORDRE.get(self.1)? == r).then_some(())?;
                let mot = u16::try_from(self.0.0[self.1]).ok()?;
                self.1 += 1;
                (mot != u16::MAX).then_some(mot)
            }
            fn statut_mac(&mut self) -> Option<u32> {
                (self.1 == 9).then_some(())?;
                self.1 += 1;
                Some(self.0.0[9])
            }
        }
        let mut lecteur = Lecteur(self, 0);
        let lien = interpreter(p, &mut lecteur, id)?;
        (lecteur.1 == self.0.len()).then_some(lien)
    }
}

fn interpreter(p: Profil, c: &mut impl Mots, id: u32) -> Option<super::silicium::Lien> {
    use super::silicium::Lien;
    if c.identite()? != id {
        return None;
    }
    let b = [c.lire(1)?, c.lire(1)?];
    // Une coupure mémorisée avant la première lecture est possible.
    // Ne jamais ignorer une faute distante, même mémorisée.
    if super::silicium::faute_distante(b) || b[1] & 0x24 != 0x24 {
        return None;
    }
    let bmcr = c.lire(0)?;
    let local = c.lire(4)?;
    let pair = c.lire(5)?;
    let gb = c.lire(9)?;
    let distant = c.lire(10)?;
    // Clause 22. AN actif, ni reset, boucle, veille, isolation, relance,
    // collision forcée, test gigabit ni défaut maître/esclave.
    if bmcr & 0xde80 != 0x1000
        || gb & 0xe000 != 0
        || distant & 0x8000 != 0
        || local & 0x201f != 1
        || pair & 0x601f != 0x4001
    {
        return None;
    }
    let commun = local & pair;
    let (mbits, duplex) = if gb & 0x200 != 0 && distant & 0x800 != 0 {
        if distant & 0x3000 != 0x3000 {
            return None;
        }
        (1000, true)
    } else if gb & 0x100 != 0 && distant & 0x400 != 0 {
        return None; // 1000 half non pris en charge.
    } else if commun & 0x100 != 0 {
        (100, true)
    } else if commun & 0x200 != 0 {
        return None;
    }
    // T4
    else if commun & 0x80 != 0 {
        (100, false)
    } else if commun & 0x40 != 0 {
        (10, true)
    } else if commun & 0x20 != 0 {
        (10, false)
    } else {
        return None;
    };
    let resolu = match p {
        Profil::AlxB0 => u32::from(c.lire(17)?),
        Profil::I219Tgp => c.statut_mac()?,
        _ => return None,
    };
    let lien = super::silicium::lien(p, b, resolu).ok()?;
    // Une seule lecture finale pour conserver la coupure mémorisée pendant
    // le dialogue. Une seconde lecture pourrait l'effacer.
    if lien != (Lien::Actif { mbits, duplex }) || c.identite()? != id || c.lire(1)? & 0x34 != 0x24 {
        return None;
    }
    Some(lien)
}
