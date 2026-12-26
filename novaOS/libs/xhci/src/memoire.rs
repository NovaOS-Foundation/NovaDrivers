// SPDX-License-Identifier: MIT
//! Contrat matériel. Le cœur n'accède au contrôleur et à la mémoire DMA que
//! par ce trait ; la liaison décide de l'isolation (identité sous UEFI,
//! domaine VT-d et fenêtres médiées sous NovaOS).
use crate::Erreur;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

/// Tampon DMA remis par la liaison : IOVA vue par le contrôleur et vue CPU.
/// Mis à zéro, aligné comme demandé, sans franchir de frontière de 64 Kio.
#[derive(Clone, Copy, Debug)]
pub struct Dma {
    pub iova: u64,
    pub ptr: *mut u8,
    pub octets: usize,
}

impl Dma {
    pub fn contient(&self, iova: u64, octets: usize) -> bool {
        iova >= self.iova && (iova - self.iova) as usize + octets <= self.octets
    }
    pub fn lire32(&self, off: usize) -> u32 {
        assert!(off % 4 == 0 && off + 4 <= self.octets);
        // SAFETY: borne vérifiée ; tampon valide pendant toute l'incarnation.
        unsafe { read_volatile(self.ptr.add(off).cast::<u32>()) }
    }
    pub fn ecrire32(&self, off: usize, v: u32) {
        assert!(off % 4 == 0 && off + 4 <= self.octets);
        // SAFETY: idem.
        unsafe { write_volatile(self.ptr.add(off).cast::<u32>(), v) }
    }
    pub fn ecrire64(&self, off: usize, v: u64) {
        self.ecrire32(off, v as u32);
        self.ecrire32(off + 4, (v >> 32) as u32);
    }
    pub fn octet(&self, off: usize) -> u8 {
        assert!(off < self.octets);
        // SAFETY: idem.
        unsafe { read_volatile(self.ptr.add(off)) }
    }
    pub fn copier_vers(&self, dst: &mut [u8]) {
        for (i, o) in dst.iter_mut().enumerate().take(self.octets) {
            *o = self.octet(i);
        }
    }
    pub fn copier_depuis(&self, src: &[u8]) {
        assert!(src.len() <= self.octets);
        for (i, o) in src.iter().enumerate() {
            // SAFETY: borne vérifiée ; tampon valide pendant toute l'incarnation.
            unsafe { write_volatile(self.ptr.add(i), *o) }
        }
    }
    pub fn effacer(&self) {
        for i in (0..self.octets & !3).step_by(4) {
            self.ecrire32(i, 0);
        }
    }
}

pub trait Materiel {
    /// Lecture 32 bits à `off` octets du début du BAR0.
    fn lire32(&mut self, off: u32) -> u32;
    /// Écriture 32 bits à `off` octets du début du BAR0.
    fn ecrire32(&mut self, off: u32, v: u32);
    /// Écriture 64 bits en deux moitiés, basse d'abord (xHCI §5.1).
    fn ecrire64(&mut self, off: u32, v: u64) {
        self.ecrire32(off, v as u32);
        self.ecrire32(off + 4, (v >> 32) as u32);
    }
    /// Tampon DMA mis à zéro, `align` puissance de deux ≤ 4096, sans
    /// franchir de frontière de 64 Kio.
    fn dma(&mut self, octets: usize, align: usize) -> Result<Dma, Erreur>;
    /// Attente active d'au moins `us` microsecondes.
    fn attendre_us(&mut self, us: u32);
    /// Barrière mémoire complète avant publication au contrôleur.
    fn barriere(&mut self) {
        fence(Ordering::SeqCst);
    }
}
