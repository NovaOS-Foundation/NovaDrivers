// SPDX-License-Identifier: MIT
//! Formats matériels. Toutes les valeurs viennent de copies privées obtenues du courtier.
use super::selection::Profil;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Erreur {
    Identite,
    Liaison,
    Etat,
    Taille,
    Plein,
    Filtre,
    Dma,
    Quarantaine,
    Delai,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lien {
    Coupe,
    Negociation,
    /// Mbit/s décimaux. Le duplex reste distinct de la vitesse.
    Actif { mbits: u64, duplex: bool },
}

impl Lien {
    // Ces conversions contrôlent la représentation. Seules les capacités et
    // les observations du profil peuvent autoriser un mode ou son activation.
    fn champs(self) -> Option<(u64, bool)> {
        let Self::Actif { mbits, duplex } = self else {
            return None;
        };
        (mbits != 0 && mbits <= u64::MAX / 1_000_000).then_some((mbits, duplex))
    }

    /// Unité du message LINK existant du service Ethernet.
    pub fn vers_bps(self) -> Option<u64> {
        self.champs()?.0.checked_mul(1_000_000)
    }

    /// Réponse privée OUVRIR. Le bit faible indique le duplex intégral.
    /// Zéro reste réservé aux adaptateurs sans échantillon de lien.
    pub fn vers_ouverture(self) -> Option<u64> {
        let (mbits, duplex) = self.champs()?;
        mbits.checked_mul(2)?.checked_add(u64::from(duplex))
    }

    /// Ancienne proposition OEM et vitesse de PortStatus.
    pub fn vers_etroit(self) -> Option<u16> {
        u16::try_from(self.champs()?.0).ok()
    }

    /// Mode privé étendu, choisi par le profil. Vitesse en Mbit/s sur huit
    /// octets (poids faible d'abord), puis duplex (0 ou 1). La limite vient
    /// de la conversion exacte en bit/s sur 64 bits pour LINK.
    pub fn encoder(self) -> Option<[u8; 9]> {
        let (mbits, duplex) = self.champs()?;
        let mut octets = [0; 9];
        octets[..8].copy_from_slice(&mbits.to_le_bytes());
        octets[8] = u8::from(duplex);
        Some(octets)
    }

    pub fn decoder(octets: [u8; 9]) -> Option<Self> {
        let duplex = match octets[8] {
            0 => false,
            1 => true,
            _ => return None,
        };
        let mbits = u64::from_le_bytes(octets[..8].try_into().ok()?);
        let mode = Self::Actif { mbits, duplex };
        mode.champs()?;
        Some(mode)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Irq {
    pub tx: bool,
    pub rx: bool,
    pub lien: bool,
    /// Valeur W1C pour ALX. ICR a déjà acquitté les causes à la lecture sur Intel.
    pub acquitter: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rx {
    Attente,
    Rejet,
    Trame(usize),
}

pub fn station(profil: Profil, premier: u32, second: u32) -> Result<[u8; 6], Erreur> {
    if premier == u32::MAX || second == u32::MAX {
        return Err(Erreur::Identite);
    }
    let mac = match profil {
        Profil::AlxB0 => {
            let [a, b, c, d] = premier.to_be_bytes();
            let [e, f] = (second as u16).to_be_bytes();
            [e, f, a, b, c, d]
        }
        Profil::I219Tgp | Profil::I82574L => {
            if second & (1 << 31) == 0 {
                return Err(Erreur::Identite);
            }
            let [a, b, c, d] = premier.to_le_bytes();
            let [e, f] = (second as u16).to_le_bytes();
            [a, b, c, d, e, f]
        }
    };
    if mac == [0; 6] || mac[0] & 1 != 0 {
        return Err(Erreur::Identite);
    }
    Ok(mac)
}

// Clause 22, BMSR bit 4. Une faute mémorisée reste significative même
// si la seconde lecture annonce un lien rétabli. FFFF est une lecture
// invalide, traitée séparément, et ne suffit pas à identifier une faute.
pub(crate) fn faute_distante(bmsr: [u16; 2]) -> bool {
    bmsr.iter().any(|&v| v != u16::MAX && v & 0x10 != 0)
}

/// BMSR lu deux fois par le détenteur du PHY (latch bas). Le second échantillon
/// est contemporain du PSSR ALX ou de STATUS Intel. Le PHY est en auto-négociation.
pub fn lien(profil: Profil, bmsr: [u16; 2], resolu: u32) -> Result<Lien, Erreur> {
    if matches!(profil, Profil::I219Tgp | Profil::AlxB0) && faute_distante(bmsr) {
        return Err(Erreur::Quarantaine);
    }
    if bmsr.contains(&0xffff) || resolu == u32::MAX {
        return Err(Erreur::Identite);
    }
    if bmsr[1] & 4 == 0 {
        return Ok(Lien::Coupe);
    }
    if bmsr[1] & 0x20 == 0 {
        return Ok(Lien::Negociation);
    }
    let (pret, code, duplex) = match profil {
        Profil::AlxB0 => (
            resolu & 0x800 != 0,
            (resolu >> 14) & 3,
            resolu & 0x2000 != 0,
        ),
        Profil::I219Tgp | Profil::I82574L => (resolu & 2 != 0, (resolu >> 6) & 3, resolu & 1 != 0),
    };
    if !pret {
        return Ok(Lien::Negociation);
    }
    let mbits = *[10, 100, 1000].get(code as usize).ok_or(Erreur::Etat)?;
    // Ces profils cuivre n’admettent le gigabit qu’en duplex intégral.
    if mbits == 1000 && !duplex {
        return Err(Erreur::Etat);
    }
    Ok(Lien::Actif { mbits, duplex })
}

pub fn interruption(profil: Profil, cause: u32) -> Result<Irq, Erreur> {
    let (tx, rx, lien, indicateur) = match profil {
        Profil::AlxB0 => (1 << 15, 1 << 16, 1 << 12, 0),
        Profil::I219Tgp => (1, 0x80, 4, 1 << 31),
        // Le 82574 signale aussi TXQE (file vide), même lorsque seul TXDW
        // est démasqué. Le crédit exige toujours DD sur le descripteur attendu.
        Profil::I82574L => (1, 0x80, 4, (1 << 31) | 2),
    };
    if cause & !(tx | rx | lien | indicateur) != 0 {
        return Err(Erreur::Quarantaine);
    }
    let observe = cause & (tx | rx | lien);
    Ok(Irq {
        tx: observe & tx != 0,
        rx: observe & rx != 0,
        lien: observe & lien != 0,
        acquitter: (profil == Profil::AlxB0 && observe != 0).then_some(observe),
    })
}

pub fn decrire_tx(profil: Profil, adresse: u64, taille: u16) -> [u8; 16] {
    let mut d = [0; 16];
    match profil {
        Profil::AlxB0 => {
            d[..2].copy_from_slice(&taille.to_le_bytes());
            d[7] = 0x80;
            d[8..].copy_from_slice(&adresse.to_le_bytes());
        }
        Profil::I219Tgp | Profil::I82574L => {
            d[..8].copy_from_slice(&adresse.to_le_bytes());
            d[8..10].copy_from_slice(&taille.to_le_bytes());
            d[11] = 0x0b; // Un segment, insertion FCS, demande de writeback.
        }
    }
    d
}

pub fn decrire_rx(adresse: u64) -> [u8; 16] {
    let mut d = [0; 16];
    d[..8].copy_from_slice(&adresse.to_le_bytes());
    d
}

pub fn retour_rx(profil: Profil, index: u8, d: &[u8; 16]) -> Result<Rx, Erreur> {
    let mot = |i| u32::from_le_bytes(d[i..i + 4].try_into().unwrap());
    let (taille, erreurs) = match profil {
        Profil::AlxB0 => {
            let etat = mot(12);
            if etat >> 31 == 0 {
                return Ok(Rx::Attente);
            }
            let attribution = mot(0) >> 16;
            if attribution != (u32::from(index) << 4 | 1) {
                return Err(Erreur::Quarantaine);
            }
            let brut = (etat & 0x3fff) as usize;
            if brut > super::geometrie::TAMPON {
                return Err(Erreur::Quarantaine);
            }
            (
                brut.saturating_sub(4),
                etat & ((0x3f << 20) | (3 << 29) | (1 << 16)) != 0,
            )
        }
        Profil::I219Tgp | Profil::I82574L => {
            let etat = mot(8);
            if etat & 1 == 0 {
                return Ok(Rx::Attente);
            }
            // Un tampon 2 Kio par trame. Une chaîne inattendue invalide l'attribution.
            if etat & 2 == 0 {
                return Err(Erreur::Quarantaine);
            }
            let n = usize::from(u16::from_le_bytes([d[12], d[13]]));
            if n > super::geometrie::TAMPON {
                return Err(Erreur::Quarantaine);
            }
            (n, etat & 0x9700_0008 != 0) // Erreurs de trame ou VLAN extrait ; SECRC requis.
        }
    };
    Ok(
        if erreurs || !(60..=super::wire::FRAME).contains(&taille) {
            Rx::Rejet
        } else {
            Rx::Trame(taille)
        },
    )
}
