// SPDX-License-Identifier: MIT
//! Propositions pour un courtier préalablement propriétaire. Les accès PCI/BAR lui restent réservés.
use super::{
    domaine::Carte,
    geometrie::{ENTREES, TAMPON},
    selection::Profil,
    silicium::Erreur,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ecriture {
    pub offset: u16,
    pub bits: u8,
    pub valeur: u32,
}
impl Ecriture {
    fn u32(offset: u16, valeur: u32) -> Self {
        Self {
            offset,
            bits: 32,
            valeur,
        }
    }
    fn u16(offset: u16, valeur: u16) -> Self {
        Self {
            offset,
            bits: 16,
            valeur: u32::from(valeur),
        }
    }
}

/// Précondition de la séquence : BME fermé, files arrêtées, pointeurs hérités
/// drainés, compteurs à zéro, pages exclusives remises à zéro. Aucun accès NVM.
pub fn bases(p: Profil, m: &Carte, etape: usize) -> Result<Option<Ecriture>, Erreur> {
    m.verifier(p)?;
    let lo = |a: u64| a as u32;
    let hi = |a: u64| (a >> 32) as u32;
    let n = ENTREES as u32;
    let reg = match p {
        Profil::AlxB0 => {
            let r = m.retours.ok_or(Erreur::Dma)?;
            match etape {
                0 => (0x1544, hi(m.tx.base)),
                1 => (0x1580, lo(m.tx.base)),
                2 => (0x1584, n),
                3 => (0x1540, hi(m.rx.base)),
                4 => (0x1550, lo(m.rx.base)),
                5 => (0x1560, n),
                6 => (0x1564, TAMPON as u32),
                7 => (0x1568, lo(r.base)),
                8 => (0x1578, n),
                9 => (0x1534, 1),
                _ => return Ok(None),
            }
        }
        Profil::I219Tgp | Profil::I82574L => match etape {
            0 => (0x3800, lo(m.tx.base)),
            1 => (0x3804, hi(m.tx.base)),
            2 => (0x3808, 16 * n),
            3 => (0x3810, 0),
            4 => (0x3818, 0),
            5 => (0x2800, lo(m.rx.base)),
            6 => (0x2804, hi(m.rx.base)),
            7 => (0x2808, 16 * n),
            8 => (0x2810, 0),
            9 => (0x2818, 0),
            _ => return Ok(None),
        },
    };
    Ok(Some(Ecriture::u32(reg.0, reg.1)))
}

/// Doorbell à publier par le courtier après écriture du tampon et barrière DMA.
/// ALX attend l'index libre suivant, Intel RDT le dernier descripteur offert.
pub fn producteur(p: Profil, tx: bool, index: u8) -> Ecriture {
    let next = u16::from(index.wrapping_add(1));
    match (p, tx) {
        (Profil::AlxB0, true) => Ecriture::u16(0x15f2, next),
        (Profil::AlxB0, false) => Ecriture::u16(0x15e0, next),
        (Profil::I219Tgp | Profil::I82574L, true) => Ecriture::u32(0x3818, u32::from(next)),
        (Profil::I219Tgp | Profil::I82574L, false) => Ecriture::u32(0x2818, u32::from(index)),
    }
}

pub fn registres_station(p: Profil) -> [u16; 2] {
    match p {
        Profil::AlxB0 => [0x1488, 0x148c],
        Profil::I219Tgp | Profil::I82574L => [0x5400, 0x5404],
    }
}
pub fn registre_irq(p: Profil) -> u16 {
    match p {
        Profil::AlxB0 => 0x1600,
        Profil::I219Tgp | Profil::I82574L => 0x00c0,
    }
}

/// PHY Clause 22. Conserver l'annonce établie par le propriétaire. Refuser les
/// modes forcés de test, reset, veille et isolation avant de proposer ANENABLE+RESTART.
pub fn relancer_negociation(bmcr: u16, annonce: u16, gigabit: u16) -> Result<u16, Erreur> {
    if bmcr & 0xecbf != 0
        || bmcr & 0x1000 == 0
        || annonce == 0xffff
        || gigabit == 0xffff
        || annonce & 0x1f != 1
        || (annonce & 0x1e0 == 0 && gigabit & 0x200 == 0)
    {
        return Err(Erreur::Etat);
    }
    Ok(bmcr | 0x1200)
}

/// Seuls les champs de la séquence convenue sont modifiables. Le courtier
/// compare chaque proposition à sa propre politique avant l'application.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ChampsMac {
    pub offset: u16,
    pub masque: u32,
    pub bits: u32,
}

/// Profil à une file, trames Ethernet unicast, MTU 1500, sans accélération.
/// Les réglages de silicium et d'alimentation doivent avoir été validés en amont.
pub fn moteurs(
    p: Profil,
    lien: super::silicium::Lien,
    etape: usize,
) -> Result<Option<ChampsMac>, Erreur> {
    let super::silicium::Lien::Actif { mbits, duplex } = lien else {
        return Err(Erreur::Etat);
    };
    if !matches!(mbits, 10 | 100 | 1000) || (mbits == 1000 && !duplex) {
        return Err(Erreur::Etat);
    }
    let (offset, masque, bits) = match p {
        Profil::AlxB0 => match etape {
            // Désactiver RSS et segmentation TSO. Conserver les seuils validés du courtier.
            0 => (0x15a0, 0xac00_0000, 1 << 31),
            1 => (0x1590, 0xa0, 1 << 5),
            // Préambule 7, CRC/padding, vitesse et duplex résolus, RX et TX.
            // Retirer modes promiscuité, multicast global, broadcast et extraction VLAN.
            2 => (
                0x1480,
                0x0630_fcef,
                (if mbits == 1000 { 2 } else { 1 }) << 20
                    | (7 << 10)
                    | 0xc3
                    | (u32::from(duplex) << 5),
            ),
            3 => (0x1604, u32::MAX, 0x19000),
            _ => return Ok(None),
        },
        Profil::I219Tgp | Profil::I82574L => match etape {
            0 => (0x5008, 0x8000, 0x8000), // Descripteur RX étendu (hors packet split).
            1 => (0x0100, u32::MAX, 0x0400_0002), // 2 Kio, retrait FCS, RX unicast.
            2 => (0x0400, u32::MAX, 0x0004_00fa), // TX, padding et seuils cuivre du profil.
            3 => (0x00d0, 0x85, 0x85),     // IMS set-only après masquage et lecture ICR.
            _ => return Ok(None),
        },
    };
    Ok(Some(ChampsMac {
        offset,
        masque,
        bits,
    }))
}

pub fn arret(p: Profil, etape: usize) -> Option<ChampsMac> {
    let (offset, masque, bits) = match p {
        Profil::AlxB0 => match etape {
            0 => (0x1604, u32::MAX, 0),
            1 => (0x15a0, 1 << 31, 0),
            2 => (0x1590, 1 << 5, 0),
            3 => (0x1480, 3, 0),
            _ => return None,
        },
        Profil::I219Tgp | Profil::I82574L => match etape {
            0 => (0x00d8, u32::MAX, u32::MAX),
            1 => (0x0100, 2, 0),
            2 => (0x0400, 2, 0),
            _ => return None,
        },
    };
    Some(ChampsMac {
        offset,
        masque,
        bits,
    })
}
