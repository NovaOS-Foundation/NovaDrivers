// SPDX-License-Identifier: MIT
//! Anneaux (§4.9) : producteur à un segment fermé par un Link TRB, et
//! anneau d'événements consommé par bit de cycle, décrit par une ERST.
use crate::memoire::{Dma, Materiel};
use crate::trb::{self, Trb};
use crate::Erreur;

/// Nombre de TRB par segment (4 Kio).
pub const TRB_PAR_SEGMENT: usize = 256;

/// Anneau producteur (commandes ou transferts) d'un seul segment.
pub struct Producteur {
    pub mem: Dma,
    n: usize,
    idx: usize,
    cycle: bool,
}

impl Producteur {
    pub fn neuf<H: Materiel>(hw: &mut H, n: usize) -> Result<Self, Erreur> {
        if !(2..=TRB_PAR_SEGMENT).contains(&n) {
            return Err(Erreur::Refus("taille d'anneau"));
        }
        Ok(Self::sur(hw.dma(n * 16, 64)?))
    }

    /// Anneau remis à neuf sur un segment que le contrôleur n'utilise pas
    /// encore, ou plus : jamais avant la complétion de Disable Slot.
    pub fn sur(mem: Dma) -> Self {
        mem.effacer();
        let p = Self { mem, n: mem.octets / 16, idx: 0, cycle: true };
        p.ecrire_lien();
        p
    }

    /// Link TRB en dernière position, vers le début, Toggle Cycle. Son bit
    /// de cycle reste l'inverse du cycle producteur tant qu'il n'est pas
    /// franchi.
    fn ecrire_lien(&self) {
        let l = Trb::neuf(self.mem.iova, 0, trb::LINK, trb::TC | if self.cycle { 0 } else { trb::CYCLE });
        let o = (self.n - 1) * 16;
        for k in 0..4 {
            self.mem.ecrire32(o + 4 * k, l.d[k]);
        }
    }

    /// IOVA du prochain TRB et cycle producteur (pointeur de reprise).
    pub fn reprise(&self) -> (u64, bool) {
        (self.mem.iova + (self.idx * 16) as u64, self.cycle)
    }

    pub fn cycle(&self) -> bool {
        self.cycle
    }

    /// Publie un TRB : trois premiers mots, barrière, puis le mot portant le
    /// bit de cycle. Retourne son IOVA.
    pub fn pousser<H: Materiel>(&mut self, hw: &mut H, t: Trb) -> u64 {
        let o = self.idx * 16;
        let iova = self.mem.iova + o as u64;
        for k in 0..3 {
            self.mem.ecrire32(o + 4 * k, t.d[k]);
        }
        hw.barriere();
        let d3 = (t.d[3] & !trb::CYCLE) | self.cycle as u32;
        self.mem.ecrire32(o + 12, d3);
        self.idx += 1;
        if self.idx == self.n - 1 {
            // Franchissement du lien : il prend le cycle courant, puis bascule.
            hw.barriere();
            let lo = (self.n - 1) * 16 + 12;
            let l = (self.mem.lire32(lo) & !trb::CYCLE) | self.cycle as u32;
            self.mem.ecrire32(lo, l);
            self.idx = 0;
            self.cycle = !self.cycle;
        }
        hw.barriere();
        iova
    }

    /// Vrai si `iova` désigne un TRB publiable de cet anneau (hors lien).
    pub fn contient(&self, iova: u64) -> bool {
        iova >= self.mem.iova
            && iova < self.mem.iova + ((self.n - 1) * 16) as u64
            && (iova - self.mem.iova) % 16 == 0
    }
}

/// Anneau d'événements d'un segment et sa table ERST d'une entrée.
pub struct Evenements {
    pub mem: Dma,
    pub erst: Dma,
    n: usize,
    idx: usize,
    cycle: bool,
}

impl Evenements {
    pub fn neuf<H: Materiel>(hw: &mut H, n: usize) -> Result<Self, Erreur> {
        if !(16..=4096).contains(&n) {
            return Err(Erreur::Refus("taille d'anneau d'événements"));
        }
        let mem = hw.dma(n * 16, 64)?;
        let erst = hw.dma(16, 64)?;
        erst.ecrire64(0, mem.iova);
        erst.ecrire32(8, n as u32);
        erst.ecrire32(12, 0);
        Ok(Self { mem, erst, n, idx: 0, cycle: true })
    }

    pub fn taille(&self) -> usize {
        self.n
    }

    /// IOVA de lecture courante (pour ERDP).
    pub fn defile(&self) -> u64 {
        self.mem.iova + (self.idx * 16) as u64
    }

    /// Événement suivant s'il appartient au cycle courant.
    pub fn suivant<H: Materiel>(&mut self, hw: &mut H) -> Option<Trb> {
        let o = self.idx * 16;
        let d3 = self.mem.lire32(o + 12);
        if (d3 & trb::CYCLE != 0) != self.cycle {
            return None;
        }
        hw.barriere();
        let t = Trb { d: [self.mem.lire32(o), self.mem.lire32(o + 4), self.mem.lire32(o + 8), d3] };
        self.idx += 1;
        if self.idx == self.n {
            self.idx = 0;
            self.cycle = !self.cycle;
        }
        Some(t)
    }
}
