// SPDX-License-Identifier: MIT
//! Liste positive commune au BSP passif et au courtier. Ni acquittement
//! d'interruption, ni accès indirect, PHY, adresse de station ou NVM.
#[path = "selection.rs"]
mod selection;
use selection::{Profil, Selection, choisir};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mac {
    Alx,
    Tgp,
}

pub fn profil(id: u32, cr: u32) -> Option<Mac> {
    match choisir(cr >> 8, id as u16, (id >> 16) as u16, cr as u8) {
        Selection::Modele(Profil::AlxB0) => Some(Mac::Alx),
        Selection::Modele(Profil::I219Tgp) => Some(Mac::Tgp),
        _ => None,
    }
}
/// Indices de refus communs au BSP et au courtier. Même tous favorables,
/// ces bits ne prouvent ni le drainage des descripteurs ni la remise PHY.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndicesTgp {
    pub gestion: bool,
    pub verrou: bool,
    pub irq_masquees: bool,
    pub rx_tx_arretes: bool,
    pub vidange_observee: bool,
    pub liaison: bool,
    pub reset_phy_lie_pci: bool,
}
pub fn indices_tgp(m: [u32; 8]) -> Option<IndicesTgp> {
    if m.contains(&u32::MAX) {
        return None;
    }
    let [status, ims, rctl, tctl, ext, manc, fwsm, debug] = m;
    Some(IndicesTgp {
        gestion: gestion_suspecte(fwsm, manc),
        verrou: ext & 32 != 0,
        irq_masquees: ims == 0,
        rx_tx_arretes: (rctl | tctl) & 2 == 0,
        vidange_observee: status & 0x80000 == 0 && debug & 4096 != 0,
        liaison: status & 2 != 0,
        reset_phy_lie_pci: fwsm & 64 != 0,
    })
}

impl Mac {
    pub fn mots(self) -> &'static [usize] {
        match self {
            Self::Alx => &[0x1410, 0x1480, 0x1590, 0x15a0, 0x1604],
            Self::Tgp => &[8, 0xd0, 0x100, 0x400, 0xf00, 0x5820, 0x5b54, 0x5f04],
        }
    }
    pub fn pages(self) -> &'static [usize] {
        match self {
            Self::Alx => &[0x1000],
            Self::Tgp => &[0, 0x5000],
        }
    }

    /// La vue peut être discontinue. Exiger exactement une page par
    /// décalage autorisé, avec la même translation et un titre vérifié.
    pub fn vue(
        self,
        bus: u64,
        taille: usize,
        pages: &[(usize, usize)],
        mut correspond: impl FnMut(u64, usize) -> bool,
    ) -> Option<usize> {
        // Conserver le rappel historique dès que chaque page est valide.
        self.verifier_pages(
            bus,
            taille,
            pages,
            |&p| p,
            |pci, &(_, va)| correspond(pci, va),
        )
    }

    /// Contrôle privé du relais froid sur hôte. Chaque entrée donne le
    /// décalage dans le BAR, la PA côté CPU et la VA proposée. Confronter
    /// tout le plan avant le premier rappel, sans parcourir les trous.
    /// Le gestionnaire reste responsable du titre et de l'admissibilité
    /// de la translation entre l'adresse PCI et la base physique.
    #[cfg(all(test, target_os = "macos"))]
    #[allow(dead_code)]
    pub(crate) fn vue_cpu(
        self,
        bus: u64,
        physique: u64,
        taille: usize,
        pages: &[(usize, u64, usize)],
        mut correspond: impl FnMut(u64, u64, usize) -> bool,
    ) -> Option<usize> {
        if physique == 0 || physique % 4096 != 0 {
            return None;
        }
        physique.checked_add(u64::try_from(taille).ok()?)?;
        let base = self.verifier_pages(
            bus,
            taille,
            pages,
            |&(o, _, va)| (o, va),
            |pci, &(_, pa, _)| {
                pci.checked_sub(bus).and_then(|o| physique.checked_add(o)) == Some(pa)
            },
        )?;
        for &(o, pa, va) in pages {
            // Le plan emprunté reste identique entre les deux parcours.
            let pci = bus.checked_add(u64::try_from(o).ok()?)?;
            if !correspond(pci, pa, va) {
                return None;
            }
        }
        Some(base)
    }

    fn verifier_pages<P>(
        self,
        bus: u64,
        taille: usize,
        pages: &[P],
        position: impl Fn(&P) -> (usize, usize),
        mut verifier: impl FnMut(u64, &P) -> bool,
    ) -> Option<usize> {
        let attendues = self.pages();
        let longueur = u64::try_from(taille).ok()?;
        if pages.len() != attendues.len()
            || bus == 0
            || !taille.is_power_of_two()
            || taille < self.minimum()
            || bus % longueur != 0
        {
            return None;
        }
        bus.checked_add(longueur)?;
        let base = position(pages.first()?).1.checked_sub(attendues[0])?;
        if base == 0 || base % 4096 != 0 {
            return None;
        }
        base.checked_add(taille)?;
        for (&delta, page) in attendues.iter().zip(pages) {
            let (o, va) = position(page);
            if o != delta
                || va != base.checked_add(o)?
                || o.checked_add(4096)? > taille
                || !verifier(bus.checked_add(u64::try_from(o).ok()?)?, page)
            {
                return None;
            }
        }
        Some(base)
    }

    pub fn minimum(self) -> usize {
        self.mots().last().unwrap() + 4
    }

    /// # Safety
    /// Le BSP détient la page UC du BAR attribué indiquée par 'page', ou
    /// le courtier détient son mapping exclusif. D0 et profil déjà vérifiés.
    pub unsafe fn lire(self, va: usize, page: usize, o: usize) -> Option<u32> {
        if va == 0 || va % 4096 != 0 || page != o & !4095 || !self.mots().contains(&o) {
            return None;
        }
        let p = va.checked_add(o & 4095)? as *const u32;
        let v = unsafe { p.read_volatile() };
        (v != u32::MAX).then_some(v)
    }
}

