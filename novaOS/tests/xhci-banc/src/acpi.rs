// SPDX-License-Identifier: MIT
//! Tables ACPI lues en mémoire firmware (MCFG seulement). Copie bornée,
//! somme contrôlée. Repris du diagnostic L0 (NovaKernel acb02439).
use core::ptr::read_volatile;

fn octet(adr: u64) -> u8 {
    // SAFETY: tables ACPI en mémoire ordinaire identité sous UEFI ; adresses
    // issues du RSDP/XSDT et bornées par leurs longueurs.
    unsafe { read_volatile(adr as usize as *const u8) }
}

fn copier(adr: u64, dst: &mut [u8]) {
    for (i, b) in dst.iter_mut().enumerate() {
        *b = octet(adr + i as u64);
    }
}

fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

pub fn u64le(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}

pub fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

pub struct Table<const N: usize> {
    pub d: [u8; N],
    pub n: usize,
    /// Adresse physique de la table d'origine.
    pub adr: u64,
    pub somme_ok: bool,
    /// Longueur annoncée, éventuellement supérieure à N.
    pub annoncee: u32,
}

impl<const N: usize> Table<N> {
    pub fn octets(&self) -> &[u8] {
        &self.d[..self.n]
    }
}

pub struct Racine {
    pub xsdt: u64,
    pub entrees: u32,
}

/// Parcourt le XSDT trouvé depuis le RSDP 2.0.
pub fn racine(rsdp: u64) -> Option<Racine> {
    if rsdp == 0 {
        return None;
    }
    let mut r = [0u8; 36];
    copier(rsdp, &mut r);
    if &r[..8] != b"RSD PTR " || r[15] < 2 {
        return None;
    }
    let xsdt = u64le(&r, 24);
    if xsdt == 0 {
        return None;
    }
    let mut h = [0u8; 36];
    copier(xsdt, &mut h);
    if &h[..4] != b"XSDT" {
        return None;
    }
    let long = u32le(&h, 4);
    if !(36..=36 + 8 * 256).contains(&long) {
        return None;
    }
    Some(Racine { xsdt, entrees: (long - 36) / 8 })
}

/// Cherche une table par signature et la copie dans `t`.
pub fn chercher<const N: usize>(rac: &Racine, sig: &[u8; 4], t: &mut Table<N>) -> bool {
    for i in 0..rac.entrees as u64 {
        let mut p = [0u8; 8];
        copier(rac.xsdt + 36 + 8 * i, &mut p);
        let adr = u64::from_le_bytes(p);
        if adr == 0 {
            continue;
        }
        let mut h = [0u8; 8];
        copier(adr, &mut h);
        if &h[..4] != sig {
            continue;
        }
        let long = u32le(&h, 4);
        t.adr = adr;
        t.annoncee = long;
        t.n = (long as usize).min(N);
        copier(adr, &mut t.d[..t.n]);
        t.somme_ok = long as usize <= N
            && long >= 36
            && t.d[..t.n].iter().fold(0u8, |a, b| a.wrapping_add(*b)) == 0;
        return true;
    }
    false
}

/// Base ECAM du segment 0 et bus de fin, depuis la MCFG.
pub fn ecam(t: &[u8]) -> Option<(u64, u8, u8)> {
    let mut o = 44;
    while o + 16 <= t.len() {
        let base = u64le(t, o);
        let seg = u16le(t, o + 8);
        if seg == 0 && base != 0 {
            return Some((base, t[o + 10], t[o + 11]));
        }
        o += 16;
    }
    None
}
