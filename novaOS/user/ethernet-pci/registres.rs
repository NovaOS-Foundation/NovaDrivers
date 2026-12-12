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
    let champ = match (p, etape) {
        (Profil::AlxB0, 0) => (0x15a0, 0xac00_0000, 1 << 31),
        (Profil::AlxB0, 1) => (0x1590, 0xa0, 1 << 5),
        (Profil::AlxB0, 2) => {
            let mut c = preparation_mac(p, lien, 0)?.ok_or(Erreur::Etat)?;
            c.bits |= 3;
            return Ok(Some(c));
        }
        (Profil::AlxB0, 3) => (0x1604, u32::MAX, 0x19000),
        (Profil::I219Tgp | Profil::I82574L, 0..=2) => {
            let mut c = preparation_mac(p, lien, etape)?.ok_or(Erreur::Etat)?;
            if etape != 0 {
                c.bits |= 2;
            }
            return Ok(Some(c));
        }
        (Profil::I219Tgp | Profil::I82574L, 3) => (0x00d0, 0x85, 0x85),
        _ => return Ok(None),
    };
    Ok(Some(ChampsMac {
        offset: champ.0,
        masque: champ.1,
        bits: champ.2,
    }))
}

/// Champs de préparation du profil unicast. Aucun démarrage de file, moteur,
/// DMA, interruption ou sonnette. L'appelant détient seul le droit de dépôt.
pub fn preparation_mac(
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
    let (offset, masque, bits) = match (p, etape) {
        (Profil::AlxB0, 0) => (
            0x1480,
            0x0630_fcef,
            (if mbits == 1000 { 2 } else { 1 }) << 20 | (7 << 10) | 0xc0 | (u32::from(duplex) << 5),
        ),
        (Profil::I219Tgp | Profil::I82574L, 0) => (0x5008, 0x8000, 0x8000),
        (Profil::I219Tgp | Profil::I82574L, 1) => (0x0100, u32::MAX, 0x0400_0000),
        (Profil::I219Tgp | Profil::I82574L, 2) => (0x0400, u32::MAX, 0x0004_00f8),
        _ => return Ok(None),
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

/// Préparation privée hors ligne. Les adresses restent relatives au BAR.
/// Aucun résultat de ce module ne permet de mapper, lire ou écrire une page.
pub mod implantation {
    use super::super::{phy, silicium::Lien};
    use super::{
        Carte, Ecriture, Profil, arret, bases, moteurs, producteur, registre_irq, registres_station,
    };

    #[derive(Debug, Copy, Clone, PartialEq, Eq)]
    pub enum Decodeur {
        // Le producteur doit avoir identifié le compagnon et sa définition LGMR.
        Tgp {
            lgmr: u32,
        },
        // En-tête et descripteurs de la capacité de cette fonction.
        Alx {
            pont_3c: u32,
            entete: u32,
            table: u32,
            pba: u32,
        },
    }

    #[derive(Debug, Copy, Clone, PartialEq, Eq)]
    pub struct Implantation {
        pub id: u32,
        pub classe_revision: u32,
        pub compagnon: (u32, u32), // identifiant et classe/révision LPC ou pont
        pub base: u64,
        pub taille: u64,
        pub decodeur: Decodeur,
    }

    #[derive(Debug, Copy, Clone, PartialEq, Eq)]
    pub enum Refus {
        Instable,
        Identite,
        Bar,
        Reserve,
        ConflitLgmr,
        Pont,
        Capacite,
        Bir,
        HorsBar,
        Chevauchement,
        PageInterruptions,
        Registre,
        Anneaux,
        Liaison,
    }

    // Intervalles relatifs semi-ouverts. Les deux seules variantes examinées
    // ont un BAR de 32 ou 64 pages. Un autre profil exige sa propre revue.
    #[derive(Debug, Copy, Clone, PartialEq, Eq)]
    pub struct Empreinte {
        pub pages: u64,
        pub exclusions_msix: Option<[(u64, u64); 2]>,
    }

    fn croise((a, b): (u64, u64), (c, d): (u64, u64)) -> bool {
        a < d && c < b
    }

    impl Implantation {
        fn exclusions(self, profil: Profil) -> Result<Option<[(u64, u64); 2]>, Refus> {
            use Refus::*;
            if self.base == 0 || !self.taille.is_power_of_two() || self.base % self.taille != 0 {
                return Err(Bar);
            }
            let fin = self.base.checked_add(self.taille).ok_or(Bar)?;
            match (profil, self.id, self.classe_revision, self.decodeur) {
                (Profil::I219Tgp, 0x15fc8086, 0x02000020, Decodeur::Tgp { lgmr }) => {
                    if self.compagnon != (0xa0828086, 0x06010020) {
                        return Err(Identite);
                    }
                    if self.taille != 0x20000 || fin > 1u64 << 32 {
                        return Err(Bar);
                    }
                    if lgmr & 0xfffe != 0 {
                        return Err(Reserve);
                    }
                    let debut = u64::from(lgmr & !0xffff);
                    if lgmr & 1 != 0 && croise((self.base, fin), (debut, debut + 65536)) {
                        return Err(ConflitLgmr);
                    }
                    Ok(None)
                }
                (
                    Profil::AlxB0,
                    0xe0a11969,
                    0x02000010,
                    Decodeur::Alx {
                        pont_3c,
                        entete,
                        table,
                        pba,
                    },
                ) => {
                    if self.compagnon != (0xa1138086, 0x060400f1) {
                        return Err(Identite);
                    }
                    if self.taille != 0x40000 {
                        return Err(Bar);
                    }
                    // A113/f1 étudié uniquement. Tout autre contrôle de pont
                    // exige une nouvelle lecture de portée, même sans reset.
                    if pont_3c >> 16 != 0x0010 {
                        return Err(Pont);
                    }
                    if entete != 0x000f0011 {
                        return Err(Capacite);
                    }
                    if (table | pba) & 7 != 0 {
                        return Err(Bir);
                    }
                    let n = 1 + u64::from((entete >> 16) & 0x7ff);
                    let (t, p) = (u64::from(table), u64::from(pba));
                    let zones = [(t, t + 16 * n), (p, p + 8 * n.div_ceil(64))];
                    if zones.iter().any(|&(_, z)| z > self.taille) {
                        return Err(HorsBar);
                    }
                    if croise(zones[0], zones[1]) {
                        return Err(Chevauchement);
                    }
                    Ok(Some(zones))
                }
                _ => Err(Identite),
            }
        }
    }

    /// Comparer le lot entier du port aux propositions recalculées depuis
    /// la carte du courtier, avant de rendre un seul résultat. Recenser aussi
    /// les pages des portes, du MAC, de la station, du MDIO et du retrait.
    /// Les deux bornes doivent venir du même contexte vérifié. Leur égalité
    /// ne prouve ni continuité, ni propriété, ni couverture de tous les alias.
    pub fn verifier(
        profil: Profil,
        bornes: [Implantation; 2],
        carte: &Carte,
        lot: &[Ecriture],
    ) -> Result<Empreinte, Refus> {
        use Refus::*;
        let [a, z] = bornes;
        if a != z {
            return Err(Instable);
        }
        let exclusions_msix = a.exclusions(profil)?;
        let mut pages = 0u64;
        let mut ajouter = |offset: u16, bits: u8| -> Result<(), Refus> {
            let o = u64::from(offset);
            if !matches!(bits, 16 | 32)
                || o % u64::from(bits / 8) != 0
                || o + u64::from(bits / 8) > a.taille
            {
                return Err(Registre);
            }
            let page = o / 4096;
            if let Some(zones) = exclusions_msix {
                if zones
                    .iter()
                    .any(|&x| croise(x, (page * 4096, (page + 1) * 4096)))
                {
                    return Err(PageInterruptions);
                }
            }
            pages |= 1u64.checked_shl(page as u32).ok_or(Registre)?;
            Ok(())
        };
        // Le fil actuel transporte exactement dix propositions ordonnées.
        if lot.len() != 10 {
            return Err(Anneaux);
        }
        for (i, &e) in lot.iter().enumerate() {
            if bases(profil, carte, i).map_err(|_| Anneaux)? != Some(e) {
                return Err(Anneaux);
            }
            ajouter(e.offset, e.bits)?;
        }
        if bases(profil, carte, lot.len())
            .map_err(|_| Anneaux)?
            .is_some()
        {
            return Err(Anneaux);
        }
        for tx in [false, true] {
            let e = producteur(profil, tx, 0);
            ajouter(e.offset, e.bits)?;
        }
        for o in registres_station(profil) {
            ajouter(o, 32)?;
        }
        ajouter(registre_irq(profil), 32)?;
        ajouter(phy::lire_annonce(profil).bar, 32)?;
        match profil {
            Profil::AlxB0 => ajouter(0x15f6, 16)?, // consommateur TX file 0
            Profil::I219Tgp => ajouter(8, 32)?,    // état MAC
            Profil::I82574L => return Err(Identite),
        }
        // Avant la négociation, couvrir les variantes du générateur sans présumer le lien.
        for (mbits, duplex) in [
            (10, false),
            (10, true),
            (100, false),
            (100, true),
            (1000, true),
        ] {
            let lien = Lien::Actif { mbits, duplex };
            let mut i = 0;
            while let Some(e) = moteurs(profil, lien, i).map_err(|_| Refus::Liaison)? {
                ajouter(e.offset, 32)?;
                i += 1;
            }
        }
        let mut i = 0;
        while let Some(e) = arret(profil, i) {
            ajouter(e.offset, 32)?;
            i += 1;
        }
        Ok(Empreinte {
            pages,
            exclusions_msix,
        })
    }
}