/// Ces observations ne peuvent qu'opposer un veto. FWSM mode, verrou MAC,
/// firmware valide, PCI master ME et routage de gestion restent conservateurs.
pub fn gestion_suspecte(fwsm: u32, manc: u32) -> bool {
    fwsm & (0x0e | 0x380 | 0x8000 | 0x0100_0000) != 0
        || manc & (3 | 0x2000 | 0x20000 | 0x40000 | 0x100000 | 0x200000) != 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub commande: u16,
    pub base: u64,
    pub pm: u16,
    pub msi: Option<u16>,
    pub msix: Option<u16>,
}

/// Relire exclusivement les en-têtes conventionnels déjà bornés par le
/// parcours ECAM et le PMCSR qui appartient à une capacité PM unique.
pub fn config(
    id: u32,
    cr: u32,
    vu: impl Fn(usize) -> Option<u32>,
    lire: impl Fn(usize) -> Option<u32>,
) -> Result<Config, &'static str> {
    let mot = |o| {
        let x = vu(o).filter(|v| *v != u32::MAX).ok_or("ECAM incomplet")?;
        (lire(o) == Some(x)).then_some(x).ok_or("ECAM modifie")
    };
    if profil(id, cr).is_none() || mot(0)? != id || mot(8)? != cr || mot(12)? & 0x007f0000 != 0 {
        return Err("identite MAC");
    }
    let c = mot(4)?;
    if c & 0x100002 != 0x100002 {
        return Err("MSE ou liste PCI absente");
    }
    let lo = mot(16)?;
    let haut = match lo & 15 {
        0 => 0,
        4 => mot(20)?,
        _ => return Err("type BAR0"),
    };
    let base = u64::from(haut) << 32 | u64::from(lo & !15);
    if base == 0 || base % 4096 != 0 {
        return Err("base BAR0");
    }
    let mut p = (mot(52)? & 255) as usize;
    let mut express = false;
    let mut occupes = 0u64;
    let (mut pm, mut msi, mut msix) = (None, None, None);
    while p != 0 {
        if !(64..=252).contains(&p) || p % 4 != 0 {
            return Err("lien PCI");
        }
        if occupes & (1u64 << (p / 4)) != 0 {
            return Err("lien PCI en conflit");
        }
        let h = mot(p)?;
        let n = match h & 255 {
            1 if pm.is_none() && matches!((h >> 16) & 7, 1..=3) => {
                pm = Some(p + 4);
                2
            }
            5 if msi.is_none() => {
                msi = Some((h >> 16) as u16);
                3 + usize::from(h & 0x800000 != 0) + 2 * usize::from(h & 0x1000000 != 0)
            }
            17 if msix.is_none() => {
                msix = Some((h >> 16) as u16);
                3
            }
            16 if !express && matches!((h >> 20) & 15, 0 | 1 | 9) => {
                express = true;
                match h >> 16 & 15 {
                    1 => 9,
                    2 => 15,
                    _ => return Err("PCIe non borne"),
                }
            }
            _ => return Err("capacite PCI non bornee"),
        };
        if p + 4 * n > 256 {
            return Err("capacite tronquee");
        }
        let bits = ((1u64 << n) - 1) << (p / 4);
        if occupes & bits != 0 {
            return Err("capacites en conflit");
        }
        occupes |= bits;
        p = ((h >> 8) & 255) as usize;
    }
    let pm = lire(pm.ok_or("PM absent")?)
        .filter(|x| *x != u32::MAX)
        .ok_or("PMCSR absent")? as u16;
    if pm & 3 != 0 {
        return Err("fonction hors D0");
    }
    Ok(Config {
        commande: c as u16,
        base,
        pm,
        msi,
        msix,
    })
}
