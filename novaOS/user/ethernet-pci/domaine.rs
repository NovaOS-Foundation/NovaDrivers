// SPDX-License-Identifier: MIT
//! Contrat privé d'un espace d'IOVA déjà réservé. Une description ne délivre aucun bail.
use super::{
    geometrie::{ENTREES, PAGE, TAMPON, bases_anneaux_valides},
    selection::Profil,
    silicium::Erreur,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sens {
    Lire,
    Ecrire,
    DescripteurMixte,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub base: u64,
    pub pages: u16,
    pub sens: Sens,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carte {
    pub tx: Region,
    pub rx: Region,
    pub retours: Option<Region>,
    pub donnees_tx: Region,
    pub donnees_rx: Region,
}

impl Carte {
    pub fn verifier(&self, profil: Profil) -> Result<(), Erreur> {
        use Sens::*;
        let (t, r, ret) = match profil {
            Profil::AlxB0 => (Lire, Lire, true),
            Profil::I219Tgp | Profil::I82574L => (DescripteurMixte, DescripteurMixte, false),
        };
        let pages = (ENTREES * TAMPON).div_ceil(PAGE) as u16;
        if (self.tx.sens, self.tx.pages, self.rx.sens, self.rx.pages) != (t, 1, r, 1)
            || (self.donnees_tx.sens, self.donnees_tx.pages) != (Lire, pages)
            || (self.donnees_rx.sens, self.donnees_rx.pages) != (Ecrire, pages)
            || self.retours.is_some() != ret
        {
            return Err(Erreur::Dma);
        }
        if let Some(w) = self.retours {
            if (w.sens, w.pages) != (Ecrire, 1)
                || !bases_anneaux_valides([self.tx.base, self.rx.base, w.base])
            {
                return Err(Erreur::Dma);
            }
        }
        let regions = [
            Some(self.tx),
            Some(self.rx),
            self.retours,
            Some(self.donnees_tx),
            Some(self.donnees_rx),
        ];
        for (i, a) in regions.iter().enumerate() {
            let Some(a) = a else { continue };
            let fin = a
                .base
                .checked_add(u64::from(a.pages) * PAGE as u64)
                .ok_or(Erreur::Dma)?;
            if a.base == 0 || !a.base.is_multiple_of(PAGE as u64) {
                return Err(Erreur::Dma);
            }
            for b in regions[..i].iter().flatten() {
                if a.base < b.base + u64::from(b.pages) * PAGE as u64 && b.base < fin {
                    return Err(Erreur::Dma);
                }
            }
        }
        Ok(())
    }
}

impl Carte {
    /// Ordre canonique du contrat privé. Aucune allocation et aucune
    /// écriture. Une entrée par page, y compris les fins d'anneau réservées.
    pub fn pages(
        &self,
        profil: Profil,
    ) -> Result<impl Iterator<Item = (u64, Sens)> + use<>, Erreur> {
        self.verifier(profil)?;
        Ok([
            Some(self.tx),
            Some(self.rx),
            self.retours,
            Some(self.donnees_tx),
            Some(self.donnees_rx),
        ]
        .into_iter()
        .flatten()
        .flat_map(|r| (0..r.pages).map(move |i| (r.base + u64::from(i) * PAGE as u64, r.sens))))
    }
    /// Exige la totalité des pages et des droits, sans trou, doublon ou
    /// plage supplémentaire. Le courtier vérifie séparément la RAM physique.
    pub fn correspond(
        &self,
        profil: Profil,
        releve: impl IntoIterator<Item = (u64, Sens)>,
    ) -> Result<(), Erreur> {
        self.pages(profil)?
            .eq(releve)
            .then_some(())
            .ok_or(Erreur::Dma)
    }
}
